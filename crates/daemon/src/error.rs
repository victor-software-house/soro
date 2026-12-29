//! Error types for `soro-daemon`.

use thiserror::Error;

/// Error returned by `soro-daemon` socket or service calls.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum DaemonError {
    /// Daemon could not be reached on its Unix socket.
    #[error("daemon unavailable: {reason}")]
    Unavailable {
        /// Short reason the daemon could not be reached.
        reason: String,
    },
}

impl DaemonError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unavailable { reason: _ } => "soro.daemon.unavailable",
        }
    }
}
