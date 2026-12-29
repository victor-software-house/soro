//! Integration test suite for `soro-daemon`.

#[cfg(all(feature = "client", feature = "server"))]
mod common;
mod daemon_ops;
