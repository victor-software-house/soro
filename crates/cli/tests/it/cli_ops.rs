//! End-to-end CLI snapshot tests for output formats, errors, skills, and verbs.

use insta::{Settings, assert_snapshot, internals::SettingsBindDropGuard};
use rstest::rstest;
use serde_json::Value;

#[cfg(unix)]
use crate::common::{
    make_dirty_and_drift_lockfile, mutate_gitmodules_for_drift, spawn_soro_daemon,
    stage_extended_sync_workspace, stage_pin_variants_workspace, stage_probe_failure_workspace,
};
use crate::common::{
    run_soro, snap_settings, stage_broken_fixture, stage_sync_workspace_fixture,
    stage_workspace_fixture, temp_dir,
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

    let suite = stage_sync_workspace_fixture();
    let dry = run_soro(suite.path(), &["sync", "--dry-run", "--format", "pretty"]);
    assert_eq!(dry.code, 0, "dry-run sync exits 0: {}", dry.stderr);
    assert_snapshot!("sync_dry_run_pretty", dry.stdout);

    let synced = run_soro(suite.path(), &["sync", "--format", "json"]);
    assert_eq!(synced.code, 0, "sync exits 0: {}", synced.stderr);
    assert!(
        suite.path().join("repos/alpha/README.md").is_file(),
        "sync fetched and checked out real upstream commit"
    );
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

    let plist = run_soro(
        dir.path(),
        &[
            "daemon",
            "unit",
            "--target",
            "launchd",
            "--program",
            "/usr/local/bin/soro",
            "--socket",
            "/tmp/soro-v1.sock",
            "--format",
            "pretty",
        ],
    );
    assert_eq!(plist.code, 0, "launchd unit exits 0: {}", plist.stderr);
    assert!(
        plist.stdout.contains("<plist"),
        "launchd unit prints XML plist"
    );

    let comp = run_soro(dir.path(), &["completion", "bash"]);
    assert_eq!(comp.code, 0, "completion bash exits 0: {}", comp.stderr);
    assert!(!comp.stdout.is_empty(), "completion emits script");
}

#[rstest]
fn init_formats_lock_modes_filters_and_error_paths_are_covered() {
    let dir = temp_dir();
    let toml_out = run_soro(
        dir.path(),
        &[
            "init",
            "--dir",
            "t",
            "--manifest-format",
            "toml",
            "--repo-dir",
            "foo: bar",
            "--format",
            "pretty",
        ],
    );
    assert_eq!(toml_out.code, 0, "toml init exits 0: {}", toml_out.stderr);
    let json_out = run_soro(
        dir.path(),
        &[
            "init",
            "--dir",
            "j",
            "--manifest-format",
            "json",
            "--format",
            "json",
        ],
    );
    assert_eq!(json_out.code, 0, "json init exits 0: {}", json_out.stderr);

    let missing_cat = run_soro(dir.path(), &["list"]);
    assert_eq!(missing_cat.code, 2, "missing catalog exits 2");

    let suite = stage_sync_workspace_fixture();
    let bad_jobs = run_soro(suite.path(), &["--jobs", "0", "list"]);
    assert_eq!(bad_jobs.code, 2, "zero jobs exits 2");

    let synced = run_soro(suite.path(), &["--jobs", "2", "sync", "--format", "pretty"]);
    assert_eq!(synced.code, 0, "sync pretty exits 0: {}", synced.stderr);

    let lock_full = run_soro(
        suite.path(),
        &["lock", "--refs", "full", "--format", "pretty"],
    );
    assert_eq!(
        lock_full.code, 0,
        "lock --refs full exits 0: {}",
        lock_full.stderr
    );

    let bad_env = run_soro(suite.path(), &["exec", "--env", "NO_EQUALS", "--", "true"]);
    assert_eq!(bad_env.code, 2, "malformed --env exits 2");

    let fail_exec = run_soro(
        suite.path(),
        &[
            "exec", "--repo", "alpha", "--env", "DEMO=1", "--", "sh", "-c", "exit 7",
        ],
    );
    assert_ne!(fail_exec.code, 0, "failing exec reports non-zero outcome");
}

