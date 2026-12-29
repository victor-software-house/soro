//! Error types for `soro-git`.

use std::{io, path::PathBuf};

#[cfg(feature = "push")]
use ctl_git::PushError;
use ctl_git::{RemoteError, RepoError};
use thiserror::Error;

/// Error returned by Git probe, push, or checkout work.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GitError {
    /// Parsing a remote URL or repo slug failed.
    #[error("invalid git remote: {0}")]
    Remote(#[from] RemoteError),
    /// Reading a local Git repo failed.
    #[error("local git repo error: {0}")]
    Repo(#[from] RepoError),
    /// Smart HTTP push failed.
    #[cfg(feature = "push")]
    #[cfg_attr(docsrs, doc(cfg(feature = "push")))]
    #[error("git push error: {0}")]
    Push(#[from] PushError),
    /// Smart HTTP request returned a non-200 status.
    #[error("git http {phase} failed with status {status}: {message}")]
    HttpStatus {
        /// Protocol step label.
        phase: &'static str,
        /// HTTP status code.
        status: u16,
        /// Redacted error detail.
        message: String,
    },
    /// Smart HTTP transport or client build error.
    #[error("git http transport error in {phase}: {message}")]
    Transport {
        /// Protocol step label.
        phase: &'static str,
        /// Redacted error detail.
        message: String,
    },
    /// Smart HTTP framing or ref parse error.
    #[error("git protocol error: {message}")]
    Protocol {
        /// Short diagnostic detail.
        message: String,
    },
    /// Working tree has local edits and cannot be reset safely.
    #[error("working tree at {} has uncommitted edits", path.display())]
    DirtyWorktree {
        /// Path of the dirty checkout.
        path: PathBuf,
    },
    /// Expected Git object was missing or malformed.
    #[error("git object error for `{oid}`: {reason}")]
    Object {
        /// Object hash string.
        oid: String,
        /// Short reason for failure.
        reason: String,
    },
    /// Submodule config or sync check failed.
    #[error("submodule error at {}: {reason}", path.display())]
    Submodule {
        /// Path to `.gitmodules` or submodule folder.
        path: PathBuf,
        /// Short reason for failure.
        reason: String,
    },
    /// Filesystem read or write failed.
    #[error("io error at {}: {source}", path.display())]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

impl GitError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Remote(_) => "soro.git.remote",
            Self::Repo(_) => "soro.git.repo",
            #[cfg(feature = "push")]
            Self::Push(_) => "soro.git.push",
            Self::HttpStatus {
                phase: _,
                status: _,
                message: _,
            } => "soro.git.http_status",
            Self::Transport {
                phase: _,
                message: _,
            } => "soro.git.transport",
            Self::Protocol { message: _ } => "soro.git.protocol",
            Self::DirtyWorktree { path: _ } => "soro.git.dirty_worktree",
            Self::Object { oid: _, reason: _ } => "soro.git.object",
            Self::Submodule { path: _, reason: _ } => "soro.git.submodule",
            Self::Io { path: _, source: _ } => "soro.git.io",
        }
    }
}
