//! Structured error types for `soro-sdk`.

use soro_core::CoreError;
#[cfg(feature = "daemon")]
use soro_daemon::DaemonError;
#[cfg(feature = "forge")]
use soro_forge::ForgeError;
#[cfg(feature = "git")]
use soro_git::GitError;
use thiserror::Error;

/// Top-level error returned by `soro-sdk` workspace orchestration.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SdkError {
    /// Core manifest, lockfile, or planner error.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// Git probing, push, or checkout error.
    #[cfg(feature = "git")]
    #[error(transparent)]
    Git(#[from] GitError),
    /// Forge API or mirror provisioning error.
    #[cfg(feature = "forge")]
    #[error(transparent)]
    Forge(#[from] ForgeError),
    /// Background daemon error.
    #[cfg(feature = "daemon")]
    #[error(transparent)]
    Daemon(#[from] DaemonError),
}

impl SdkError {
    /// Returns the stable dot-namespaced error code for this failure.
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
        }
    }
}
