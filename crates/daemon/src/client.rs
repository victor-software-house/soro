//! Synchronous zero-Tokio Unix socket RPC client for `soro-daemon`.

use std::{path::PathBuf, time::Duration};

use unixd::{Limits, RpcClient, RpcError};

use crate::{
    error::DaemonError,
    protocol::{DaemonRequest, DaemonResponse, DaemonStatus, PrePushCheckResult, WarmEntry},
};

const DEFAULT_CLIENT_DEADLINE: Duration = Duration::from_secs(5);

/// Blocking one-shot client speaking protocol v1 to `soro-daemon`.
#[derive(Debug, Clone)]
pub struct DaemonClient {
    inner: RpcClient,
    max_frame_bytes: usize,
}

impl DaemonClient {
    /// Creates a client for the Unix socket at `socket_path`.
    #[must_use]
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        let limits = Limits::default();
        let inner = RpcClient::new(socket_path, crate::protocol())
            .with_deadline(DEFAULT_CLIENT_DEADLINE)
            .with_limits(limits);
        Self {
            inner,
            max_frame_bytes: limits.max_frame_bytes,
        }
    }

    /// Overrides the single RPC call deadline.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.inner = self.inner.with_deadline(deadline);
        self
    }

    /// Overrides the framing limits (including `max_frame_bytes`).
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.max_frame_bytes = limits.max_frame_bytes;
        self.inner = self.inner.with_limits(limits);
        self
    }

    /// Sends a liveness probe and returns the daemon's protocol version.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError`] if the daemon is unavailable or returns an
    /// unexpected reply.
    pub fn ping(&self) -> Result<u32, DaemonError> {
        match self.call(&DaemonRequest::Ping)? {
            DaemonResponse::Pong { protocol } => Ok(protocol),
            other @ (DaemonResponse::Status(_)
            | DaemonResponse::Stored { repo_key: _ }
            | DaemonResponse::WarmEntry { entry: _ }
            | DaemonResponse::PrePush(_)
            | DaemonResponse::Stopping) => unexpected_reply("ping", &other),
        }
    }

    /// Queries the daemon's live status summary.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError`] on transport or protocol errors.
    pub fn status(&self) -> Result<DaemonStatus, DaemonError> {
        match self.call(&DaemonRequest::Status)? {
            DaemonResponse::Status(status) => Ok(status),
            other @ (DaemonResponse::Pong { protocol: _ }
            | DaemonResponse::Stored { repo_key: _ }
            | DaemonResponse::WarmEntry { entry: _ }
            | DaemonResponse::PrePush(_)
            | DaemonResponse::Stopping) => unexpected_reply("status", &other),
        }
    }

    /// Stores or refreshes a warm repo state entry in the daemon cache.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError`] on transport, frame-limit, or cache errors.
    pub fn put_warm_entry(&self, entry: WarmEntry) -> Result<String, DaemonError> {
        match self.call(&DaemonRequest::PutWarmEntry { entry })? {
            DaemonResponse::Stored { repo_key } => Ok(repo_key),
            other @ (DaemonResponse::Pong { protocol: _ }
            | DaemonResponse::Status(_)
            | DaemonResponse::WarmEntry { entry: _ }
            | DaemonResponse::PrePush(_)
            | DaemonResponse::Stopping) => unexpected_reply("put-warm-entry", &other),
        }
    }

    /// Reads a cached warm entry for `repo_key`, returning `Ok(None)` on miss.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError`] on transport or cache errors.
    pub fn get_warm_entry(&self, repo_key: &str) -> Result<Option<WarmEntry>, DaemonError> {
        match self.call(&DaemonRequest::GetWarmEntry {
            repo_key: repo_key.to_owned(),
        })? {
            DaemonResponse::WarmEntry { entry } => Ok(entry),
            other @ (DaemonResponse::Pong { protocol: _ }
            | DaemonResponse::Status(_)
            | DaemonResponse::Stored { repo_key: _ }
            | DaemonResponse::PrePush(_)
            | DaemonResponse::Stopping) => unexpected_reply("get-warm-entry", &other),
        }
    }

    /// Checks whether `expected_oid` matches the daemon's cached upstream tip.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError`] on transport or cache errors.
    pub fn pre_push_check(
        &self,
        repo_key: &str,
        branch: &str,
        expected_oid: &str,
    ) -> Result<PrePushCheckResult, DaemonError> {
        match self.call(&DaemonRequest::PrePushCheck {
            repo_key: repo_key.to_owned(),
            branch: branch.to_owned(),
            expected_oid: expected_oid.to_owned(),
        })? {
            DaemonResponse::PrePush(verdict) => Ok(verdict),
            other @ (DaemonResponse::Pong { protocol: _ }
            | DaemonResponse::Status(_)
            | DaemonResponse::Stored { repo_key: _ }
            | DaemonResponse::WarmEntry { entry: _ }
            | DaemonResponse::Stopping) => unexpected_reply("pre-push-check", &other),
        }
    }

    /// Requests graceful daemon drain and shutdown.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError`] on transport or protocol errors.
    pub fn shutdown(&self) -> Result<(), DaemonError> {
        match self.call(&DaemonRequest::Shutdown)? {
            DaemonResponse::Stopping => Ok(()),
            other @ (DaemonResponse::Pong { protocol: _ }
            | DaemonResponse::Status(_)
            | DaemonResponse::Stored { repo_key: _ }
            | DaemonResponse::WarmEntry { entry: _ }
            | DaemonResponse::PrePush(_)) => unexpected_reply("shutdown", &other),
        }
    }

    /// Sends a raw [`DaemonRequest`] and returns the decoded
    /// [`DaemonResponse`].
    ///
    /// # Errors
    ///
    /// Maps `unixd::RpcError` into typed [`DaemonError`] variants.
    pub fn call(&self, request: &DaemonRequest) -> Result<DaemonResponse, DaemonError> {
        self.inner
            .call(request)
            .map_err(|err| map_rpc_error(err, self.max_frame_bytes))
    }
}

fn unexpected_reply<T>(op: &str, reply: &DaemonResponse) -> Result<T, DaemonError> {
    Err(DaemonError::Protocol {
        reason: format!("unexpected daemon reply for `{op}`: {reply:?}"),
    })
}

fn map_rpc_error(err: RpcError, max_frame_bytes: usize) -> DaemonError {
    match err {
        RpcError::Unavailable => DaemonError::Unavailable {
            reason: "socket not listening".to_owned(),
        },
        RpcError::FrameTooLarge => DaemonError::FrameTooLarge {
            limit: max_frame_bytes,
        },
        RpcError::PeerMismatch => DaemonError::PeerRejected,
        RpcError::Remote(fault) => DaemonError::Remote {
            fault_code: fault.code,
            message: fault.message,
        },
        other @ (RpcError::Timeout
        | RpcError::Encode
        | RpcError::Closed
        | RpcError::InvalidFrame
        | RpcError::Spawn(_)
        | RpcError::Lock(_)
        | RpcError::Io(_)
        | _) => DaemonError::Protocol {
            reason: other.to_string(),
        },
    }
}
