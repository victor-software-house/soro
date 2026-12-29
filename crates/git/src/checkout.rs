//! Local Git ancestry, dirty checks, and checkout mode setup via `gix`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use bok::Builder;
use ctl_git::gix::{
    self, ObjectId,
    objs::{self, Kind as ObjKind},
};
use serde::Serialize;
use soro_core::CheckoutMode;

use crate::error::GitError;

/// Inputs for creating or updating one local checkout.
#[derive(Debug, Clone, Builder)]
pub struct CheckoutSpec<'a> {
    /// Target directory on disk.
    pub target_dir: &'a Path,
    /// Remote URL stored as `origin` when initializing or updating.
    pub remote_url: &'a str,
    /// Checkout mode (`clone`, `submodule`, `bare`, or `remote`).
    pub mode: CheckoutMode,
    /// Optional branch name written to `HEAD` when initializing.
    pub branch: Option<&'a str>,
}

/// Result of running [`prepare_checkout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum CheckoutOutcome {
    /// Entry uses `remote` mode; no local checkout was touched.
    RemoteOnly,
    /// Bare or working-tree repo was initialized on disk.
    Initialized {
        /// Checkout directory path.
        path: PathBuf,
        /// Mode applied.
        mode: CheckoutMode,
    },
    /// Existing checkout is clean and its `origin` URL is up to date.
    Ready {
        /// Checkout directory path.
        path: PathBuf,
        /// Mode verified.
        mode: CheckoutMode,
    },
}

/// Checks if `ancestor_hex` is an ancestor of `descendant_hex` in `repo_path`.
///
/// # Errors
///
/// Returns [`GitError::Object`] if an object ID (OID) is invalid or commit walk
/// fails, or [`GitError::Io`] if the repo cannot be opened.
pub fn is_ancestor(
    repo_path: &Path,
    ancestor_hex: &str,
    descendant_hex: &str,
) -> Result<bool, GitError> {
    let ancestor = parse_oid(ancestor_hex)?;
    let descendant = parse_oid(descendant_hex)?;
    if ancestor == descendant {
        return Ok(true);
    }
    let repo = open_repo(repo_path)?;
    let walk = repo
        .rev_walk([descendant])
        .all()
        .map_err(|err| GitError::Object {
            oid: descendant_hex.to_owned(),
            reason: err.to_string(),
        })?;
    for info in walk {
        let info = info.map_err(|err| GitError::Object {
            oid: descendant_hex.to_owned(),
            reason: err.to_string(),
        })?;
        if info.id == ancestor {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reports whether the working tree at `repo_path` has modified, deleted, or
/// untracked files.
///
/// Bare repos always return `Ok(false)`.
///
/// # Errors
///
/// Returns [`GitError::Io`] or [`GitError::Object`] if opening or checking
/// status fails.
pub fn is_worktree_dirty(repo_path: &Path) -> Result<bool, GitError> {
    let repo = open_repo(repo_path)?;
    let Some(work_dir) = (!repo.is_bare()).then(|| repo.workdir()).flatten() else {
        return Ok(false);
    };
    let index = repo.index_or_empty().map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("load git index: {err}"),
    })?;

    let mut tracked = BTreeMap::new();
    for entry in index.entries() {
        let rel = entry.path(&index).to_string();
        tracked.insert(PathBuf::from(rel), entry.id);
    }

    let mut disk_files = Vec::new();
    collect_worktree_files(work_dir, work_dir, &mut disk_files)?;

    for rel in &disk_files {
        if is_file_modified_or_untracked(&repo, work_dir, &tracked, rel)? {
            return Ok(true);
        }
    }

    Ok(disk_files.len() != tracked.len())
}

fn is_file_modified_or_untracked(
    repo: &gix::Repository,
    work_dir: &Path,
    tracked: &BTreeMap<PathBuf, ObjectId>,
    rel: &Path,
) -> Result<bool, GitError> {
    let Some(&expected_oid) = tracked.get(rel) else {
        return Ok(true);
    };
    let abs = work_dir.join(rel);
    let bytes = fs::read(&abs).map_err(|source| GitError::Io { path: abs, source })?;
    let actual_oid =
        objs::compute_hash(repo.object_hash(), ObjKind::Blob, &bytes).map_err(|err| {
            GitError::Object {
                oid: expected_oid.to_string(),
                reason: err.to_string(),
            }
        })?;
    Ok(actual_oid != expected_oid)
}

/// Reads the current `HEAD` commit hash of the exact repo at `repo_path`, if
/// any.
///
/// Opens `repo_path` directly without walking parent folders.
///
/// # Errors
///
/// Returns [`GitError::Object`] if `repo_path` is not a valid Git repo.
pub fn head_commit_hex(repo_path: &Path) -> Result<Option<String>, GitError> {
    let repo = open_repo(repo_path)?;
    Ok(ctl_git::head_oid(&repo).ok().map(|oid| oid.to_string()))
}

/// Prepares a local checkout directory according to `spec.mode`.
///
/// Never overwrites a dirty working tree: returns [`GitError::DirtyWorktree`]
/// when an existing `clone` or `submodule` checkout has uncommitted or
/// untracked files. Keeps the `origin` remote URL and optional branch `HEAD`
/// aligned with `spec`.
///
/// # Errors
///
/// Returns [`GitError::DirtyWorktree`] for dirty working trees, or
/// [`GitError::Io`] / [`GitError::Object`] on repo setup errors.
pub fn prepare_checkout(spec: &CheckoutSpec<'_>) -> Result<CheckoutOutcome, GitError> {
    match spec.mode {
        CheckoutMode::Remote => Ok(CheckoutOutcome::RemoteOnly),
        CheckoutMode::Bare => prepare_bare(spec.target_dir, spec.remote_url, spec.branch),
        CheckoutMode::Clone | CheckoutMode::Submodule => {
            prepare_worktree(spec.target_dir, spec.remote_url, spec.branch, spec.mode)
        }
    }
}

fn prepare_bare(
    target_dir: &Path,
    remote_url: &str,
    branch: Option<&str>,
) -> Result<CheckoutOutcome, GitError> {
    let config_path = target_dir.join("config");
    let head_path = target_dir.join("HEAD");
    if head_path.exists() {
        let _ = open_repo(target_dir)?;
        sync_origin_config(&config_path, remote_url)?;
        if let Some(branch_name) = branch {
            write_symbolic_head(&head_path, branch_name)?;
        }
        return Ok(CheckoutOutcome::Ready {
            path: target_dir.to_path_buf(),
            mode: CheckoutMode::Bare,
        });
    }
    fs::create_dir_all(target_dir).map_err(|source| GitError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    let _ = gix::init_bare(target_dir).map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("init bare repo: {err}"),
    })?;
    sync_origin_config(&config_path, remote_url)?;
    if let Some(branch_name) = branch {
        write_symbolic_head(&head_path, branch_name)?;
    }
    Ok(CheckoutOutcome::Initialized {
        path: target_dir.to_path_buf(),
        mode: CheckoutMode::Bare,
    })
}

