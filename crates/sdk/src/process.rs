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

const STRIPPED_GIT_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
];

struct ProcessGroupGuard {
    pgid: Option<u32>,
    armed: bool,
}

impl ProcessGroupGuard {
    const fn new(pgid: Option<u32>) -> Self {
        Self { pgid, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.armed
            && let Some(raw_pid) = self.pgid
            && let Ok(signed) = i32::try_from(raw_pid)
            && let Some(pid) = Pid::from_raw(signed)
        {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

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

/// Captured child process output paired with truncation status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BoundedChildOutput {
    /// Captured exit code, stdout, and stderr.
    pub output: ChildOutput,
    /// True when stdout or stderr exceeded `max_output_bytes` and was capped.
    pub truncated: bool,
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
    run_child_bounded(spec).await.map(|res| res.output)
}

/// Runs one child process and also reports whether captured output hit the
/// byte cap.
///
/// # Errors
///
/// Returns [`SdkError::Io`] if spawning fails, [`SdkError::ChildTimeout`] if
/// the timeout expires, or [`SdkError::ChildFailed`] on non-zero exit status.
pub async fn run_child_bounded(spec: &ChildSpec<'_>) -> Result<BoundedChildOutput, SdkError> {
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
    match spec.env_policy {
        EnvPolicy::ClearOnly => {
            cmd.env_clear();
        }
        EnvPolicy::InheritOverlay => {
            for var in STRIPPED_GIT_ENV_VARS {
                cmd.env_remove(var);
            }
        }
    }
    cmd.envs(spec.env);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|source| SdkError::Io {
        path: if spec.cwd.is_dir() {
            Path::new(spec.program).to_path_buf()
        } else {
            spec.cwd.to_path_buf()
        },
        source,
    })?;
    let pgid = child.id();
    let mut pg_guard = ProcessGroupGuard::new(pgid);

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let cap = spec.max_output_bytes;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();

    let status_res = {
        let io_and_wait = async {
            let (stdout_res, stderr_res, status_res) = tokio::join!(
                read_bounded_into(stdout_pipe, cap, &mut stdout_bytes),
                read_bounded_into(stderr_pipe, cap, &mut stderr_bytes),
                child.wait(),
            );
            (stdout_res, stderr_res, status_res)
        };
        let deadline = spec.timeout_secs.filter(|&secs| secs > 0);
        match deadline {
            Some(secs) => {
                if let Ok(done) = time::timeout(Duration::from_secs(secs), io_and_wait).await {
                    done
                } else {
                    terminate_process_group(&mut child, pgid).await;
                    pg_guard.disarm();
                    return Err(SdkError::ChildTimeout {
                        argv,
                        timeout_secs: secs,
                        stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_owned(),
                    });
                }
            }
            None => io_and_wait.await,
        }
    };
    pg_guard.disarm();

    let stdout_truncated = status_res.0.map_err(|source| SdkError::Io {
        path: spec.cwd.to_path_buf(),
        source,
    })?;
    let stderr_truncated = status_res.1.map_err(|source| SdkError::Io {
        path: spec.cwd.to_path_buf(),
        source,
    })?;
    let status = status_res.2.map_err(|source| SdkError::Io {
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

    Ok(BoundedChildOutput {
        output: ChildOutput {
            exit_code: status.code(),
            stdout,
            stderr,
        },
        truncated: stdout_truncated || stderr_truncated,
    })
}

async fn read_bounded_into<R>(pipe: Option<R>, cap: usize, out: &mut Vec<u8>) -> io::Result<bool>
where
    R: AsyncRead + Unpin,
{
    let Some(mut reader) = pipe else {
        return Ok(false);
    };
    let mut chunk = vec![0_u8; 4096];
    let mut truncated = false;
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
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }
    Ok(truncated)
}

async fn terminate_process_group(child: &mut Child, pgid: Option<u32>) {
    #[cfg(unix)]
    if let Some(raw_pid) = pgid.or_else(|| child.id())
        && let Ok(signed) = i32::try_from(raw_pid)
        && let Some(pid) = Pid::from_raw(signed)
    {
        let _ = kill_process_group(pid, Signal::TERM);
        let _ = time::timeout(KILL_GRACE_PERIOD, child.wait()).await;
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
