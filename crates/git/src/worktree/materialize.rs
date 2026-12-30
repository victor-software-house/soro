//! Tree file writing, stale cleanup, and `.git/index` updates for
//! [`super::checkout_worktree_ref`].

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::{
    collections::BTreeSet,
    fs::{self, Permissions},
    path::{Path, PathBuf},
};

use ctl_git::gix::{
    self, ObjectId,
    index::{State as IndexState, write::Options as IndexWriteOptions},
    objs::tree::EntryKind,
    validate::path::component::Options as ComponentOptions,
};

use crate::error::GitError;

#[derive(Debug, Clone, Copy)]
enum BlobMode {
    Regular,
    Executable,
}

pub(super) fn collect_head_tree_paths(
    repo: &gix::Repository,
) -> Result<BTreeSet<PathBuf>, GitError> {
    let head = repo.head().map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: err.to_string(),
    })?;
    let Some(id) = (!head.is_unborn()).then(|| head.id()).flatten() else {
        return Ok(BTreeSet::new());
    };
    let commit = repo
        .find_commit(id.detach())
        .map_err(|err| GitError::Object {
            oid: id.to_string(),
            reason: err.to_string(),
        })?;
    let tree_oid = commit
        .tree_id()
        .map_err(|err| GitError::Object {
            oid: id.to_string(),
            reason: err.to_string(),
        })?
        .detach();
    let mut paths = BTreeSet::new();
    collect_tree_paths_rec(repo, tree_oid, Path::new(""), &mut paths)?;
    Ok(paths)
}

fn collect_tree_paths_rec(
    repo: &gix::Repository,
    tree_oid: ObjectId,
    rel_dir: &Path,
    out: &mut BTreeSet<PathBuf>,
) -> Result<(), GitError> {
    let tree = repo.find_tree(tree_oid).map_err(|err| GitError::Object {
        oid: tree_oid.to_string(),
        reason: err.to_string(),
    })?;
    for entry_res in tree.iter() {
        let entry = entry_res.map_err(|err| GitError::Object {
            oid: tree_oid.to_string(),
            reason: err.to_string(),
        })?;
        let name = String::from_utf8_lossy(entry.filename()).into_owned();
        let rel = rel_dir.join(name);
        match entry.mode().kind() {
            EntryKind::Tree => collect_tree_paths_rec(repo, entry.oid().to_owned(), &rel, out)?,
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link | EntryKind::Commit => {
                out.insert(rel);
            }
        }
    }
    Ok(())
}

pub(super) fn materialize_tree(
    repo: &gix::Repository,
    tree_oid: ObjectId,
    workdir: &Path,
    rel_dir: &Path,
    written: &mut BTreeSet<PathBuf>,
) -> Result<(), GitError> {
    let tree = repo.find_tree(tree_oid).map_err(|err| GitError::Object {
        oid: tree_oid.to_string(),
        reason: err.to_string(),
    })?;
    for entry_res in tree.iter() {
        let entry = entry_res.map_err(|err| GitError::Object {
            oid: tree_oid.to_string(),
            reason: err.to_string(),
        })?;
        let name = String::from_utf8_lossy(entry.filename()).into_owned();
        let rel = rel_dir.join(name);
        let abs = workdir.join(&rel);
        match entry.mode().kind() {
            EntryKind::Tree => {
                fs::create_dir_all(&abs).map_err(|source| GitError::Io { path: abs, source })?;
                materialize_tree(repo, entry.oid().to_owned(), workdir, &rel, written)?;
            }
            EntryKind::Blob => {
                write_blob_file(repo, entry.oid().to_owned(), &abs, BlobMode::Regular)?;
                written.insert(rel);
            }
            EntryKind::BlobExecutable => {
                write_blob_file(repo, entry.oid().to_owned(), &abs, BlobMode::Executable)?;
                written.insert(rel);
            }
            EntryKind::Link => {
                write_symlink_file(repo, entry.oid().to_owned(), &abs)?;
                written.insert(rel);
            }
            EntryKind::Commit => {
                fs::create_dir_all(&abs).map_err(|source| GitError::Io { path: abs, source })?;
                written.insert(rel);
            }
        }
    }
    Ok(())
}

