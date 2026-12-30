//! Tree file writing, stale cleanup, path validation, and `.git/index`
//! updates for [`super::checkout_worktree_ref`].

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::{
    collections::BTreeSet,
    fs::{self, Permissions},
    path::{Path, PathBuf},
};

use ctl_git::gix::{
    self, ObjectId,
    index::{File as IndexFile, State as IndexState, write::Options as IndexWriteOptions},
    objs::tree::EntryKind,
    validate::path::{self, component::Options as ComponentOptions},
};
use soro_core::GlobMatcher;

use crate::error::GitError;

#[derive(Debug, Clone, Copy)]
enum BlobMode {
    Regular,
    Executable,
}

const fn component_options() -> ComponentOptions {
    ComponentOptions {
        protect_windows: cfg!(windows),
        protect_hfs: cfg!(target_os = "macos"),
        protect_ntfs: true,
    }
}

pub(super) fn build_validated_index(
    repo: &gix::Repository,
    tree_oid: ObjectId,
) -> Result<IndexState, GitError> {
    IndexState::from_tree(&tree_oid, &repo.objects, component_options()).map_err(|err| {
        GitError::Object {
            oid: tree_oid.to_string(),
            reason: format!("build index from tree: {err}"),
        }
    })
}

pub(super) fn write_validated_index(
    repo: &gix::Repository,
    tree_oid: ObjectId,
    state: IndexState,
) -> Result<(), GitError> {
    let index_path = repo.index_path();
    let index_file = IndexFile::from_state(state, index_path.clone());
    let mut encoded = Vec::new();
    let _ = index_file
        .write_to(&mut encoded, IndexWriteOptions::default())
        .map_err(|err| GitError::Object {
            oid: tree_oid.to_string(),
            reason: format!("encode index: {err}"),
        })?;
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

pub(super) struct TargetTreePaths {
    pub(super) all: BTreeSet<PathBuf>,
    pub(super) gitlinks: BTreeSet<PathBuf>,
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
    let mut gitlinks = BTreeSet::new();
    collect_tree_paths_rec(repo, tree_oid, Path::new(""), &mut paths, &mut gitlinks)?;
    Ok(paths)
}

pub(super) fn collect_validated_tree_paths(
    repo: &gix::Repository,
    tree_oid: ObjectId,
) -> Result<TargetTreePaths, GitError> {
    let mut all = BTreeSet::new();
    let mut gitlinks = BTreeSet::new();
    collect_tree_paths_rec(repo, tree_oid, Path::new(""), &mut all, &mut gitlinks)?;
    Ok(TargetTreePaths { all, gitlinks })
}

fn collect_tree_paths_rec(
    repo: &gix::Repository,
    tree_oid: ObjectId,
    rel_dir: &Path,
    out: &mut BTreeSet<PathBuf>,
    gitlinks: &mut BTreeSet<PathBuf>,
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
        let name = validate_tree_entry_name(entry.filename())?;
        let rel = rel_dir.join(name);
        match entry.mode().kind() {
            EntryKind::Tree => {
                collect_tree_paths_rec(repo, entry.oid().to_owned(), &rel, out, gitlinks)?;
            }
            EntryKind::Commit => {
                gitlinks.insert(rel.clone());
                out.insert(rel);
            }
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link => {
                out.insert(rel);
            }
        }
    }
    Ok(())
}

pub(super) fn ensure_no_unsupported_checkout_filters(
    repo: &gix::Repository,
    tree_oid: ObjectId,
    paths: &BTreeSet<PathBuf>,
) -> Result<(), GitError> {
    let mut patterns = Vec::new();
    if let Ok(info_attr) = fs::read_to_string(repo.git_dir().join("info/attributes")) {
        collect_filter_patterns(&info_attr, &mut patterns);
    }
    if let Ok(tree) = repo.find_tree(tree_oid)
        && let Ok(Some(entry)) = tree.lookup_entry_by_path(".gitattributes")
        && let Ok(obj) = repo.find_object(entry.oid())
    {
        let text = String::from_utf8_lossy(&obj.data);
        collect_filter_patterns(&text, &mut patterns);
    }
    if patterns.is_empty() {
        return Ok(());
    }
    let Ok(matcher) = GlobMatcher::compile(patterns.iter().map(String::as_str), None) else {
        return Ok(());
    };
    for rel in paths {
        let rel_str = rel.to_string_lossy();
        if matcher.is_match(&rel_str) {
            return Err(GitError::Protocol {
                message: format!(
                    "unsupported .gitattributes external filter applies to `{rel_str}`"
                ),
            });
        }
    }
    Ok(())
}

fn collect_filter_patterns(text: &str, patterns: &mut Vec<String>) {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(pattern) = parts.next() else {
            continue;
        };
        let has_external_filter = parts.any(|attr| {
            attr.strip_prefix("filter=")
                .is_some_and(|name| !name.is_empty())
        });
        if has_external_filter {
            patterns.push(pattern.to_owned());
        }
    }
}

