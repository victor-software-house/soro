//! Worktree, index, symlink, submodule, and ignore checks.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use ctl_git::gix::{
    self, ObjectId,
    index::entry::Mode as IndexMode,
    objs::{self, Kind as ObjKind, tree::EntryKind},
};
use soro_core::GlobMatcher;

use crate::error::GitError;

/// Checks if `repo` has staged, edited, missing, or untracked files.
///
/// Ignores files matched by `.gitignore` or `.git/info/exclude`, and skips
/// submodule folders.
pub(super) fn check_repo_dirty(repo: &gix::Repository) -> Result<bool, GitError> {
    let Some(work_dir) = (!repo.is_bare()).then(|| repo.workdir()).flatten() else {
        return Ok(false);
    };
    let index = repo.index_or_empty().map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("load git index: {err}"),
    })?;

    let mut all_index = BTreeMap::new();
    let mut tracked_files = BTreeMap::new();
    let mut gitlinks = BTreeSet::new();
    for entry in index.entries() {
        let rel = PathBuf::from(entry.path(&index).to_string());
        all_index.insert(rel.clone(), entry.id);
        if entry.mode == IndexMode::COMMIT {
            gitlinks.insert(rel);
        } else {
            tracked_files.insert(rel, entry.id);
        }
    }

    if has_staged_changes(repo, &all_index)? {
        return Ok(true);
    }

    let ignore_rules = load_ignore_rules(repo, work_dir)?;
    let mut disk_entries = Vec::new();
    collect_worktree_entries(work_dir, work_dir, &gitlinks, &mut disk_entries)?;

    let mut seen_tracked = 0_usize;
    for (rel, is_symlink) in &disk_entries {
        if let Some(&expected_oid) = tracked_files.get(rel) {
            seen_tracked += 1;
            if entry_blob_differs(repo, work_dir, rel, *is_symlink, expected_oid)? {
                return Ok(true);
            }
        } else if !ignore_rules.is_ignored(rel) {
            return Ok(true);
        }
    }

    Ok(seen_tracked != tracked_files.len())
}

fn has_staged_changes(
    repo: &gix::Repository,
    all_index: &BTreeMap<PathBuf, ObjectId>,
) -> Result<bool, GitError> {
    let head = repo.head().map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: err.to_string(),
    })?;
    if head.is_unborn() {
        return Ok(!all_index.is_empty());
    }
    let commit = repo.head_commit().map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: err.to_string(),
    })?;
    let tree_id = commit.tree_id().map_err(|err| GitError::Object {
        oid: commit.id.to_string(),
        reason: err.to_string(),
    })?;
    let mut head_entries = BTreeMap::new();
    collect_tree_entries(repo, tree_id.detach(), Path::new(""), &mut head_entries)?;
    Ok(head_entries != *all_index)
}

fn collect_tree_entries(
    repo: &gix::Repository,
    tree_id: ObjectId,
    prefix: &Path,
    out: &mut BTreeMap<PathBuf, ObjectId>,
) -> Result<(), GitError> {
    let tree = repo.find_tree(tree_id).map_err(|err| GitError::Object {
        oid: tree_id.to_string(),
        reason: err.to_string(),
    })?;
    for entry_res in tree.iter() {
        let entry = entry_res.map_err(|err| GitError::Object {
            oid: tree_id.to_string(),
            reason: err.to_string(),
        })?;
        let name = String::from_utf8_lossy(entry.filename());
        let rel = if prefix.as_os_str().is_empty() {
            PathBuf::from(name.as_ref())
        } else {
            prefix.join(name.as_ref())
        };
        if entry.mode().kind() == EntryKind::Tree {
            collect_tree_entries(repo, entry.oid().to_owned(), &rel, out)?;
        } else {
            out.insert(rel, entry.oid().to_owned());
        }
    }
    Ok(())
}

