//! Typed RPC messages and `unixd` limit conversions for `soro-daemon`.

use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Serialize};
use soro_core::DaemonConfig;
use unixd::{Lifecycle, Limits};

/// Cached upstream branch snapshot for one catalog repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmEntry {
    /// Catalog repository key.
    pub repo_key: String,
    /// Upstream default branch name, if known.
    pub default_branch: Option<String>,
    /// Map of branch name to 40-hex commit hash.
    pub branches: BTreeMap<String, String>,
    /// Unix epoch seconds when this entry was recorded.
    pub updated_at_epoch_secs: u64,
}

/// Live health summary returned by [`DaemonRequest::Status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    /// Process ID of the running daemon.
    pub pid: u32,
    /// Protocol version spoken by this daemon.
    pub protocol: u32,
    /// Number of entries stored in the warm cache.
    pub cached_entries: usize,
    /// Configured frame byte cap.
    pub max_frame_bytes: usize,
    /// Bound Unix socket path.
    pub socket_path: String,
}

/// Pre-push freshness verdict returned by [`DaemonRequest::PrePushCheck`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrePushCheckResult {
    /// Warm cache matches the expected upstream commit.
    Fresh {
        /// Commit hash confirmed in the warm cache.
        oid: String,
    },
    /// Warm cache shows a different upstream commit than the local mirror.
    Stale {
        /// Latest commit hash seen in the warm cache.
        cached_oid: String,
        /// Commit hash expected by the caller.
        expected_oid: String,
    },
    /// Warm cache has no fresh entry for this repo or branch.
    Unknown,
}

/// Request sent from `soro` to `soro-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DaemonRequest {
    /// Lightweight liveness probe.
    Ping,
    /// Query daemon status and warm cache count.
    Status,
    /// Store or refresh one repo's warm branch state.
    PutWarmEntry {
        /// Warm entry to store.
        entry: WarmEntry,
    },
    /// Read one repo's warm branch state from the cache.
    GetWarmEntry {
        /// Catalog repository key.
        repo_key: String,
    },
    /// Check if `expected_oid` matches the cached upstream tip for `branch`.
    PrePushCheck {
        /// Catalog repository key.
        repo_key: String,
        /// Branch name to verify.
        branch: String,
        /// Commit hash on the mirror.
        expected_oid: String,
    },
    /// Request graceful drain and exit.
    Shutdown,
}

/// Response returned by `soro-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DaemonResponse {
    /// Reply to [`DaemonRequest::Ping`].
    Pong {
        /// Protocol version spoken by the daemon.
        protocol: u32,
    },
    /// Reply to [`DaemonRequest::Status`].
    Status(DaemonStatus),
    /// Reply to [`DaemonRequest::PutWarmEntry`].
    Stored {
        /// Repository key stored in the cache.
        repo_key: String,
    },
    /// Reply to [`DaemonRequest::GetWarmEntry`].
    WarmEntry {
        /// Cached entry, or `None` on cache miss.
        entry: Option<WarmEntry>,
    },
    /// Reply to [`DaemonRequest::PrePushCheck`].
    PrePush(PrePushCheckResult),
    /// Reply to [`DaemonRequest::Shutdown`].
    Stopping,
}

/// Converts `soro_core::DaemonConfig` into `unixd::Limits`.
#[must_use]
pub fn limits_from_config(config: &DaemonConfig) -> Limits {
    let mut limits = Limits::default();
    if config.max_frame_bytes > 0 {
        limits.max_frame_bytes = config.max_frame_bytes;
    }
    limits
}

/// Converts `soro_core::DaemonConfig` into `unixd::Lifecycle`.
#[must_use]
pub fn lifecycle_from_config(config: &DaemonConfig) -> Lifecycle {
    let mut lifecycle = Lifecycle::default();
    if config.idle_secs > 0 {
        lifecycle.idle_timeout = Duration::from_secs(config.idle_secs);
    }
    lifecycle
}
