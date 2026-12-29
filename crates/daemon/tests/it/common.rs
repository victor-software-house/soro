//! Shared temp workspace helpers for `soro-daemon` integration tests.

use tempfile::{TempDir, tempdir};

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn temp_runtime() -> TempDir {
    tempdir().expect("tempdir created")
}
