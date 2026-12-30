//! Integration tests for `soro-sdk`.

#[cfg(feature = "tasks")]
mod common;
#[cfg(all(feature = "git", feature = "forge", feature = "tasks"))]
mod mirror_sync_ops;
mod sdk_ops;
#[cfg(all(feature = "git", feature = "tasks"))]
mod sync_probe_ops;
