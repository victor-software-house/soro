//! End-to-end CLI snapshot tests for output formats, errors, skills, and verbs.

use insta::{Settings, assert_snapshot, internals::SettingsBindDropGuard};
use rstest::rstest;
use serde_json::Value;

use crate::common::{
    run_soro, snap_settings, stage_broken_fixture, stage_workspace_fixture, temp_dir,
};

#[rstest]
#[case::pretty("pretty")]
#[case::json("json")]
#[case::tsv("tsv")]
#[case::markdown("markdown")]
fn list_renders_all_output_formats(_snap_settings: SettingsBindDropGuard, #[case] format: &str) {
    let suite = stage_workspace_fixture();
    let out = run_soro(suite.path(), &["list", "--format", format]);
    assert_eq!(out.code, 0, "list exits 0: {}", out.stderr);
    assert!(
        !out.stdout.contains('\x1b'),
        "stdout has no ANSI escape sequences"
    );
    if format == "json" {
        let parsed: Value = serde_json::from_str(&out.stdout).expect("valid json stdout");
        assert!(parsed.is_object(), "json root is object");
    }
    let mut settings = Settings::clone_current();
    settings.set_snapshot_suffix(format);
    let _guard = settings.bind_to_scope();
    assert_snapshot!("list_format", out.stdout);
}

#[rstest]
fn init_sync_lock_check_and_run_flow_works_end_to_end(_snap_settings: SettingsBindDropGuard) {
    let dir = temp_dir();
    let init_out = run_soro(dir.path(), &["init", "--dir", ".", "--format", "json"]);
    assert_eq!(init_out.code, 0, "init succeeds: {}", init_out.stderr);
    assert!(dir.path().join("catalog.yaml").exists(), "manifest created");

    let suite = stage_workspace_fixture();
    let dry = run_soro(suite.path(), &["sync", "--dry-run", "--format", "pretty"]);
    assert_eq!(dry.code, 0, "dry-run sync exits 0: {}", dry.stderr);
    assert_snapshot!("sync_dry_run_pretty", dry.stdout);

    let synced = run_soro(suite.path(), &["sync", "--format", "json"]);
    assert_eq!(synced.code, 0, "sync exits 0: {}", synced.stderr);
    assert!(
        suite.path().join("catalog.lock").exists(),
        "sync writes catalog.lock"
    );

    let lock_check = run_soro(suite.path(), &["lock", "--check", "--format", "pretty"]);
    assert_eq!(
        lock_check.code, 0,
        "lock --check passes after sync: {}",
        lock_check.stderr
    );

    let status = run_soro(suite.path(), &["status", "--format", "pretty"]);
    assert_eq!(status.code, 0, "status exits 0: {}", status.stderr);
    assert_snapshot!("status_pretty", status.stdout);

    let check = run_soro(suite.path(), &["check", "--format", "pretty"]);
    assert_eq!(check.code, 0, "check exits 0 after sync: {}", check.stderr);
    assert_snapshot!("check_clean_pretty", check.stdout);

    let task = run_soro(
        suite.path(),
        &["run", "hello", "--target", "core", "--format", "pretty"],
    );
    assert_eq!(task.code, 0, "task run exits 0: {}", task.stderr);
    assert_snapshot!("task_run_pretty", task.stdout);

    let exec = run_soro(
        suite.path(),
        &[
            "exec",
            "--repo",
            "alpha",
            "--format",
            "pretty",
            "--",
            "sh",
            "-c",
            "printf 'exec-ok'",
        ],
    );
    assert_eq!(exec.code, 0, "exec exits 0: {}", exec.stderr);
    assert_snapshot!("exec_pretty", exec.stdout);

    let tree = run_soro(suite.path(), &["tree", "--format", "pretty"]);
    assert_eq!(tree.code, 0, "tree exits 0: {}", tree.stderr);
    assert_snapshot!("tree_pretty", tree.stdout);
}

#[rstest]
#[case::pretty("pretty")]
#[case::json("json")]
fn invalid_manifest_renders_structured_diagnostic(
    _snap_settings: SettingsBindDropGuard,
    #[case] format: &str,
) {
    let suite = stage_broken_fixture();
    let out = run_soro(suite.path(), &["list", "--format", format]);
    assert_eq!(out.code, 2, "invalid manifest exits 2");
    if format == "json" {
        let parsed: Value = serde_json::from_str(&out.stderr).expect("valid json error");
        assert!(parsed.is_object(), "json error is object");
    }
    let mut settings = Settings::clone_current();
    settings.set_snapshot_suffix(format);
    let _guard = settings.bind_to_scope();
    assert_snapshot!("invalid_manifest_error", out.stderr);
}

#[rstest]
fn skill_stub_describe_and_daemon_unit_render_cleanly(_snap_settings: SettingsBindDropGuard) {
    let dir = temp_dir();

    let stub = run_soro(dir.path(), &["skill", "--stub"]);
    assert_eq!(stub.code, 0, "skill --stub exits 0: {}", stub.stderr);
    assert_snapshot!("skill_stub", stub.stdout);

    let describe = run_soro(dir.path(), &["describe", "--format", "json"]);
    assert_eq!(describe.code, 0, "describe exits 0: {}", describe.stderr);
    let catalog: Value = serde_json::from_str(&describe.stdout).expect("valid describe json");
    assert_eq!(catalog["name"], "soro", "describe names soro");

    let unit = run_soro(
        dir.path(),
        &[
            "daemon",
            "unit",
            "--target",
            "systemd",
            "--program",
            "/usr/local/bin/soro",
            "--socket",
            "/run/user/1000/soro/soro.sock",
            "--format",
            "pretty",
        ],
    );
    assert_eq!(unit.code, 0, "daemon unit exits 0: {}", unit.stderr);
    assert_snapshot!("daemon_unit_systemd", unit.stdout);
}
