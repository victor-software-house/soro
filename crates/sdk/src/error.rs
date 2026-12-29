//! Error types for `soro-sdk`.

use std::{io, path::PathBuf};

use soro_core::CoreError;
#[cfg(feature = "daemon")]
use soro_daemon::DaemonError;
#[cfg(feature = "forge")]
use soro_forge::ForgeError;
#[cfg(feature = "git")]
use soro_git::GitError;
use thiserror::Error;

/// Error returned by `soro-sdk` operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SdkError {
    /// Core manifest, lockfile, or planner error.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// Git probing, push, or checkout error.
    #[cfg(feature = "git")]
    #[cfg_attr(docsrs, doc(cfg(feature = "git")))]
    #[error(transparent)]
    Git(#[from] GitError),
    /// Forge API or mirror setup error.
    #[cfg(feature = "forge")]
    #[cfg_attr(docsrs, doc(cfg(feature = "forge")))]
    #[error(transparent)]
    Forge(#[from] ForgeError),
    /// Background daemon error.
    #[cfg(feature = "daemon")]
    #[cfg_attr(docsrs, doc(cfg(feature = "daemon")))]
    #[error(transparent)]
    Daemon(#[from] DaemonError),
    /// Named task was not declared in the catalog.
    #[error("unknown task `{name}`")]
    TaskNotFound {
        /// Missing task name.
        name: String,
    },
    /// Named target filter was not declared in the catalog.
    #[error("unknown target `{name}`")]
    TargetNotFound {
        /// Missing target name.
        name: String,
    },
    /// Explicit repo key filter did not match any repo in the catalog.
    #[error("unknown repo `{key}`")]
    RepoNotFound {
        /// Missing repo key.
        key: String,
    },
    /// Child process exited with a non-zero status or signal.
    #[error("command `{}` failed ({status}): {stderr}", argv.join(" "))]
    ChildFailed {
        /// Program and arguments run.
        argv: Vec<String>,
        /// Exit code or signal text.
        status: String,
        /// Captured standard error output.
        stderr: String,
    },
    /// Child process exceeded its timeout and was killed.
    #[error("command `{}` timed out after {timeout_secs}s: {stderr}", argv.join(" "))]
    ChildTimeout {
        /// Program and arguments run.
        argv: Vec<String>,
        /// Timeout in seconds.
        timeout_secs: u64,
        /// Captured standard error output before termination.
        stderr: String,
    },
    /// Parsing `forkctl --format json` output failed.
    #[error("parse forkctl json output: {reason}")]
    ForkctlParse {
        /// Short parse failure detail.
        reason: String,
    },
    /// One or more repositories failed during `sync_catalog`.
    #[error("sync failed for {} item(s): {}", failures.len(), failures.join("; "))]
    SyncPartialFailure {
        /// Deterministic per-repo (and optional persistence) failure messages.
        failures: Vec<String>,
    },
    /// Local file read or write failed.
    #[error("io error at {}: {source}", path.display())]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

impl SdkError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Core(err) => err.code(),
            #[cfg(feature = "git")]
            Self::Git(err) => err.code(),
            #[cfg(feature = "forge")]
            Self::Forge(err) => err.code(),
            #[cfg(feature = "daemon")]
            Self::Daemon(err) => err.code(),
            Self::TaskNotFound { name: _ } => "soro.sdk.task_not_found",
            Self::TargetNotFound { name: _ } => "soro.sdk.target_not_found",
            Self::RepoNotFound { key: _ } => "soro.sdk.repo_not_found",
            Self::ChildFailed {
                argv: _,
                status: _,
                stderr: _,
            } => "soro.sdk.child_failed",
            Self::ChildTimeout {
                argv: _,
                timeout_secs: _,
                stderr: _,
            } => "soro.sdk.child_timeout",
            Self::ForkctlParse { reason: _ } => "soro.sdk.forkctl_parse",
            Self::SyncPartialFailure { failures: _ } => "soro.sdk.sync_partial_failure",
            Self::Io { path: _, source: _ } => "soro.sdk.io",
        }
    }
}
