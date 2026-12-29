//! Local Git ancestry, dirty checks, and checkout mode setup via `gix`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use bok::Builder;
use ctl_git::gix::{self, ObjectId};
use serde::Serialize;
use soro_core::CheckoutMode;

use crate::error::GitError;

/// Inputs for creating or updating one local checkout.
#[derive(Debug, Clone, Builder)]
pub struct CheckoutSpec<'a> {
    /// Target directory on disk.
    pub target_dir: &'a Path,
    /// Remote URL stored as `origin` when initializing.
    pub remote_url: &'a str,
    /// Checkout mode (`clone`, `submodule`, `bare`, or `remote`).
    pub mode: CheckoutMode,
    /// Optional branch name to track.
    pub branch: Option<&'a str>,
}

/// Result of running [`prepare_checkout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum CheckoutOutcome {
    /// Entry uses `remote` mode; no local checkout was touched.
    RemoteOnly,
    /// New bare or working-tree repo was initialized on disk.
    Initialized {
        /// Checkout directory path.
        path: PathBuf,
        /// Mode applied.
        mode: CheckoutMode,
    },
    /// Existing checkout is clean and ready for updates.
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

/// Reports whether the working tree at `repo_path` has local changes.
///
/// Bare repos always return `Ok(false)`.
///
/// # Errors
///
/// Returns [`GitError::Io`] or [`GitError::Object`] if opening or checking
/// status fails.
pub fn is_worktree_dirty(repo_path: &Path) -> Result<bool, GitError> {
    let repo = open_repo(repo_path)?;
    if repo.is_bare() {
        return Ok(false);
    }
    repo.is_dirty().map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("inspect worktree status: {err}"),
    })
}

/// Reads the current `HEAD` commit hash of `repo_path`, if any.
///
/// # Errors
///
/// Returns [`GitError::Repo`] if repo discovery fails.
pub fn head_commit_hex(repo_path: &Path) -> Result<Option<String>, GitError> {
    let repo = ctl_git::discover(repo_path)?;
    Ok(ctl_git::head_oid(&repo).map(|oid| oid.to_string()))
}

/// Prepares a local checkout directory according to `spec.mode`.
///
/// Never overwrites a dirty working tree: returns [`GitError::DirtyWorktree`]
/// when an existing `clone` or `submodule` checkout has uncommitted edits.
///
/// # Errors
///
/// Returns [`GitError::DirtyWorktree`] for dirty working trees, or
/// [`GitError::Io`] / [`GitError::Object`] on repo setup errors.
pub fn prepare_checkout(spec: &CheckoutSpec<'_>) -> Result<CheckoutOutcome, GitError> {
    match spec.mode {
        CheckoutMode::Remote => Ok(CheckoutOutcome::RemoteOnly),
        CheckoutMode::Bare => prepare_bare(spec.target_dir, spec.remote_url),
        CheckoutMode::Clone | CheckoutMode::Submodule => {
            prepare_worktree(spec.target_dir, spec.remote_url, spec.mode)
        }
    }
}

fn prepare_bare(target_dir: &Path, remote_url: &str) -> Result<CheckoutOutcome, GitError> {
    if target_dir.join("HEAD").exists() {
        let _ = open_repo(target_dir)?;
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
    write_origin_config(&target_dir.join("config"), remote_url)?;
    Ok(CheckoutOutcome::Initialized {
        path: target_dir.to_path_buf(),
        mode: CheckoutMode::Bare,
    })
}

fn prepare_worktree(
    target_dir: &Path,
    remote_url: &str,
    mode: CheckoutMode,
) -> Result<CheckoutOutcome, GitError> {
    if target_dir.join(".git").exists() {
        if is_worktree_dirty(target_dir)? {
            return Err(GitError::DirtyWorktree {
                path: target_dir.to_path_buf(),
            });
        }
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
    write_origin_config(&target_dir.join(".git/config"), remote_url)?;
    Ok(CheckoutOutcome::Initialized {
        path: target_dir.to_path_buf(),
        mode,
    })
}

fn write_origin_config(config_path: &Path, remote_url: &str) -> Result<(), GitError> {
    let mut body = fs::read_to_string(config_path).unwrap_or_default();
    if !body.contains(r#"[remote "origin"]"#) {
        let block = [
            "",
            r#"[remote "origin"]"#,
            &format!("\turl = {remote_url}"),
            "\tfetch = +refs/heads/*:refs/remotes/origin/*",
            "",
        ]
        .join("\n");
        body.push_str(&block);
        fs::write(config_path, body).map_err(|source| GitError::Io {
            path: config_path.to_path_buf(),
            source,
        })?;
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
