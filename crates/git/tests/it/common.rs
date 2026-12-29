//! Shared temp dir and Git commit helpers for `soro-git` tests.

use std::{fs, path::Path};

use ctl_fixture::fixture;
use soro_git::gix::{
    self, ObjectId,
    actor::Signature,
    date::Time,
    objs::{Commit, Tree},
};
use tempfile::{TempDir, tempdir};

#[expect(clippy::expect_used, reason = "integration test helper")]
pub(crate) fn temp_workspace() -> TempDir {
    tempdir().expect("tempdir created")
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