fn validate_tree_entry_name(raw: &[u8]) -> Result<String, GitError> {
    let _ = path::component(raw.into(), None, component_options()).map_err(|err| {
        GitError::Protocol {
            message: format!("unsafe tree entry name: {err}"),
        }
    })?;
    let name = String::from_utf8_lossy(raw).into_owned();
    let has_forbidden_sep = name.contains(['/', '\0']) || (cfg!(windows) && name.contains('\\'));
    let unsafe_name = name.is_empty()
        || name == "."
        || name == ".."
        || name.eq_ignore_ascii_case(".git")
        || has_forbidden_sep;
    if unsafe_name {
        return Err(GitError::Protocol {
            message: format!("unsafe tree entry name `{name}`"),
        });
    }
    Ok(name)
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
        let name = validate_tree_entry_name(entry.filename())?;
        let rel = rel_dir.join(name);
        let abs = workdir.join(&rel);
        match entry.mode().kind() {
            EntryKind::Tree => {
                ensure_real_directory(&abs)?;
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
                ensure_real_directory(&abs)?;
                written.insert(rel);
            }
        }
    }
    Ok(())
}

fn ensure_real_directory(abs: &Path) -> Result<(), GitError> {
    if let Ok(meta) = abs.symlink_metadata()
        && !meta.file_type().is_dir()
    {
        fs::remove_file(abs).map_err(|source| GitError::Io {
            path: abs.to_path_buf(),
            source,
        })?;
    }
    fs::create_dir_all(abs).map_err(|source| GitError::Io {
        path: abs.to_path_buf(),
        source,
    })
}

pub(super) fn preflight_dir_replacements(
    workdir: &Path,
    old_paths: &BTreeSet<PathBuf>,
    target: &TargetTreePaths,
) -> Result<(), GitError> {
    for rel in &target.all {
        if target.gitlinks.contains(rel) || has_symlinked_ancestor(workdir, rel) {
            continue;
        }
        let abs = workdir.join(rel);
        let Ok(meta) = abs.symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_dir() && dir_has_untracked_entries(workdir, &abs, old_paths)? {
            return Err(GitError::Protocol {
                message: format!(
                    "cannot replace non-empty directory `{}` with file",
                    rel.display()
                ),
            });
        }
    }
    Ok(())
}

fn has_symlinked_ancestor(workdir: &Path, rel: &Path) -> bool {
    rel.ancestors()
        .skip(1)
        .filter(|parent| !parent.as_os_str().is_empty())
        .any(|parent| {
            workdir
                .join(parent)
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink())
        })
}

fn dir_has_untracked_entries(
    workdir: &Path,
    start_dir: &Path,
    old_paths: &BTreeSet<PathBuf>,
) -> Result<bool, GitError> {
    let mut stack = vec![start_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|source| GitError::Io {
            path: dir.clone(),
            source,
        })?;
        if scan_dir_entries(workdir, &dir, entries, old_paths, &mut stack)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn scan_dir_entries(
    workdir: &Path,
    dir: &Path,
    entries: fs::ReadDir,
    old_paths: &BTreeSet<PathBuf>,
    stack: &mut Vec<PathBuf>,
) -> Result<bool, GitError> {
    for entry_res in entries {
        let entry = entry_res.map_err(|source| GitError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let meta = path.symlink_metadata().map_err(|source| GitError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.file_type().is_dir() {
            if entry.file_name() == ".git" {
                return Ok(true);
            }
            stack.push(path);
        } else if !old_paths.contains(path.strip_prefix(workdir).unwrap_or(&path)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn prepare_file_slot(abs: &Path) -> Result<(), GitError> {
    let Ok(meta) = abs.symlink_metadata() else {
        return Ok(());
    };
    if meta.file_type().is_dir() {
        fs::remove_dir(abs).map_err(|source| GitError::Io {
            path: abs.to_path_buf(),
            source,
        })
    } else if meta.file_type().is_symlink() {
        fs::remove_file(abs).map_err(|source| GitError::Io {
            path: abs.to_path_buf(),
            source,
        })
    } else {
        Ok(())
    }
}

fn write_blob_file(
    repo: &gix::Repository,
    blob_oid: ObjectId,
    abs: &Path,
    mode: BlobMode,
) -> Result<(), GitError> {
    prepare_file_slot(abs)?;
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
    prepare_file_slot(abs)?;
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
        remove_single_stale_entry(&abs)?;
        prune_empty_parents(abs.parent(), workdir);
    }
    Ok(())
}

fn remove_single_stale_entry(abs: &Path) -> Result<(), GitError> {
    let Ok(meta) = abs.symlink_metadata() else {
        return Ok(());
    };
    if meta.file_type().is_dir() {
        let _ = fs::remove_dir(abs);
        Ok(())
    } else {
        fs::remove_file(abs).map_err(|source| GitError::Io {
            path: abs.to_path_buf(),
            source,
        })
    }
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
