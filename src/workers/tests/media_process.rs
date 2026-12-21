//! Use isolated Unix process groups and pipes, without a codec installation.

use super::{
    AsyncWaitOutcome, CancellationToken, Duration, Stdio, TokioCommand, wait_for_ffmpeg_output,
};
use anyhow::ensure;

fn child(script: &str) -> std::io::Result<tokio::process::Child> {
    TokioCommand::new("/bin/sh")
        .args(["-c", script])
        .env_clear()
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
}

#[tokio::test]
async fn drains_large_output_and_closes_inherited_pipes() -> anyhow::Result<()> {
    let child =
        child("dd if=/dev/zero bs=1024 count=128 2>/dev/null && printf done >&2; sleep 15 &")?;
    let outcome =
        wait_for_ffmpeg_output(child, Duration::from_secs(5), CancellationToken::new()).await?;
    let AsyncWaitOutcome::Exited(output) = outcome else {
        anyhow::bail!("a descendant held the output pipe open");
    };
    ensure!(output.status.success());
    ensure!(output.stdout.len() == crate::media::process::MEDIA_SUBPROCESS_OUTPUT_LIMIT_BYTES);
    ensure!(output.stderr == b"done");
    Ok(())
}

#[tokio::test]
async fn cancellation_and_timeout_reap_the_child() -> anyhow::Result<()> {
    for cancel in [true, false] {
        let child = child("exec sleep 15")?;
        let id = child
            .id()
            .ok_or_else(|| anyhow::anyhow!("missing child id"))?;
        let token = CancellationToken::new();
        if cancel {
            token.cancel();
        }
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_ffmpeg_output(child, Duration::from_millis(50), token),
        )
        .await??;
        ensure!(matches!(
            (cancel, outcome),
            (true, AsyncWaitOutcome::Cancelled) | (false, AsyncWaitOutcome::TimedOut)
        ));
        let pid = rustix::process::Pid::from_raw(i32::try_from(id)?)
            .ok_or_else(|| anyhow::anyhow!("invalid child id"))?;
        ensure!(rustix::process::test_kill_process_group(pid) == Err(rustix::io::Errno::SRCH));
    }
    Ok(())
}
