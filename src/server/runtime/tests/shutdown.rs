//! Exercise unsuccessful drains without binding sockets or waiting for real jobs.

use super::{Instant, JoinSet, drain_tasks};
use anyhow::{Context as _, ensure};

#[tokio::test]
async fn failed_join_and_expired_deadline_prevent_graceful_completion() -> anyhow::Result<()> {
    let mut failed = JoinSet::new();
    let handle = failed.spawn(std::future::pending());
    handle.abort();
    let deadline = Instant::now()
        .checked_add(std::time::Duration::from_secs(5))
        .context("test deadline overflow")?;
    ensure!(drain_tasks(failed, deadline, "worker").await.is_err());

    let mut pending = JoinSet::new();
    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    let _task = pending.spawn(async move {
        let _signal = sender;
        std::future::pending::<()>().await;
    });
    ensure!(
        drain_tasks(pending, Instant::now(), "worker")
            .await
            .is_err()
    );
    // Dropping the timed-out set aborts the task, closing the channel.
    ensure!(tokio::time::timeout_at(deadline, receiver).await?.is_err());
    Ok(())
}
