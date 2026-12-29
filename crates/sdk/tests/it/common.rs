//! Shared temp workspace helpers for `soro-sdk` integration tests.

#[cfg(all(feature = "git", feature = "tasks"))]
use std::process::Command;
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