#[cfg(unix)]
#[rstest]
fn daemon_start_status_stop_and_install_validation_work_via_cli() {
    use std::{thread, time::Duration};

    let dir = temp_dir();
    let runtime_dir = dir.path().join("run");
    let sock_path = runtime_dir.join("soro-v1.sock");
    let mut daemon = spawn_soro_daemon(dir.path(), &runtime_dir);

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(sock_path.exists(), "daemon bound soro-v1.sock");

    let sock_arg = sock_path.to_str().expect("utf8 sock");
    let status = run_soro(
        dir.path(),
        &[
            "daemon", "status", "--socket", sock_arg, "--format", "pretty",
        ],
    );
    assert_eq!(status.code, 0, "daemon status exits 0: {}", status.stderr);
    assert!(
        status.stdout.contains("protocol"),
        "daemon status prints protocol"
    );

    let stop = run_soro(
        dir.path(),
        &["daemon", "stop", "--socket", sock_arg, "--format", "pretty"],
    );
    assert_eq!(stop.code, 0, "daemon stop exits 0: {}", stop.stderr);
    let exit_status = daemon.wait().expect("reaps daemon child");
    assert!(exit_status.success(), "daemon drained cleanly");

    let bad_install = run_soro(
        dir.path(),
        &[
            "daemon",
            "install",
            "--socket",
            "/tmp/mismatched-soro-install.sock",
        ],
    );
    assert_ne!(
        bad_install.code, 0,
        "install with mismatched socket path fails"
    );
}

#[cfg(unix)]
#[rstest]
fn sync_submodules_bare_hooks_locked_and_check_findings_cover_paths() {
    let (suite, stub_forkctl) = stage_extended_sync_workspace();

    let first_sync = run_soro(suite.path(), &["sync", "--format", "pretty"]);
    assert_eq!(
        first_sync.code, 0,
        "first sync exits 0: {}",
        first_sync.stderr
    );
    assert!(
        suite.path().join(".gitmodules").is_file(),
        "gitmodules created"
    );

    let second_sync = run_soro(suite.path(), &["sync", "--format", "pretty"]);
    assert_eq!(
        second_sync.code, 0,
        "second sync exits 0: {}",
        second_sync.stderr
    );

    let forkctl_arg = stub_forkctl.to_str().expect("utf8 stub");
    let status = run_soro(
        suite.path(),
        &[
            "status",
            "--forks",
            "--forkctl-bin",
            forkctl_arg,
            "--format",
            "pretty",
        ],
    );
    assert_eq!(status.code, 0, "status --forks exits 0: {}", status.stderr);

    make_dirty_and_drift_lockfile(suite.path());

    let check = run_soro(
        suite.path(),
        &[
            "check",
            "--forks",
            "--forkctl-bin",
            forkctl_arg,
            "--strict",
            "--format",
            "pretty",
        ],
    );
    assert_ne!(
        check.code, 0,
        "check detects dirty, mirror-behind, and fork lag"
    );
    assert!(
        check.stderr.contains("lags upstream"),
        "check reports live pre-push MirrorBehind finding: stdout={} stderr={}",
        check.stdout,
        check.stderr
    );

    let locked_sync = run_soro(suite.path(), &["sync", "--locked"]);
    assert_ne!(
        locked_sync.code, 0,
        "sync --locked rejects drifted lockfile"
    );
}

