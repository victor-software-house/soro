//! Pure-Rust ref lookup, checkout, tree writes, and `.git/index` updates.

mod materialize;

use std::{collections::BTreeSet, path::Path};

use ctl_git::gix::{
    self, ObjectId,
    refs::{
        Target, TargetRef,
        transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog},
    },
};

use self::materialize::{
    build_validated_index, collect_head_tree_paths, collect_validated_tree_paths,
    ensure_no_unsupported_checkout_filters, materialize_tree, preflight_dir_replacements,
    remove_stale_paths, write_validated_index,
};
use crate::{
    checkout::{is_ancestor, is_worktree_dirty},
    error::GitError,
    repo_io::{open_repo, parse_full_name},
};

/// Target ref or commit selected for [`checkout_worktree_ref`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutTarget<'a> {
    /// Follow `refs/remotes/<remote>/HEAD` and fast-forward that branch.
    DefaultBranch,
    /// Create or fast-forward local branch `<name>` to `<remote>/<name>`.
    Branch(&'a str),
    /// Detach `HEAD` at a commit SHA, tag, or rev expression.
    Detached(&'a str),
}

/// Result of updating a working tree checkout via [`checkout_worktree_ref`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutRefOutcome {
    /// Checked-out commit hash (40-hex).
    pub head_oid: String,
    /// Checked-out local branch name (`None` when detached).
    pub branch: Option<String>,
}

/// Reads the default branch name from `refs/remotes/<remote_name>/HEAD`.
///
/// # Errors
///
/// Returns [`GitError::Object`] if opening the repository fails.
pub fn resolve_remote_default_branch(
    repo_dir: &Path,
    remote_name: &str,
) -> Result<Option<String>, GitError> {
    let repo = open_repo(repo_dir)?;
    let symref = format!("refs/remotes/{remote_name}/HEAD");
    let prefix = format!("refs/remotes/{remote_name}/");
    let found = repo
        .try_find_reference(&symref)
        .map_err(|err| GitError::Object {
            oid: symref.clone(),
            reason: err.to_string(),
        })?;
    let branch = found.and_then(|reference| match reference.target() {
        TargetRef::Symbolic(name) => name
            .as_bstr()
            .to_string()
            .strip_prefix(&prefix)
            .filter(|b| !b.is_empty())
            .map(str::to_owned),
        TargetRef::Object(_) => None,
    });
    Ok(branch)
}

/// Returns `true` when `full_ref` exists in the repository at `repo_dir`.
///
/// # Errors
///
/// Returns [`GitError::Object`] if opening the repository or reading the ref
/// fails.
pub fn ref_exists(repo_dir: &Path, full_ref: &str) -> Result<bool, GitError> {
    let repo = open_repo(repo_dir)?;
    let found = repo
        .try_find_reference(full_ref)
        .map_err(|err| GitError::Object {
            oid: full_ref.to_owned(),
            reason: err.to_string(),
        })?;
    Ok(found.is_some())
}

/// Checks out `target` into the working tree at `repo_dir`.
///
/// Refuses dirty working trees and non-fast-forward local branch updates.
/// Validates tree paths and writes `.git/index` in pure Rust.
///
/// # Errors
///
/// Returns [`GitError::DirtyWorktree`] when local edits exist.
/// Fails with [`GitError::Protocol`] for missing refs, non-fast-forward
/// branches, unsafe paths, or unsupported checkout filters.
/// Reports [`GitError::Object`] or [`GitError::Io`] on object or disk errors.
pub fn checkout_worktree_ref(
    repo_dir: &Path,
    remote_name: &str,
    target: CheckoutTarget<'_>,
) -> Result<CheckoutRefOutcome, GitError> {
    let repo = open_repo(repo_dir)?;
    let workdir = repo.workdir().ok_or_else(|| GitError::Protocol {
        message: format!(
            "cannot checkout worktree in bare repo {}",
            repo_dir.display()
        ),
    })?;
    if is_worktree_dirty(repo_dir)? {
        return Err(GitError::DirtyWorktree {
            path: repo_dir.to_path_buf(),
        });
    }

    let (branch_opt, target_oid) = resolve_checkout_target(&repo, repo_dir, remote_name, target)?;
    if let Some(branch) = branch_opt.as_deref() {
        verify_fast_forward(&repo, repo_dir, branch, target_oid)?;
    }

    let old_paths = collect_head_tree_paths(&repo)?;
    let commit = repo
        .find_commit(target_oid)
        .map_err(|err| GitError::Object {
            oid: target_oid.to_string(),
            reason: err.to_string(),
        })?;
    let tree_oid = commit
        .tree_id()
        .map_err(|err| GitError::Object {
            oid: target_oid.to_string(),
            reason: err.to_string(),
        })?
        .detach();

    // Validate tree path components, checkout filters, and index state before
    // mutating any files on disk.
    let index_state = build_validated_index(&repo, tree_oid)?;
    let target_paths = collect_validated_tree_paths(&repo, tree_oid)?;
    ensure_no_unsupported_checkout_filters(&repo, tree_oid, &target_paths.all)?;
    preflight_dir_replacements(workdir, &old_paths, &target_paths)?;

    // Remove stale paths before writing so directory/file/symlink replacements
    // never collide.
    remove_stale_paths(workdir, &old_paths, &target_paths.all)?;
    let mut written = BTreeSet::new();
    materialize_tree(&repo, tree_oid, workdir, Path::new(""), &mut written)?;
    write_validated_index(&repo, tree_oid, index_state)?;
    update_head_and_branch(&repo, branch_opt.as_deref(), target_oid)?;

    Ok(CheckoutRefOutcome {
        head_oid: target_oid.to_string(),
        branch: branch_opt,
    })
}

