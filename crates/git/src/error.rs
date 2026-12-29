//! Structured error types for `soro-git`.

use ctl_git::{RemoteError, RepoError};
use thiserror::Error;

/// Failure returned by pure-Rust Git probing, pushing, or checkout operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GitError {
    /// Parsing a Git remote URL or repository slug failed.
    #[error("invalid git remote: {0}")]
    Remote(#[from] RemoteError),
    /// Inspecting a local Git repository failed.
    #[error("local git repository error: {0}")]
    Repo(#[from] RepoError),
}

impl GitError {
    /// Returns the stable dot-namespaced error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Remote(_) => "soro.git.remote",
            Self::Repo(_) => "soro.git.repo",
        }
    }
}
