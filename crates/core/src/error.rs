//! Error types for `soro-core`.

use thiserror::Error;

/// Error returned when `soro-core` parses or checks a catalog.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum CoreError {
    /// Catalog file is not valid.
    #[error("invalid catalog manifest at {path}: {reason}")]
    InvalidManifest {
        /// Path of the file that failed checks.
        path: String,
        /// Short reason for the failure.
        reason: String,
    },
}

impl CoreError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidManifest { path: _, reason: _ } => "soro.core.invalid_manifest",
        }
    }
}
