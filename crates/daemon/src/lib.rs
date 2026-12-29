//! Background refresh daemon, Unix socket server, and service files for `soro`.
//!
//! Built on [`unixd`], keeping instance locks, private sockets, peer checks,
//! framed messages, and warm caches in one crate.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;

pub use soro_core::CoreError;
pub use unixd::{Limits, Protocol};

pub use crate::error::DaemonError;

/// Current message format version spoken by `soro` and `soro-daemon`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Returns the default `unixd` protocol for `soro-daemon`.
#[must_use]
pub const fn protocol() -> Protocol {
    Protocol::new(PROTOCOL_VERSION)
}

#[cfg(test)]
mod tests {
    use super::{DaemonError, PROTOCOL_VERSION, protocol};

    #[test]
    fn protocol_and_daemon_error_metadata() {
        assert_eq!(protocol().get(), PROTOCOL_VERSION, "protocol version");
        let err = DaemonError::Unavailable {
            reason: "socket closed".to_owned(),
        };
        assert_eq!(err.code(), "soro.daemon.unavailable", "daemon error code");
    }
}
