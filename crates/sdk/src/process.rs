//! Child process runner with explicit argv, process groups, and timeouts.

use std::{
    collections::BTreeMap,
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};

use bok::Builder;
#[cfg(unix)]
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _},
    process::{Child, Command},
    time,
};

use crate::error::SdkError;

/// Default maximum stdout or stderr bytes buffered per child (1 MiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_048_576;

const KILL_GRACE_PERIOD: Duration = Duration::from_millis(500);

/// Explicit environment policy for a spawned child process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EnvPolicy {
    /// Inherit the parent environment and overlay `env`.
    #[default]
    InheritOverlay,
    /// Clear the parent environment and pass only `env`.
    ClearOnly,
}

/// Parameters for launching one child process via [`run_child`].
#[derive(Debug, Builder)]
pub struct ChildSpec<'a> {
    /// Executable program path or name.
    pub program: &'a str,
    /// Explicit argument vector (no implicit shell splitting).
    pub args: &'a [String],
    /// Working directory for the child process.
    pub cwd: &'a Path,
    /// Environment variables passed to the child.
    pub env: &'a BTreeMap<String, String>,
    /// Whether to clear the inherited environment first.
    #[bok(default)]
    pub env_policy: EnvPolicy,
    /// Optional deadline in seconds (`0` or `None` disables the timeout).
    pub timeout_secs: Option<u64>,
    /// Maximum bytes captured from each of stdout and stderr.
    #[bok(default = DEFAULT_MAX_OUTPUT_BYTES)]
    pub max_output_bytes: usize,
}

/// Captured result from a completed child process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChildOutput {
    /// Numeric exit code when the process exited normally.
    pub exit_code: Option<i32>,
    /// Captured UTF-8 stdout (truncated to `max_output_bytes`).
    pub stdout: String,
    /// Captured UTF-8 stderr (truncated to `max_output_bytes`).
    pub stderr: String,
}

/// Runs one child in its own process group and reaps it before returning.
///
/// Drains stdout and stderr concurrently with byte caps. On timeout, sends
/// `SIGTERM` then `SIGKILL` to the whole process group.
///
/// # Errors
///
/// Returns [`SdkError::Io`] if spawning fails, [`SdkError::ChildTimeout`] if
/// the timeout expires, or [`SdkError::ChildFailed`] on non-zero exit status.
pub async fn run_child(spec: &ChildSpec<'_>) -> Result<ChildOutput, SdkError> {
    let mut argv = Vec::with_capacity(spec.args.len() + 1);
    argv.push(spec.program.to_owned());
    argv.extend(spec.args.iter().cloned());

    let mut cmd = Command::new(spec.program);
    cmd.args(spec.args)
        .current_dir(spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if matches!(spec.env_policy, EnvPolicy::ClearOnly) {
        cmd.env_clear();
    }
    cmd.envs(spec.env);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|source| SdkError::Io {
        path: spec.cwd.to_path_buf(),
        source,
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let cap = spec.max_output_bytes;

    let io_and_wait = async {
        let (stdout_res, stderr_res, status_res) = tokio::join!(
            read_bounded(stdout_pipe, cap),
            read_bounded(stderr_pipe, cap),
            child.wait(),
        );
        (stdout_res, stderr_res, status_res)
    };

    let deadline = spec.timeout_secs.filter(|&secs| secs > 0);
    let outcome = match deadline {
        Some(secs) => {
            if let Ok(done) = time::timeout(Duration::from_secs(secs), io_and_wait).await {
                done
            } else {
                terminate_process_group(&mut child).await;
                return Err(SdkError::ChildTimeout {
                    argv,
                    timeout_secs: secs,
                });
            }
        }
        None => io_and_wait.await,
    };

    let stdout_bytes = outcome.0.map_err(|source| SdkError::Io {
        path: spec.cwd.to_path_buf(),
        source,
    })?;
    let stderr_bytes = outcome.1.map_err(|source| SdkError::Io {
        path: spec.cwd.to_path_buf(),
        source,
    })?;
    let status = outcome.2.map_err(|source| SdkError::Io {
        path: spec.cwd.to_path_buf(),
        source,
    })?;

    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    if !status.success() {
        return Err(SdkError::ChildFailed {
            argv,
            status: format_exit_status(status),
            stderr: stderr.trim().to_owned(),
        });
    }

    Ok(ChildOutput {
        exit_code: status.code(),
        stdout,
        stderr,
    })
}

async fn read_bounded<R>(pipe: Option<R>, cap: usize) -> io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let Some(mut reader) = pipe else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if out.len() < cap {
            let remaining = cap - out.len();
            let take = n.min(remaining);
            if let Some(slice) = chunk.get(..take) {
                out.extend_from_slice(slice);
            }
        }
    }
    Ok(out)
}

async fn terminate_process_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(raw_pid) = child.id()
        && let Ok(signed) = i32::try_from(raw_pid)
        && let Some(pid) = Pid::from_raw(signed)
    {
        let _ = kill_process_group(pid, Signal::TERM);
        if time::timeout(KILL_GRACE_PERIOD, child.wait()).await.is_ok() {
            return;
        }
        let _ = kill_process_group(pid, Signal::KILL);
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

fn format_exit_status(status: ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return format!("signal {signal}");
        }
    }
    status
        .code()
        .map_or_else(|| status.to_string(), |code| format!("exit code {code}"))
}
