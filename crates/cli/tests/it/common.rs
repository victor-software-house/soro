//! Hermetic CLI runner and `insta` snapshot helpers for `soro`.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command},
};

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
pub(crate) fn stage_sync_workspace_fixture() -> TempDir {
    let dir = temp_dir();
    let origin = dir.path().join("origin/alpha.git");
    let seed = dir.path().join("seed-alpha");
    fs::create_dir_all(&seed).expect("creates seed dir");
    run_git(
        dir.path(),
        &["init", "--bare", "-b", "main", "origin/alpha.git"],
    );
    run_git(&seed, &["init", "-b", "main"]);
    run_git(&seed, &["config", "user.name", "Test"]);
    run_git(&seed, &["config", "user.email", "test@example.com"]);
    fs::write(seed.join("README.md"), "# alpha\n").expect("writes readme");
    run_git(&seed, &["add", "README.md"]);
    run_git(&seed, &["commit", "-m", "initial"]);
    run_git(
        &seed,
        &[
            "remote",
            "add",
            "origin",
            origin.to_str().expect("utf8 path"),
        ],
    );
    run_git(&seed, &["push", "-u", "origin", "main"]);

    let catalog = fixture!("workspace/catalog.yaml").text().replace(
        "https://github.com/acme/alpha.git",
        origin.to_str().expect("utf8 path"),
    );
    fs::write(dir.path().join("catalog.yaml"), catalog).expect("writes sync catalog fixture");
    dir
}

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

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn run_soro(cwd: &Path, args: &[&str]) -> CliOutput {
    run_soro_with_path(cwd, args, "/usr/bin:/bin:/usr/local/bin")
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn run_soro_with_path(cwd: &Path, args: &[&str], path_env: &str) -> CliOutput {
    let bin = env!("CARGO_BIN_EXE_soro");
    let home = cwd.join(".test-home");
    fs::create_dir_all(&home).expect("creates private home");
    let mut cmd = Command::new(bin);
    cmd.current_dir(cwd)
        .args(args)
        .env_clear()
        .env("PATH", path_env)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_RUNTIME_DIR", home.join(".run"))
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("NO_COLOR", "1");
    if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let out = cmd.output().expect("runs soro binary");
    CliOutput {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn spawn_soro_daemon(cwd: &Path, runtime_dir: &Path) -> Child {
    let home = cwd.join(".test-home");
    fs::create_dir_all(&home).expect("creates private home");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_soro"));
    cmd.current_dir(cwd)
        .args([
            "daemon",
            "start",
            "--runtime-dir",
            runtime_dir.to_str().expect("utf8 runtime"),
            "--idle-secs",
            "30",
            "--max-frame-bytes",
            "1048576",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin")
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", home.join(".run"))
        .env("NO_COLOR", "1");
    if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    cmd.spawn().expect("spawns soro daemon")
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_extended_sync_workspace() -> (TempDir, PathBuf) {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt as _};

    let suite = stage_sync_workspace_fixture();
    let origin = suite.path().join("origin/alpha.git");
    let origin_str = origin.to_str().expect("utf8 origin");
    let stub_forkctl = suite.path().join("fake-forkctl.sh");
    let script = fixture!("workspace/fake-forkctl.sh").text();
    fs::write(&stub_forkctl, script).expect("writes fake forkctl");
    fs::set_permissions(&stub_forkctl, Permissions::from_mode(0o755)).expect("chmod forkctl");

    let catalog = [
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: clone",
        "  lock_refs: summary",
        "mirror:",
        "  org: acme-mirrors",
        r#"  name_pattern: "hub.{name}""#,
        "hooks:",
        r#"  post_clone: ["printf cloned"]"#,
        r#"  post_sync: ["printf synced"]"#,
        "repos:",
        "  alpha:",
        &format!("    upstream: {origin_str}"),
        "    group: core",
        "    checkout: submodule",
        "    pin: main",
        "    fork:",
        "      repo: acme-forks/alpha",
        "  bare_repo:",
        &format!("    upstream: {origin_str}"),
        "    checkout: bare",
        "  paused:",
        &format!("    upstream: {origin_str}"),
        "    sync: false",
        "",
    ]
    .join("\n");
    fs::write(suite.path().join("catalog.yaml"), catalog).expect("writes extended catalog");
    (suite, stub_forkctl)
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn make_dirty_and_drift_lockfile(root: &Path) {
    use soro_sdk::core::CatalogLock;

    fs::write(root.join("repos/alpha/dirty.txt"), "dirty\n").expect("creates dirty file");
    let lock_path = root.join("catalog.lock");
    let lock_text = fs::read_to_string(&lock_path).expect("reads lockfile");
    let mut lock = CatalogLock::from_toml_str(&lock_text).expect("parses catalog.lock");
    let alpha = lock.repos.get_mut("alpha").expect("alpha entry in lock");
    alpha.branches.insert(
        "main".to_owned(),
        "0000000000000000000000000000000000000000".to_owned(),
    );
    let rendered = lock.to_toml_string().expect("renders mutated lock");
    fs::write(&lock_path, rendered).expect("writes mutated lock");
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_pin_variants_workspace() -> TempDir {
    let suite = stage_sync_workspace_fixture();
    let origin = suite.path().join("origin/alpha.git");
    let origin_str = origin.to_str().expect("utf8 origin");
    let out = Command::new("git")
        .current_dir(suite.path().join("seed-alpha"))
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("reads seed HEAD");
    let head_sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let catalog = [
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: clone",
        "  lock_refs: summary",
        "repos:",
        "  alpha:",
        &format!("    upstream: {origin_str}"),
        "    pin: latest",
        "  head_ref:",
        &format!("    upstream: {origin_str}"),
        "    pin: refs/heads/main",
        "  detached:",
        &format!("    upstream: {origin_str}"),
        &format!("    pin: {head_sha}"),
        "  remote_only:",
        &format!("    upstream: {origin_str}"),
        "    checkout: remote",
        "  submod:",
        &format!("    upstream: {origin_str}"),
        "    checkout: submodule",
        "    pin: main",
        "",
    ]
    .join("\n");
    fs::write(suite.path().join("catalog.yaml"), catalog).expect("writes pin-variants catalog");
    suite
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn mutate_gitmodules_for_drift(root: &Path) {
    fs::write(
        root.join(".gitmodules"),
        fixture!("workspace/drifted.gitmodules").text(),
    )
    .expect("writes drifted gitmodules");
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn stage_probe_failure_workspace() -> TempDir {
    use std::collections::BTreeMap;

    use soro_sdk::core::{CatalogLock, LockedReleases, LockedRepo, LockedTags, RepoLockStatus};

    let suite = stage_sync_workspace_fixture();
    let origin = suite.path().join("origin/alpha.git");
    let origin_str = origin.to_str().expect("utf8 origin");
    let _ = run_soro(suite.path(), &["sync", "--no-hooks"]);

    let secret_url = "http://user:supersecret@127.0.0.1:1/alpha.git";
    let missing_url = suite.path().join("absent.git");
    let missing_str = missing_url.to_str().expect("utf8 missing");
    let catalog = [
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: clone",
        "repos:",
        "  alpha:",
        &format!("    upstream: {secret_url}"),
        "    pin: main",
        "  missing:",
        &format!("    upstream: {missing_str}"),
        "    pin: main",
        "",
    ]
    .join("\n");
    fs::write(suite.path().join("catalog.yaml"), catalog).expect("writes probe failure catalog");
    let mut lock = CatalogLock::default();
    for (key, url) in [("alpha", secret_url), ("missing", missing_str)] {
        lock.repos.insert(
            key.to_owned(),
            LockedRepo {
                repo_id: None,
                upstream: url.to_owned(),
                default_branch: None,
                checkout_rev: None,
                branches: BTreeMap::from([(
                    "main".to_owned(),
                    "0000000000000000000000000000000000000000".to_owned(),
                )]),
                tags: LockedTags::default(),
                releases: LockedReleases::default(),
                provisioned: None,
                status: RepoLockStatus::Active,
            },
        );
    }
    let _ = origin_str;
    let rendered = lock.to_toml_string().expect("renders probe failure lock");
    fs::write(suite.path().join("catalog.lock"), rendered).expect("writes probe failure lock");
    suite
}

#[rstest_fixture]
pub(crate) fn snap_settings() -> SettingsBindDropGuard {
    let mut settings = Settings::clone_current();
    settings.set_omit_expression(true);
    settings.add_filter(r#"/[^\s"]+/(soro-cli[^/\s"]*|\.tmp[^\s"]*)"#, "<TMP>");
    settings.bind_to_scope()
}
