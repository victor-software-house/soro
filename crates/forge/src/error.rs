//! Error types for `soro-forge`.

use ctl_forge::{AuthError, HostError};
use thiserror::Error;

/// Error returned by forge auth, host checks, or API calls.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ForgeError {
    /// Forge token lookup failed.
    #[error("forge auth error: {0}")]
    Auth(#[from] AuthError),
    /// Forge host failed allowlist checks.
    #[error("forge host error: {0}")]
    Host(#[from] HostError),
}

impl ForgeError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Auth(_) => "soro.forge.auth",
            Self::Host(_) => "soro.forge.host",
        }
    }
}
