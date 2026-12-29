//! Error types for `soro-daemon`.

use std::{io, path::PathBuf};

use thiserror::Error;
use unixd::Failure;

/// Error returned by `soro-daemon` socket, lock, cache, or service calls.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DaemonError {
    /// Daemon could not be reached on its Unix socket.
    #[error("daemon unavailable: {reason}")]
    Unavailable {
        /// Short reason the daemon could not be reached.
        reason: String,
    },
    /// Another daemon already holds the instance lock.
    #[error("daemon already running (lock held at {})", lock_path.display())]
    AlreadyRunning {
        /// Lock file path already held.
        lock_path: PathBuf,
    },
    /// Message exceeded `max_frame_bytes`.
    #[error("message exceeds frame limit ({limit} bytes)")]
    FrameTooLarge {
        /// Configured byte cap.
        limit: usize,
    },
    /// Peer credentials did not match the expected user.
    #[error("daemon peer credential check failed")]
    PeerRejected,
    /// Socket or runtime path failed private ownership or mode checks.
    #[error("unsafe daemon path: {}", path.display())]
    UnsafePath {
        /// Path that failed validation.
        path: PathBuf,
    },
    /// Warm cache operation failed.
    #[error("daemon cache error: {reason}")]
    Cache {
        /// Cache failure detail.
        reason: String,
    },
    /// Service manager unit render, install, or uninstall failed.
    #[error("daemon service error: {reason}")]
    Service {
        /// Service failure detail.
        reason: String,
    },
    /// Remote daemon handler returned a structured fault.
    #[error("daemon RPC fault `{fault_code}`: {message}")]
    Remote {
        /// Remote fault code.
        fault_code: String,
        /// Remote fault message.
        message: String,
    },
    /// Request failed transport or protocol framing.
    #[error("daemon protocol error: {reason}")]
    Protocol {
        /// Protocol failure detail.
        reason: String,
    },
    /// Filesystem or Unix socket I/O failed.
    #[error("daemon I/O failed at {}: {source}", path.display())]
    Io {
        /// Path where I/O failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

impl DaemonError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unavailable { reason: _ } => "soro.daemon.unavailable",
            Self::AlreadyRunning { lock_path: _ } => "soro.daemon.already_running",
            Self::FrameTooLarge { limit: _ } => "soro.daemon.frame_too_large",
            Self::PeerRejected => "soro.daemon.peer_rejected",
            Self::UnsafePath { path: _ } => "soro.daemon.unsafe_path",
            Self::Cache { reason: _ } => "soro.daemon.cache",
            Self::Service { reason: _ } => "soro.daemon.service",
            Self::Remote {
                fault_code: _,
                message: _,
            } => "soro.daemon.remote",
            Self::Protocol { reason: _ } => "soro.daemon.protocol",
            Self::Io { path: _, source: _ } => "soro.daemon.io",
        }
    }
}

impl Failure for DaemonError {
    fn code(&self) -> &str {
        Self::code(self)
    }

    fn retryable(&self) -> bool {
        matches!(self, Self::Unavailable { reason: _ })
    }
}
