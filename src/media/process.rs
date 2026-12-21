//! Process-group lifecycle support for bounded media subprocesses.

use anyhow::{Context as _, Result};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Maximum diagnostic bytes retained from each media-subprocess output pipe.
///
/// Pipes are still drained to EOF after this limit so a verbose parser cannot
/// block on a full pipe or force `RustChan` to retain unbounded attacker-driven
/// output in memory.
pub(crate) const MEDIA_SUBPROCESS_OUTPUT_LIMIT_BYTES: usize = 64 * 1024;

/// Runs a blocking subprocess with captured output and a hard deadline.
pub(crate) fn run_std_command_with_timeout(
    command: &mut Command,
    timeout: Duration,
    timeout_label: &str,
    spawn_context: impl FnOnce() -> String,
    io_context: impl Fn() -> String,
) -> Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let _configured_command = command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(spawn_context)?;
    let process_group = ProcessGroupGuard::new(Some(child.id()));
    let stdout = child
        .stdout
        .take()
        .context("media subprocess stdout pipe was not captured")?;
    let stderr = child
        .stderr
        .take()
        .context("media subprocess stderr pipe was not captured")?;
    let stdout_reader = std::thread::spawn(move || read_pipe(stdout));
    let stderr_reader = std::thread::spawn(move || read_pipe(stderr));
    let started = Instant::now();

    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                break Err(anyhow::anyhow!(
                    "{timeout_label} timed out after {}s",
                    timeout.as_secs()
                ));
            }
            Err(error) => break Err(anyhow::Error::new(error).context("Poll media subprocess")),
        }
    };
    drop(process_group);
    if result.is_err() {
        if let Err(error) = child.kill()
            && child.try_wait()?.is_none()
        {
            return Err(error).context("Terminate media subprocess");
        }
        let _status = child.wait().context("Reap media subprocess")?;
    }
    // Always collect both results, even if one reader failed.
    let stdout_bytes = join_pipe_reader(stdout_reader);
    let stderr_bytes = join_pipe_reader(stderr_reader);
    Ok(Output {
        status: result?,
        stdout: stdout_bytes.with_context(&io_context)?,
        stderr: stderr_bytes.with_context(io_context)?,
    })
}

/// Drains one captured child pipe so subprocess output cannot fill its buffer.
fn read_pipe(mut pipe: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    const READ_BUFFER_BYTES: usize = 8 * 1024;

    let mut bytes = Vec::with_capacity(READ_BUFFER_BYTES);
    let mut chunk = [0_u8; READ_BUFFER_BYTES];
    loop {
        let read = std::io::Read::read(&mut pipe, &mut chunk)?;
        if read == 0 {
            break;
        }

        let remaining = MEDIA_SUBPROCESS_OUTPUT_LIMIT_BYTES.saturating_sub(bytes.len());
        let retain = remaining.min(read);
        let retained = chunk.get(..retain).ok_or_else(|| {
            std::io::Error::other("media output retention exceeded its read buffer")
        })?;
        bytes.extend_from_slice(retained);
    }
    Ok(bytes)
}

/// Resolves one pipe reader without panicking if the reader thread failed.
fn join_pipe_reader(
    reader: std::thread::JoinHandle<std::io::Result<Vec<u8>>>,
) -> std::io::Result<Vec<u8>> {
    reader.join().map_err(|panic| {
        std::io::Error::other(format!(
            "media output reader panicked: {}",
            panic_message(panic.as_ref())
        ))
    })?
}

/// Recover a thread panic message while preserving ordinary string payloads.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

/// Owns the process-group cleanup obligation for one spawned command.
pub(crate) struct ProcessGroupGuard {
    /// Process-group leader identifier captured before waiting on the child.
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    /// Creates a cleanup guard for the spawned process group.
    pub(crate) const fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid
            && let Err(error) = terminate_process_group(pid)
        {
            crate::logging::core_event!(warn, "media::process", pid, error = %error, "failed to terminate media process group");
        }
        #[cfg(not(unix))]
        let _: Option<u32> = self.pid;
    }
}

#[cfg(unix)]
/// Signal only the isolated group created for this child. An empty group is
/// normal after a clean exit. Never invoke a second subprocess on the executor.
fn terminate_process_group(pid: u32) -> std::io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process_group};
    let group = i32::try_from(pid)
        .ok()
        .filter(|&id| id > 1_i32)
        .and_then(Pid::from_raw)
        .ok_or_else(|| std::io::Error::other("invalid media process group"))?;
    match kill_process_group(group, Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