fn prepare_worktree(
    target_dir: &Path,
    remote_url: &str,
    branch: Option<&str>,
    mode: CheckoutMode,
) -> Result<CheckoutOutcome, GitError> {
    let git_dir = target_dir.join(".git");
    if git_dir.exists() {
        if is_worktree_dirty(target_dir)? {
            return Err(GitError::DirtyWorktree {
                path: target_dir.to_path_buf(),
            });
        }
        let repo = open_repo(target_dir)?;
        let config_path = repo.git_dir().join("config");
        sync_origin_config(&config_path, remote_url)?;
        return Ok(CheckoutOutcome::Ready {
            path: target_dir.to_path_buf(),
            mode,
        });
    }
    fs::create_dir_all(target_dir).map_err(|source| GitError::Io {
        path: target_dir.to_path_buf(),
        source,
    })?;
    let _ = gix::init(target_dir).map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("init repo: {err}"),
    })?;
    sync_origin_config(&git_dir.join("config"), remote_url)?;
    if let Some(branch_name) = branch {
        write_symbolic_head(&git_dir.join("HEAD"), branch_name)?;
    }
    Ok(CheckoutOutcome::Initialized {
        path: target_dir.to_path_buf(),
        mode,
    })
}

fn write_symbolic_head(head_path: &Path, branch: &str) -> Result<(), GitError> {
    if branch.is_empty()
        || branch.contains("..")
        || branch.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err(GitError::Protocol {
            message: format!("invalid branch name `{branch}`"),
        });
    }
    let content = format!("ref: refs/heads/{branch}\n");
    fs::write(head_path, content).map_err(|source| GitError::Io {
        path: head_path.to_path_buf(),
        source,
    })
}

fn sync_origin_config(config_path: &Path, remote_url: &str) -> Result<(), GitError> {
    if remote_url.bytes().any(|b| b.is_ascii_control()) {
        return Err(GitError::Protocol {
            message: "remote URL contains control characters".to_owned(),
        });
    }
    let existing = fs::read_to_string(config_path).map_err(|source| GitError::Io {
        path: config_path.to_path_buf(),
        source,
    })?;
    let updated = upsert_origin_url(&existing, remote_url);
    if updated != existing {
        fs::write(config_path, updated).map_err(|source| GitError::Io {
            path: config_path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

fn upsert_origin_url(config: &str, remote_url: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut in_origin = false;
    let mut found_origin = false;
    let mut updated_url = false;

    for line in config.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_origin && !updated_url {
                lines.push(format!("\turl = {remote_url}"));
                updated_url = true;
            }
            in_origin = trimmed == r#"[remote "origin"]"#;
            if in_origin {
                found_origin = true;
            }
            lines.push(line.to_owned());
            continue;
        }
        if in_origin
            && trimmed
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == "url")
        {
            lines.push(format!("\turl = {remote_url}"));
            updated_url = true;
        } else {
            lines.push(line.to_owned());
        }
    }

    if in_origin && !updated_url {
        lines.push(format!("\turl = {remote_url}"));
    }
    if !found_origin {
        lines.push(r#"[remote "origin"]"#.to_owned());
        lines.push(format!("\turl = {remote_url}"));
        lines.push("\tfetch = +refs/heads/*:refs/remotes/origin/*".to_owned());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn collect_worktree_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), GitError> {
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
        let meta = entry.metadata().map_err(|source| GitError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.is_dir() {
            collect_worktree_files(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn open_repo(path: &Path) -> Result<gix::Repository, GitError> {
    gix::open(path).map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("open repo {}: {err}", path.display()),
    })
}

fn parse_oid(hex: &str) -> Result<ObjectId, GitError> {
    ObjectId::from_hex(hex.as_bytes()).map_err(|err| GitError::Object {
        oid: hex.to_owned(),
        reason: err.to_string(),
    })
}
