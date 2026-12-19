//! Shutdown signal handling and ordered, time-bounded draining.

use super::{ConsoleOperations, LOG_TARGET, listeners};
use crate::middleware::AppState;
use tokio::task::{JoinHandle, JoinSet};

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
    worker_handles: Vec<JoinHandle<()>>,
    tor_handle: Option<JoinHandle<()>>,
    mut background_tasks: JoinSet<()>,
    console_operations: ConsoleOperations,
) -> anyhow::Result<()> {
    let worker_cancel = &state.job_queue.cancel;
    let runtime_result = tokio::select! {
        () = worker_cancel.cancelled() => Ok(()),
        result = listeners::next_listener_exit(&mut listener_tasks, worker_cancel) => result,
    };
    let deadline = tokio::time::Instant::now()
        .checked_add(crate::restart::SHUTDOWN_TIMEOUT)
        .ok_or_else(|| anyhow::anyhow!("shutdown deadline overflows"))?;
    worker_cancel.cancel();
    let listener_shutdown_result = listeners::finish_listener_tasks(&mut listener_tasks).await;
    tracing::info!(target: "server", "Draining background workers and persistent operations");
    for mut handle in worker_handles {
        if tokio::time::timeout_at(deadline, &mut handle)
            .await
            .is_err()
        {
            handle.abort();
        }
    }
    if let Some(mut handle) = tor_handle
        && tokio::time::timeout_at(deadline, &mut handle)
            .await
            .is_err()
    {
        handle.abort();
    }
    let drain = async { while background_tasks.join_next().await.is_some() {} };
    if tokio::time::timeout_at(deadline, drain).await.is_err() {
        background_tasks.shutdown().await;
    }
    // A running spawn_blocking operation cannot be cancelled safely. Do not
    // checkpoint or advertise graceful completion while it can still write.
    let mut operations = console_operations.lock().await;
    let drain_operations = async { while operations.join_next().await.is_some() {} };
    if tokio::time::timeout_at(deadline, drain_operations)
        .await
        .is_err()
    {
        anyhow::bail!(
            "Shutdown deadline reached with admitted console work still running; final checkpoint skipped, SQLite WAL recovery remains available"
        );
    }
    drop(operations);
    let checkpoint_pool = state.db.clone();
    let checkpoint = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let conn = checkpoint_pool.get()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        Ok(())
    });
    match tokio::time::timeout_at(deadline, checkpoint).await {
        Ok(Ok(Ok(()))) => {}
        result => tracing::warn!(target: LOG_TARGET,
            ?result,
            "Final SQLite checkpoint did not complete; SQLite WAL recovery remains available"
        ),
    }

    runtime_result?;
    listener_shutdown_result?;
    tracing::info!(target: "server", "Server shut down gracefully.");
    Ok(())
}
