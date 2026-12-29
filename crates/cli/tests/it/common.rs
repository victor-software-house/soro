//! Hermetic CLI runner and `insta` snapshot helpers for `soro`.

use std::{fs, path::Path, process::Command};

use ctl_fixture::fixture;
use insta::{Settings, internals::SettingsBindDropGuard};
use rstest::fixture as rstest_fixture;
use tempfile::{TempDir, tempdir};

pub(crate) struct CliOutput {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn temp_dir() -> TempDir {
    tempdir().expect("tempdir created")
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_workspace_fixture() -> TempDir {
    let dir = temp_dir();
    fs::write(
        dir.path().join("catalog.yaml"),
        fixture!("workspace/catalog.yaml").text(),
    )
    .expect("writes workspace catalog fixture");
    dir
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_broken_fixture() -> TempDir {
    let dir = temp_dir();
    fs::write(
        dir.path().join("catalog.yaml"),
        fixture!("broken/catalog.yaml").text(),
    )
    .expect("writes broken catalog fixture");
    dir
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn run_soro(cwd: &Path, args: &[&str]) -> CliOutput {
    let bin = env!("CARGO_BIN_EXE_soro");
    let home = cwd.join(".test-home");
    fs::create_dir_all(&home).expect("creates private home");
    let out = Command::new(bin)
        .current_dir(cwd)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_RUNTIME_DIR", home.join(".run"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("NO_COLOR", "1")
        .output()
        .expect("runs soro binary");
    CliOutput {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[rstest_fixture]
pub(crate) fn snap_settings() -> SettingsBindDropGuard {
    let mut settings = Settings::clone_current();
    settings.set_omit_expression(true);
    settings.add_filter(r#"/[^\s"]+/(soro-cli[^/\s"]*|\.tmp[^\s"]*)"#, "<TMP>");
    settings.bind_to_scope()
}
