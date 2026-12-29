//! Background refresh daemon, Unix socket server, and service files for `soro`.
//!
//! Built on [`unixd`], keeping instance locks, private sockets, peer checks,
//! framed messages, and warm caches in one crate.

#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "server")]
#[cfg_attr(docsrs, doc(cfg(feature = "server")))]
pub mod cache;
#[cfg(feature = "client")]
#[cfg_attr(docsrs, doc(cfg(feature = "client")))]
pub mod client;
pub mod error;
pub mod protocol;
#[cfg(feature = "server")]
#[cfg_attr(docsrs, doc(cfg(feature = "server")))]
pub mod server;
#[cfg(feature = "server")]
#[cfg_attr(docsrs, doc(cfg(feature = "server")))]
pub mod service;

pub use soro_core::CoreError;
pub use unixd::{Lifecycle, Limits, PeerPolicy, Protocol};

#[cfg(feature = "server")]
pub use crate::cache::WarmStore;
#[cfg(feature = "client")]
pub use crate::client::DaemonClient;
pub use crate::{
    error::DaemonError,
    protocol::{
        DaemonRequest, DaemonResponse, DaemonStatus, PrePushCheckResult, WarmEntry,
        lifecycle_from_config, limits_from_config,
    },
};
#[cfg(feature = "server")]
pub use crate::{
    server::{BoundDaemon, DaemonServerConfig},
    service::{
        ServiceSpec, SystemdUnits, install_options_from_spec, install_service,
        render_launchd_plist, render_systemd_units, soro_service, uninstall_service,
    },
};

/// Current message format version spoken by `soro` and `soro-daemon`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Returns the default `unixd` protocol for `soro-daemon`.
#[must_use]
pub const fn protocol() -> Protocol {
    Protocol::new(PROTOCOL_VERSION)
}
