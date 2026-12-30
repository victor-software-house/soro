//! Shared temp dir and Git commit helpers for `soro-git` tests.

#[cfg(unix)]
use std::process::Command;
use std::{fs, path::Path};

use ctl_fixture::fixture;
use soro_git::gix::{
    self, ObjectId,
    actor::Signature,
    date::Time,
    objs::{Commit, Tree},
};
use tempfile::{TempDir, tempdir};

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Alice")
        .env("GIT_AUTHOR_EMAIL", "alice@acme.test")
        .env("GIT_COMMITTER_NAME", "Alice")
        .env("GIT_COMMITTER_EMAIL", "alice@acme.test")
        .output()
        .expect("spawns git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn make_executable(path: &Path) {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt as _};
    fs::set_permissions(path, Permissions::from_mode(0o755)).expect("sets executable mode");
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn make_non_executable(path: &Path) {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt as _};
    fs::set_permissions(path, Permissions::from_mode(0o644)).expect("sets regular mode");
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn make_symlink(target: &str, link_path: &Path) {
    use std::os::unix::fs as unix_fs;
    unix_fs::symlink(target, link_path).expect("creates symlink");
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn temp_workspace() -> TempDir {
    tempdir().expect("tempdir created")
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn create_test_dir(path: &Path) {
    fs::create_dir_all(path).expect("creates test directory");
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn write_test_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("creates parent directory");
    }
    fs::write(path, content).expect("writes test file");
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn remove_test_dir(path: &Path) {
    fs::remove_dir_all(path).expect("removes test directory");
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn remove_test_file(path: &Path) {
    fs::remove_file(path).expect("removes test file");
}

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn write_commit(
    repo: &gix::Repository,
    parent: Option<ObjectId>,
    message: &str,
) -> ObjectId {
    let empty_tree = Tree::empty();
    let tree_id = repo
        .write_object(&empty_tree)
        .expect("writes empty tree")
        .detach();
    let sig = Signature {
        name: "Alice".into(),
        email: "alice@acme.test".into(),
        time: Time::new(1_700_000_000, 0),
    };
    let commit = Commit {
        tree: tree_id,
        parents: parent.into_iter().collect(),
        author: sig.clone(),
        committer: sig,
        encoding: None,
        message: message.into(),
        extra_headers: Vec::new(),
    };
    repo.write_object(&commit).expect("writes commit").detach()
}

pub(crate) fn broken_gitmodules() -> String {
    fixture!("broken.ini").text()
}
