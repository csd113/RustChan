//! Shutdown signal handling and ordered, time-bounded draining.

use super::{ConsoleOperations, LOG_TARGET, listeners};
use crate::middleware::AppState;
use anyhow::Context as _;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

#[cfg(test)]
#[path = "tests/shutdown.rs"]
mod tests;

/// Wait for a platform shutdown signal.
pub(super) async fn shutdown_signal() {
    use tokio::signal;

    let ctrl_c = async {
        if let Err(e) = signal::ctrl_c().await {
            tracing::error!(target: "rustchan_cli::server::server::lifecycle", "Failed to listen for Ctrl+C: {e}");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _previous_value = sig.recv().await;
            }
            Err(e) => {
                tracing::error!(target: "rustchan_cli::server::server::lifecycle", "Failed to register SIGTERM handler: {e}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!(target: "server", signal = "SIGINT", "Shutdown signal received"),
        () = terminate => tracing::info!(target: "server", signal = "SIGTERM", "Shutdown signal received"),
    }
}

/// Stop on the first listener failure or a shutdown request, then drain under
/// the existing shared deadline before attempting the final WAL checkpoint.
pub(super) async fn supervise(
    state: &AppState,
    mut listener_tasks: JoinSet<listeners::ListenerTaskResult>,
    worker_handles: JoinSet<()>,
    tor_handle: Option<crate::detect::TorTask>,
    background_tasks: JoinSet<()>,
    console_operations: ConsoleOperations,
) -> anyhow::Result<()> {
    let worker_cancel = &state.job_queue.cancel;
    let runtime_result = tokio::select! {
        () = worker_cancel.cancelled() => Ok(()),
        result = listeners::next_listener_exit(&mut listener_tasks, worker_cancel) => result,
    };
    let deadline = Instant::now()
        .checked_add(crate::restart::SHUTDOWN_TIMEOUT)
        .ok_or_else(|| anyhow::anyhow!("shutdown deadline overflows"))?;
    worker_cancel.cancel();
    let listener_shutdown_result = listeners::finish_listener_tasks(&mut listener_tasks).await;
    tracing::info!(target: "server", "Draining background workers and persistent operations");
    let workers = drain_tasks(worker_handles, deadline, "worker").await;
    let tor = match tor_handle {
        Some(task) => task.finish(deadline).await,
        None => Ok(()),
    };
    let background = drain_tasks(background_tasks, deadline, "background").await;
    // Dispatch is finished. Take ownership before waiting on admitted work.
    let operations = std::mem::take(
        &mut *console_operations
            .try_lock()
            .context("Console dispatch still active")?,
    );
    let console = drain_tasks(operations, deadline, "console operation").await;

    runtime_result?;
    listener_shutdown_result?;
    workers?;
    tor?;
    background?;
    console?;
    checkpoint(state, deadline).await?;
    tracing::info!(target: "server", "Server shut down gracefully.");
    Ok(())
}

/// Observe all joins even after one fails. Dropping a timed-out set aborts
/// remaining async work and the failure prevents a premature checkpoint.
async fn drain_tasks(
    mut tasks: JoinSet<()>,
    deadline: Instant,
    name: &'static str,
) -> anyhow::Result<()> {
    let mut failed = false;
    while let Some(result) = timeout_at(deadline, tasks.join_next())
        .await
        .with_context(|| {
            format!("Shutdown deadline reached draining {name} tasks. Final checkpoint skipped")
        })?
    {
        if let Err(error) = result {
            tracing::error!(target: LOG_TARGET, name, %error, "Task failed during shutdown");
            failed = true;
        }
    }
    anyhow::ensure!(!failed, "A {name} task failed during shutdown");
    Ok(())
}

/// Cancelled requests may still have blocking writers. Wait for their leases
/// and keep exclusive access until the checkpoint itself returns.
async fn checkpoint(state: &AppState, deadline: Instant) -> anyhow::Result<()> {
    let access = timeout_at(deadline, state.data_access.exclusive())
        .await
        .context("Shutdown deadline reached draining data access")?
        .context("Data access blocked during shutdown")?;
    anyhow::ensure!(
        Instant::now() < deadline,
        "No time left for the final checkpoint"
    );
    let pool = state.db.clone();
    let mut task = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let _access = access;
        let conn = pool.get()?;
        let (_, _, busy) = crate::db::run_wal_checkpoint(&conn)?;
        anyhow::ensure!(
            busy == 0,
            "Final SQLite checkpoint busy. WAL recovery remains available"
        );
        Ok(())
    });
    let Ok(result) = timeout_at(deadline, &mut task).await else {
        // Prevent queued work from starting. A running SQLite call retains
        // its lease until it finishes even when the deadline expires.
        task.abort();
        anyhow::bail!("Final SQLite checkpoint timed out. WAL recovery remains available")
    };
    result.context("Final SQLite checkpoint task failed")?
}