fn write_blob_file(
    repo: &gix::Repository,
    blob_oid: ObjectId,
    abs: &Path,
    mode: BlobMode,
) -> Result<(), GitError> {
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(|source| GitError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if abs
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        fs::remove_file(abs).map_err(|source| GitError::Io {
            path: abs.to_path_buf(),
            source,
        })?;
    }
    let obj = repo.find_object(blob_oid).map_err(|err| GitError::Object {
        oid: blob_oid.to_string(),
        reason: err.to_string(),
    })?;
    fs::write(abs, &obj.data).map_err(|source| GitError::Io {
        path: abs.to_path_buf(),
        source,
    })?;
    apply_blob_mode(abs, mode)
}

#[cfg(unix)]
fn apply_blob_mode(abs: &Path, mode: BlobMode) -> Result<(), GitError> {
    let perm = match mode {
        BlobMode::Regular => 0o644,
        BlobMode::Executable => 0o755,
    };
    fs::set_permissions(abs, Permissions::from_mode(perm)).map_err(|source| GitError::Io {
        path: abs.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn apply_blob_mode(_abs: &Path, _mode: BlobMode) -> Result<(), GitError> {
    Ok(())
}

fn write_symlink_file(
    repo: &gix::Repository,
    blob_oid: ObjectId,
    abs: &Path,
) -> Result<(), GitError> {
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(|source| GitError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if abs.symlink_metadata().is_ok() {
        let _ = fs::remove_file(abs);
    }
    let obj = repo.find_object(blob_oid).map_err(|err| GitError::Object {
        oid: blob_oid.to_string(),
        reason: err.to_string(),
    })?;
    let target = String::from_utf8_lossy(&obj.data).into_owned();
    create_symlink(&target, abs)
}

#[cfg(unix)]
fn create_symlink(target: &str, abs: &Path) -> Result<(), GitError> {
    symlink(target, abs).map_err(|source| GitError::Io {
        path: abs.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn create_symlink(target: &str, abs: &Path) -> Result<(), GitError> {
    fs::write(abs, target).map_err(|source| GitError::Io {
        path: abs.to_path_buf(),
        source,
    })
}

pub(super) fn remove_stale_paths(
    workdir: &Path,
    old_paths: &BTreeSet<PathBuf>,
    new_paths: &BTreeSet<PathBuf>,
) -> Result<(), GitError> {
    for stale in old_paths.difference(new_paths) {
        let abs = workdir.join(stale);
        if abs.symlink_metadata().is_ok() {
            if abs.is_dir() && !abs.is_symlink() {
                let _ = fs::remove_dir(&abs);
            } else {
                fs::remove_file(&abs).map_err(|source| GitError::Io {
                    path: abs.clone(),
                    source,
                })?;
            }
        }
        prune_empty_parents(abs.parent(), workdir);
    }
    Ok(())
}

fn prune_empty_parents(mut current: Option<&Path>, stop: &Path) {
    while let Some(dir) = current {
        if dir == stop {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        current = dir.parent();
    }
}

pub(super) fn write_tree_index(repo: &gix::Repository, tree_oid: ObjectId) -> Result<(), GitError> {
    let state = IndexState::from_tree(&tree_oid, &repo.objects, ComponentOptions::default())
        .map_err(|err| GitError::Object {
            oid: tree_oid.to_string(),
            reason: format!("build index from tree: {err}"),
        })?;
    let mut encoded = Vec::new();
    let _ = state
        .write_to(&mut encoded, IndexWriteOptions::default())
        .map_err(|err| GitError::Object {
            oid: tree_oid.to_string(),
            reason: format!("encode index: {err}"),
        })?;
    let index_path = repo.index_path();
    let tmp_path = index_path.with_extension("lock.tmp");
    fs::write(&tmp_path, &encoded).map_err(|source| GitError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    fs::rename(&tmp_path, &index_path).map_err(|source| GitError::Io {
        path: index_path,
        source,
    })
}
