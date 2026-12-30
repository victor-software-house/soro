//! Integration tests for `soro-sdk`.

#[cfg(feature = "tasks")]
mod common;
mod sdk_ops;
#[cfg(all(feature = "git", feature = "tasks"))]
mod sync_probe_ops;