fn resolve_checkout_target(
    repo: &gix::Repository,
    repo_dir: &Path,
    remote_name: &str,
    target: CheckoutTarget<'_>,
) -> Result<(Option<String>, ObjectId), GitError> {
    match target {
        CheckoutTarget::DefaultBranch => {
            let branch =
                resolve_remote_default_branch(repo_dir, remote_name)?.ok_or_else(|| {
                    GitError::Protocol {
                        message: format!(
                            "unable to resolve default branch from {remote_name} HEAD"
                        ),
                    }
                })?;
            let oid = resolve_remote_branch_commit(repo, remote_name, &branch)?;
            Ok((Some(branch), oid))
        }
        CheckoutTarget::Branch(branch) => {
            let oid = resolve_remote_branch_commit(repo, remote_name, branch)?;
            Ok((Some(branch.to_owned()), oid))
        }
        CheckoutTarget::Detached(rev) => {
            let oid = resolve_detached_commit(repo, rev)?;
            Ok((None, oid))
        }
    }
}

fn resolve_remote_branch_commit(
    repo: &gix::Repository,
    remote_name: &str,
    branch: &str,
) -> Result<ObjectId, GitError> {
    let remote_ref = format!("refs/remotes/{remote_name}/{branch}");
    let mut reference = repo
        .try_find_reference(&remote_ref)
        .map_err(|err| GitError::Object {
            oid: remote_ref.clone(),
            reason: err.to_string(),
        })?
        .ok_or_else(|| GitError::Protocol {
            message: format!("remote tracking branch `{remote_ref}` not found"),
        })?;
    peel_to_commit_id(&mut reference, &remote_ref)
}

fn resolve_detached_commit(repo: &gix::Repository, rev: &str) -> Result<ObjectId, GitError> {
    let id = repo
        .rev_parse_single(rev)
        .map_err(|err| GitError::Object {
            oid: rev.to_owned(),
            reason: err.to_string(),
        })?
        .detach();
    let obj = repo.find_object(id).map_err(|err| GitError::Object {
        oid: rev.to_owned(),
        reason: err.to_string(),
    })?;
    let commit = obj.peel_to_commit().map_err(|err| GitError::Object {
        oid: rev.to_owned(),
        reason: err.to_string(),
    })?;
    Ok(commit.id().detach())
}

fn verify_fast_forward(
    repo: &gix::Repository,
    repo_dir: &Path,
    branch: &str,
    target_oid: ObjectId,
) -> Result<(), GitError> {
    let local_ref = format!("refs/heads/{branch}");
    match repo
        .try_find_reference(&local_ref)
        .map_err(|err| GitError::Object {
            oid: local_ref.clone(),
            reason: err.to_string(),
        })? {
        None => Ok(()),
        Some(mut existing) => {
            let local_oid = peel_to_commit_id(&mut existing, &local_ref)?;
            let can_ff = local_oid == target_oid
                || is_ancestor(repo_dir, &local_oid.to_string(), &target_oid.to_string())?;
            if can_ff {
                Ok(())
            } else {
                Err(GitError::Protocol {
                    message: format!(
                        "local branch `{branch}` ({local_oid}) cannot fast-forward to {target_oid}"
                    ),
                })
            }
        }
    }
}

fn update_head_and_branch(
    repo: &gix::Repository,
    branch_opt: Option<&str>,
    target_oid: ObjectId,
) -> Result<(), GitError> {
    if let Some(branch) = branch_opt {
        let branch_ref = parse_full_name(&format!("refs/heads/{branch}"))?;
        let head_ref = parse_full_name("HEAD")?;
        let _ = repo
            .edit_references([
                RefEdit {
                    change: Change::Update {
                        log: LogChange {
                            mode: RefLog::AndReference,
                            force_create_reflog: false,
                            message: "soro checkout".into(),
                        },
                        expected: PreviousValue::Any,
                        new: Target::Object(target_oid),
                    },
                    name: branch_ref.clone(),
                    deref: false,
                },
                RefEdit {
                    change: Change::Update {
                        log: LogChange {
                            mode: RefLog::AndReference,
                            force_create_reflog: false,
                            message: "soro checkout".into(),
                        },
                        expected: PreviousValue::Any,
                        new: Target::Symbolic(branch_ref),
                    },
                    name: head_ref,
                    deref: false,
                },
            ])
            .map_err(|err| GitError::Object {
                oid: target_oid.to_string(),
                reason: format!("update branch `{branch}` and HEAD: {err}"),
            })?;
    } else {
        let head_ref = parse_full_name("HEAD")?;
        let _ = repo
            .edit_reference(RefEdit {
                change: Change::Update {
                    log: LogChange {
                        mode: RefLog::AndReference,
                        force_create_reflog: false,
                        message: "soro detached checkout".into(),
                    },
                    expected: PreviousValue::Any,
                    new: Target::Object(target_oid),
                },
                name: head_ref,
                deref: false,
            })
            .map_err(|err| GitError::Object {
                oid: target_oid.to_string(),
                reason: format!("update detached HEAD: {err}"),
            })?;
    }
    Ok(())
}

fn peel_to_commit_id(
    reference: &mut gix::Reference<'_>,
    label: &str,
) -> Result<ObjectId, GitError> {
    let commit = reference.peel_to_commit().map_err(|err| GitError::Object {
        oid: label.to_owned(),
        reason: err.to_string(),
    })?;
    Ok(commit.id().detach())
}
