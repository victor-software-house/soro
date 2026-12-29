//! Shared temp workspace helpers for `soro-sdk` integration tests.

use std::{fs, path::Path};

use tempfile::{TempDir, tempdir};

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn temp_workspace() -> TempDir {
    tempdir().expect("tempdir created")
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn create_dir(path: &Path) {
    fs::create_dir_all(path).expect("creates dir");
}
