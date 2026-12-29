//! Error types for `soro-forge`.

use std::{io, path::PathBuf};

#[cfg(feature = "github")]
use ctl_forge::github::GitHubError;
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
    /// GitHub REST or GraphQL API call failed.
    #[cfg(feature = "github")]
    #[cfg_attr(docsrs, doc(cfg(feature = "github")))]
    #[error("github api error: {0}")]
    GitHub(#[from] GitHubError),
    /// Repository slug could not be split into `owner/repo`.
    #[error("invalid repository slug `{slug}`")]
    InvalidSlug {
        /// Raw slug string.
        slug: String,
    },
    /// Release asset size exceeded the configured limit.
    #[error("release asset `{asset}` ({size} bytes) exceeds limit of {limit} bytes")]
    AssetTooLarge {
        /// Asset filename.
        asset: String,
        /// Observed asset byte size.
        size: u64,
        /// Configured `max_asset_bytes` cap.
        limit: u64,
    },
    /// Local file I/O failed.
    #[error("io error at {}: {source}", path.display())]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

impl ForgeError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Auth(_) => "soro.forge.auth",
            Self::Host(_) => "soro.forge.host",
            #[cfg(feature = "github")]
            Self::GitHub(_) => "soro.forge.github",
            Self::InvalidSlug { slug: _ } => "soro.forge.invalid_slug",
            Self::AssetTooLarge {
                asset: _,
                size: _,
                limit: _,
            } => "soro.forge.asset_too_large",
            Self::Io { path: _, source: _ } => "soro.forge.io",
        }
    }
}
