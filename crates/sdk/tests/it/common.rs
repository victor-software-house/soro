//! Shared temp workspace helpers for `soro-sdk` integration tests.

use std::{fs, path::Path};
#[cfg(all(feature = "git", feature = "tasks"))]
use std::{net::TcpListener, path::PathBuf, process::Command};

#[cfg(all(feature = "git", feature = "tasks"))]
use soro_sdk::git::head_commit_hex;
use tempfile::{TempDir, tempdir};

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn temp_workspace() -> TempDir {
    tempdir().expect("tempdir created")
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn create_dir(path: &Path) {
    fs::create_dir_all(path).expect("creates dir");
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn read_text(path: &Path) -> String {
    fs::read_to_string(path).expect("reads test file")
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("runs git helper");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_mixed_sync_and_probe_workspace() -> (TempDir, String) {
    let dir = temp_workspace();
    let origin = dir.path().join("origin/good.git");
    let seed = dir.path().join("seed-good");
    fs::create_dir_all(&seed).expect("creates seed dir");
    run_git(
        dir.path(),
        &["init", "--bare", "-b", "main", "origin/good.git"],
    );
    run_git(&seed, &["init", "-b", "main"]);
    run_git(&seed, &["config", "user.name", "Test"]);
    run_git(&seed, &["config", "user.email", "test@example.com"]);
    fs::write(seed.join("README.md"), "# good\n").expect("writes readme");
    run_git(&seed, &["add", "README.md"]);
    run_git(&seed, &["commit", "-m", "initial"]);
    let origin_str = origin.to_str().expect("utf8 origin");
    run_git(&seed, &["remote", "add", "origin", origin_str]);
    run_git(&seed, &["push", "-u", "origin", "main"]);
    run_git(&seed, &["checkout", "-b", "feature/main"]);
    fs::write(seed.join("feature.txt"), "branch\n").expect("writes feature");
    run_git(&seed, &["add", "feature.txt"]);
    run_git(&seed, &["commit", "-m", "feature branch"]);
    run_git(&seed, &["push", "-u", "origin", "feature/main"]);

    let bad_one = dir.path().join("missing-one.git");
    let bad_two = dir.path().join("missing-two.git");
    let catalog = [
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: clone",
        "repos:",
        "  good:",
        &format!("    upstream: {origin_str}"),
        "    checkout: submodule",
        "    pin: main",
        "  bad_a:",
        &format!("    upstream: {}", bad_one.to_str().expect("utf8 bad_one")),
        "    checkout: submodule",
        "  bad_b:",
        &format!("    upstream: {}", bad_two.to_str().expect("utf8 bad_two")),
        "",
    ]
    .join("\n");
    fs::write(dir.path().join("catalog.yaml"), catalog).expect("writes mixed catalog");
    fs::write(
        dir.path().join(".gitmodules"),
        ctl_fixture::fixture!("workspace/seed.gitmodules").text(),
    )
    .expect("writes seed gitmodules");
    (dir, origin_str.to_owned())
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_swapped_submodule_failure_workspace() -> TempDir {
    let (dir, origin_str) = stage_mixed_sync_and_probe_workspace();
    let bad_one = dir.path().join("missing-one.git");
    let bad_two = dir.path().join("missing-two.git");
    let bad_three = dir.path().join("missing-three.git");
    let catalog = [
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: submodule",
        "repos:",
        "  good:",
        &format!("    upstream: {origin_str}"),
        "    pin: main",
        "  bad_a:",
        "    path: slot-b",
        &format!("    upstream: {}", bad_one.to_str().expect("utf8 bad_one")),
        "  bad_b:",
        "    path: slot-a",
        &format!("    upstream: {}", bad_two.to_str().expect("utf8 bad_two")),
        "  legacy_mod:",
        &format!(
            "    upstream: {}",
            bad_three.to_str().expect("utf8 bad_three")
        ),
        "",
    ]
    .join("\n");
    fs::write(dir.path().join("catalog.yaml"), catalog).expect("writes swapped catalog");
    fs::write(
        dir.path().join(".gitmodules"),
        ctl_fixture::fixture!("workspace/swapped.gitmodules").text(),
    )
    .expect("writes swapped gitmodules");
    dir
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_conflicting_submodule_swap_workspace() -> TempDir {
    let (dir, origin_str) = stage_mixed_sync_and_probe_workspace();
    let bad_one = dir.path().join("missing-one.git");
    let catalog = [
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: submodule",
        "repos:",
        "  good:",
        "    path: slot-a",
        &format!("    upstream: {origin_str}"),
        "    pin: main",
        "  bad_a:",
        "    path: slot-b",
        &format!("    upstream: {}", bad_one.to_str().expect("utf8 bad_one")),
        "",
    ]
    .join("\n");
    fs::write(dir.path().join("catalog.yaml"), catalog).expect("writes conflict catalog");
    fs::write(
        dir.path().join(".gitmodules"),
        ctl_fixture::fixture!("workspace/swapped.gitmodules").text(),
    )
    .expect("writes conflict gitmodules");
    dir
}

#[cfg(all(feature = "git", feature = "tasks"))]
pub(crate) struct SyncProbeFixture {
    pub(crate) dir: TempDir,
    pub(crate) ws: PathBuf,
    pub(crate) catalog_path: PathBuf,
    pub(crate) probe_path: PathBuf,
    pub(crate) up_b: PathBuf,
    pub(crate) missing_up: PathBuf,
    pub(crate) rev_a: String,
    pub(crate) rev_b_dev: String,
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_sync_and_probe_fixture() -> SyncProbeFixture {
    let dir = temp_workspace();
    let up_a = dir.path().join("up-a");
    let up_b = dir.path().join("up-b");
    fs::create_dir_all(&up_a).expect("mkdir up-a");
    fs::create_dir_all(&up_b).expect("mkdir up-b");

    run_git(&up_a, &["init", "-b", "main"]);
    run_git(&up_a, &["config", "user.name", "Test"]);
    run_git(&up_a, &["config", "user.email", "test@example.test"]);
    fs::write(up_a.join("a.txt"), "v1\n").expect("write a.txt");
    run_git(&up_a, &["add", "."]);
    run_git(&up_a, &["commit", "-m", "init a"]);
    let rev_a = head_commit_hex(&up_a)
        .expect("reads head")
        .expect("head exists");

    run_git(&up_b, &["init", "-b", "main"]);
    run_git(&up_b, &["config", "user.name", "Test"]);
    run_git(&up_b, &["config", "user.email", "test@example.test"]);
    fs::write(up_b.join("b.txt"), "v1\n").expect("write b.txt");
    run_git(&up_b, &["add", "."]);
    run_git(&up_b, &["commit", "-m", "init b"]);
    run_git(&up_b, &["checkout", "-b", "dev"]);
    fs::write(up_b.join("dev.txt"), "dev\n").expect("write dev.txt");
    run_git(&up_b, &["add", "."]);
    run_git(&up_b, &["commit", "-m", "dev branch"]);
    let rev_b_dev = head_commit_hex(&up_b)
        .expect("reads dev head")
        .expect("dev head exists");

    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).expect("mkdir ws");
    let alpha_url = up_a.display().to_string();
    let beta_url = up_b.display().to_string();
    let manifest = [
        "schema: 1".to_owned(),
        "catalog:".to_owned(),
        "  dir: repos".to_owned(),
        "  checkout: clone".to_owned(),
        "hooks:".to_owned(),
        "  post_clone:".to_owned(),
        r#"    - "true""#.to_owned(),
        "  post_sync:".to_owned(),
        r#"    - "true""#.to_owned(),
        "repos:".to_owned(),
        "  bare_a:".to_owned(),
        format!("    upstream: {alpha_url}"),
        "    checkout: bare".to_owned(),
        "  branch_b:".to_owned(),
        format!("    upstream: {beta_url}"),
        "    pin: dev".to_owned(),
        "  detached_a:".to_owned(),
        format!("    upstream: {alpha_url}"),
        format!("    pin: {rev_a}"),
    ]
    .join("\n");
    let catalog_path = ws.join("catalog.yaml");
    fs::write(&catalog_path, manifest).expect("writes catalog");

    let missing_up = dir.path().join("gone-upstream");
    let missing_str = missing_up.display().to_string();
    let probe_manifest = [
        "schema: 1".to_owned(),
        "catalog:".to_owned(),
        "  dir: repos".to_owned(),
        "  checkout: clone".to_owned(),
        "repos:".to_owned(),
        "  branch_b:".to_owned(),
        format!("    upstream: {beta_url}"),
        "  cached_broken:".to_owned(),
        format!("    upstream: {missing_str}"),
        "    path: branch_b".to_owned(),
        "    checkout: remote".to_owned(),
        "  uncached_broken:".to_owned(),
        format!("    upstream: {missing_str}"),
        "    path: missing".to_owned(),
    ]
    .join("\n");
    let probe_path = ws.join("probe.yaml");
    fs::write(&probe_path, probe_manifest).expect("writes probe catalog");

    SyncProbeFixture {
        dir,
        ws,
        catalog_path,
        probe_path,
        up_b,
        missing_up,
        rev_a,
        rev_b_dev,
    }
}

#[cfg(all(feature = "git", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_unreachable_ssh_catalog() -> (TempDir, PathBuf, String) {
    let dir = temp_workspace();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).expect("creates ws");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds port");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let upstream = format!("ssh://git@127.0.0.1:{port}/acme/repo.git");
    let manifest = [
        "schema: 1".to_owned(),
        "catalog:".to_owned(),
        "  dir: repos".to_owned(),
        "  checkout: bare".to_owned(),
        "  timeouts:".to_owned(),
        "    http: 5".to_owned(),
        "    transfer: 5".to_owned(),
        "repos:".to_owned(),
        "  ssh_repo:".to_owned(),
        format!("    upstream: {upstream}"),
    ]
    .join("\n");
    let catalog_path = ws.join("catalog.yaml");
    fs::write(&catalog_path, manifest).expect("writes ssh catalog");
    (dir, catalog_path, upstream)
}

#[cfg(all(feature = "git", feature = "forge", feature = "tasks"))]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_mirror_catalog(yaml_lines: &[&str]) -> (TempDir, PathBuf) {
    let dir = temp_workspace();
    let catalog_path = dir.path().join("catalog.yaml");
    fs::write(&catalog_path, yaml_lines.join("\n")).expect("writes mirror catalog");
    (dir, catalog_path)
}