#[cfg(unix)]
#[rstest]
fn cli_completions_daemon_errors_and_flag_validation_work() {
    let suite = stage_workspace_fixture();
    let catalog_path = suite.path().join("catalog.yaml");
    let catalog_arg = catalog_path.to_str().expect("utf8 catalog path");

    let comp = run_soro(suite.path(), &["completion", "bash"]);
    assert_eq!(comp.code, 0, "completion bash exits 0: {}", comp.stderr);
    assert!(comp.stdout.contains("soro"), "bash completion names soro");

    let list_explicit = run_soro(
        suite.path(),
        &["--catalog", catalog_arg, "--jobs", "2", "list"],
    );
    assert_eq!(list_explicit.code, 0, "explicit --catalog and --jobs work");

    let bad_jobs = run_soro(suite.path(), &["--jobs", "0", "list"]);
    assert_ne!(bad_jobs.code, 0, "--jobs 0 fails");

    let init_exists = run_soro(suite.path(), &["init"]);
    assert_ne!(
        init_exists.code, 0,
        "init without --force fails on existing"
    );

    let init_force = run_soro(
        suite.path(),
        &["init", "--force", "--manifest-format", "toml"],
    );
    assert_eq!(init_force.code, 0, "init --force toml succeeds");

    let bad_env_empty = run_soro(suite.path(), &["run", "-e", "=bad", "greet"]);
    assert_ne!(bad_env_empty.code, 0, "empty env key rejected");

    let bad_env_no_eq = run_soro(suite.path(), &["run", "-e", "NOEQUALS", "greet"]);
    assert_ne!(bad_env_no_eq.code, 0, "env without = rejected");

    let no_sock = "/tmp/soro-missing-test-daemon.sock";
    let status_err = run_soro(suite.path(), &["daemon", "status", "--socket", no_sock]);
    assert_ne!(status_err.code, 0, "daemon status on missing socket fails");

    let stop_err = run_soro(suite.path(), &["daemon", "stop", "--socket", no_sock]);
    assert_ne!(stop_err.code, 0, "daemon stop on missing socket fails");

    let systemd = run_soro(suite.path(), &["daemon", "unit", "--target", "systemd"]);
    assert_eq!(systemd.code, 0, "default systemd unit renders");

    let launchd = run_soro(suite.path(), &["daemon", "unit", "--target", "launchd"]);
    assert_eq!(launchd.code, 0, "default launchd unit renders");
}

#[cfg(unix)]
#[rstest]
fn sync_pin_variants_lock_modes_and_submodule_drift_cover_paths() {
    let suite = stage_pin_variants_workspace();

    let synced = run_soro(suite.path(), &["sync", "--no-hooks", "--format", "json"]);
    assert_eq!(
        synced.code, 0,
        "pin-variants sync exits 0: {}",
        synced.stderr
    );

    let lock_full = run_soro(
        suite.path(),
        &["lock", "--refs", "full", "--format", "pretty"],
    );
    assert_eq!(
        lock_full.code, 0,
        "lock --refs full succeeds: {}",
        lock_full.stderr
    );

    let lock_summary = run_soro(
        suite.path(),
        &["lock", "--refs", "summary", "--format", "pretty"],
    );
    assert_eq!(
        lock_summary.code, 0,
        "lock --refs summary coerces full lock: {}",
        lock_summary.stderr
    );

    mutate_gitmodules_for_drift(suite.path());
    let check_json = run_soro(suite.path(), &["check", "--strict", "--format", "json"]);
    assert_ne!(check_json.code, 0, "check detects submodule drift");
    let raw = if check_json.stdout.trim().is_empty() {
        &check_json.stderr
    } else {
        &check_json.stdout
    };
    let parsed: Value = serde_json::from_str(raw).expect("valid check json");
    let findings = parsed["findings"].as_array().expect("findings array");
    assert!(
        findings.iter().any(|f| f["finding"] == "submodule-drift"),
        "json check reports submodule-drift"
    );
}

#[cfg(unix)]
#[rstest]
fn check_renders_redacted_probe_failures_for_unreachable_upstreams() {
    let suite = stage_probe_failure_workspace();
    let check = run_soro(suite.path(), &["check", "--format", "pretty"]);
    assert_ne!(
        check.code, 0,
        "check fails when unreachable repo has no cached tips"
    );
    let combined = format!("{}{}", check.stdout, check.stderr);
    assert!(
        !combined.contains("supersecret"),
        "probe failure output redacts url userinfo"
    );
}

#[cfg(unix)]
#[rstest]
fn sync_and_check_run_pure_rust_with_empty_path() {
    use crate::common::run_soro_with_path;

    let suite = stage_sync_workspace_fixture();
    let synced = run_soro_with_path(
        suite.path(),
        &["sync", "--no-hooks", "--format", "json"],
        "",
    );
    assert_eq!(
        synced.code, 0,
        "sync succeeded with empty PATH (zero git binary): {}",
        synced.stderr
    );
    assert!(
        suite.path().join("repos/alpha/README.md").is_file(),
        "pure-Rust checkout materialized working tree"
    );

    let checked = run_soro_with_path(suite.path(), &["check", "--format", "json"], "");
    assert_eq!(
        checked.code, 0,
        "check succeeded with empty PATH (zero git binary): {}",
        checked.stderr
    );
}