fn entry_blob_differs(
    repo: &gix::Repository,
    work_dir: &Path,
    rel: &Path,
    is_symlink: bool,
    expected_oid: ObjectId,
) -> Result<bool, GitError> {
    let abs = work_dir.join(rel);
    let bytes = if is_symlink {
        let target = fs::read_link(&abs).map_err(|source| GitError::Io { path: abs, source })?;
        target.as_os_str().as_encoded_bytes().to_vec()
    } else {
        fs::read(&abs).map_err(|source| GitError::Io { path: abs, source })?
    };
    let actual_oid =
        objs::compute_hash(repo.object_hash(), ObjKind::Blob, &bytes).map_err(|err| {
            GitError::Object {
                oid: expected_oid.to_string(),
                reason: err.to_string(),
            }
        })?;
    Ok(actual_oid != expected_oid)
}

fn collect_worktree_entries(
    root: &Path,
    dir: &Path,
    gitlinks: &BTreeSet<PathBuf>,
    out: &mut Vec<(PathBuf, bool)>,
) -> Result<(), GitError> {
    let entries = fs::read_dir(dir).map_err(|source| GitError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| GitError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_or_else(|_| path.clone(), Path::to_path_buf);
        if gitlinks.contains(&rel) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(|source| GitError::Io {
            path: path.clone(),
            source,
        })?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            out.push((rel, true));
        } else if file_type.is_dir() {
            collect_worktree_entries(root, &path, gitlinks, out)?;
        } else {
            out.push((rel, false));
        }
    }
    Ok(())
}

struct IgnoreRules {
    matcher: Option<GlobMatcher>,
}

impl IgnoreRules {
    fn is_ignored(&self, rel: &Path) -> bool {
        let Some(matcher) = self.matcher.as_ref() else {
            return false;
        };
        let normalized = rel.to_string_lossy().replace('\\', "/");
        if matcher.is_match(&normalized) {
            return true;
        }
        rel.ancestors()
            .skip(1)
            .filter(|ancestor| !ancestor.as_os_str().is_empty())
            .any(|ancestor| matcher.is_match(&ancestor.to_string_lossy().replace('\\', "/")))
    }
}

fn load_ignore_rules(repo: &gix::Repository, work_dir: &Path) -> Result<IgnoreRules, GitError> {
    let mut patterns = Vec::new();
    for path in [
        repo.git_dir().join("info/exclude"),
        work_dir.join(".gitignore"),
    ] {
        if let Ok(text) = fs::read_to_string(&path) {
            append_gitignore_patterns(&text, &mut patterns);
        }
    }
    if patterns.is_empty() {
        return Ok(IgnoreRules { matcher: None });
    }
    let matcher =
        GlobMatcher::compile(patterns.iter().map(String::as_str), None).map_err(|err| {
            GitError::Protocol {
                message: format!("compile gitignore patterns: {err}"),
            }
        })?;
    Ok(IgnoreRules {
        matcher: Some(matcher),
    })
}

fn append_gitignore_patterns(text: &str, out: &mut Vec<String>) {
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, body) = trimmed
            .strip_prefix('!')
            .map_or((false, trimmed), |rest| (true, rest));
        let cleaned = body.trim_end_matches('/');
        if cleaned.is_empty() {
            continue;
        }
        let prefix = if negated { "!" } else { "" };
        if let Some(anchored) = cleaned.strip_prefix('/') {
            out.push(format!("{prefix}{anchored}"));
            out.push(format!("{prefix}{anchored}/**"));
        } else if cleaned.contains('/') {
            out.push(format!("{prefix}{cleaned}"));
            out.push(format!("{prefix}{cleaned}/**"));
        } else {
            out.extend([
                format!("{prefix}{cleaned}"),
                format!("{prefix}**/{cleaned}"),
                format!("{prefix}{cleaned}/**"),
                format!("{prefix}**/{cleaned}/**"),
            ]);
        }
    }
}
