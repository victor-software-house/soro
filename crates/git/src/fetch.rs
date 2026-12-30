//! Pure-Rust local and Smart HTTP `git-upload-pack` fetch built on
//! `ctl_git::gix` and `reqwest`.

#[cfg(feature = "push")]
mod pack_unpack;
#[cfg(feature = "push")]
mod smart_http;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

use bok::Builder;
use ctl_git::gix::{
    self, ObjectId,
    objs::{Exists as _, Kind as ObjKind, Write as _, tree::EntryKind},
    refs::{
        FullName, Target,
        transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog},
    },
};
#[cfg(feature = "push")]
use ctl_git::{AllowedHosts, HttpAuth};

use crate::{
    error::GitError,
    probe::{RemoteRefSnapshot, discover_local_refs},
    repo_io::{open_repo, parse_full_name, parse_oid},
};

const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(300);

/// Classified Git remote transport kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTransport {
    /// Local filesystem bare or working-tree Git directory.
    Local(PathBuf),
    /// Smart HTTP or HTTPS remote URL.
    SmartHttp(String),
    /// SSH remote (`ssh://...` or `user@host:path`).
    Ssh(String),
}

/// Classifies `raw` into a [`RemoteTransport`] without touching the network.
#[must_use]
pub fn classify_remote(raw: &str) -> RemoteTransport {
    let trimmed = raw.trim();
    match trimmed.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("file") => {
            let local = rest.strip_prefix("localhost").unwrap_or(rest);
            RemoteTransport::Local(PathBuf::from(local))
        }
        Some((scheme, _))
            if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") =>
        {
            RemoteTransport::SmartHttp(trimmed.to_owned())
        }
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("ssh") => {
            RemoteTransport::Ssh(trimmed.to_owned())
        }
        _ if is_scp_remote(trimmed) => RemoteTransport::Ssh(trimmed.to_owned()),
        _ => RemoteTransport::Local(PathBuf::from(trimmed)),
    }
}

/// Extracts the remote host for per-host concurrency limiting from scheme URLs
/// (`https://host/path`, `ssh://user@host/path`, `http://[::1]:8080/path`) and
/// shorthand SSH URLs (`git@host:owner/repo.git`). Returns `"local"` for local
/// paths.
#[must_use]
pub fn remote_host(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return "local";
        }
        let authority = rest.split('/').next().unwrap_or("");
        let host_port = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let host = extract_host_without_port(host_port);
        return if host.is_empty() { "local" } else { host };
    }
    if is_scp_remote(trimmed)
        && let Some((left, _)) = trimmed.split_once(':')
    {
        let host = left.rsplit_once('@').map_or(left, |(_, host)| host);
        if !host.is_empty() {
            return host;
        }
    }
    "local"
}

fn extract_host_without_port(host_port: &str) -> &str {
    if host_port.starts_with('[') {
        host_port
            .find(']')
            .and_then(|end| host_port.get(..=end))
            .unwrap_or(host_port)
    } else {
        host_port
            .split_once(':')
            .map_or(host_port, |(host, _)| host)
    }
}

fn is_scp_remote(raw: &str) -> bool {
    let Some((left, right)) = raw.split_once(':') else {
        return false;
    };
    let is_windows_drive =
        left.len() == 1 && left.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    !left.is_empty()
        && !right.is_empty()
        && !left.contains('/')
        && !left.contains('\\')
        && !right.starts_with("//")
        && !is_windows_drive
}

/// Inputs for [`fetch_remote`].
#[derive(Debug, Builder)]
pub struct FetchRequest<'a> {
    /// Target local repository directory (bare or working tree).
    pub repo_dir: &'a Path,
    /// Remote repository path or URL.
    pub remote_url: &'a str,
    /// Local remote tracking namespace (defaults to `"origin"`).
    #[bok(default = "origin")]
    pub remote_name: &'a str,
    /// Host allowlist and scheme policy for Smart HTTP fetches.
    #[cfg(feature = "push")]
    #[cfg_attr(docsrs, doc(cfg(feature = "push")))]
    pub allowed_hosts: Option<&'a AllowedHosts>,
    /// Optional HTTP authentication credentials for Smart HTTP fetches.
    #[cfg(feature = "push")]
    #[cfg_attr(docsrs, doc(cfg(feature = "push")))]
    pub auth: Option<&'a HttpAuth>,
    /// Request timeout for network fetches.
    #[bok(default = DEFAULT_FETCH_TIMEOUT)]
    pub timeout: Duration,
}

/// Summary of refs and objects synchronized by [`fetch_remote`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchOutcome {
    /// Advertised default branch, branches, and tags fetched from the remote.
    pub snapshot: RemoteRefSnapshot,
    /// Number of objects written into the local object store during this fetch.
    pub objects_written: usize,
}

/// Fetches branches, tags, and reachable objects from `request.remote_url`
/// into `request.repo_dir` using pure Rust (`gix` + Smart HTTP), pruning
/// removed remote branches and updating `refs/remotes/<remote>/HEAD`.
///
/// # Errors
///
/// Returns [`GitError::Protocol`] for unsupported transports or malformed wire
/// frames, [`GitError::Transport`] / [`GitError::HttpStatus`] on HTTP errors,
/// or [`GitError::Object`] / [`GitError::Io`] on local object or ref failures.
pub fn fetch_remote(request: &FetchRequest<'_>) -> Result<FetchOutcome, GitError> {
    match classify_remote(request.remote_url) {
        RemoteTransport::Local(src_path) => {
            fetch_local_repo(&src_path, request.repo_dir, request.remote_name)
        }
        RemoteTransport::SmartHttp(url) => fetch_smart_http(request, &url),
        RemoteTransport::Ssh(url) => Err(GitError::Protocol {
            message: format!(
                "SSH remote `{url}` is not supported by pure-Rust transport; use an HTTPS remote URL"
            ),
        }),
    }
}

#[cfg(feature = "push")]
fn fetch_smart_http(request: &FetchRequest<'_>, url: &str) -> Result<FetchOutcome, GitError> {
    smart_http::fetch_smart_http(request, url)
}

#[cfg(not(feature = "push"))]
fn fetch_smart_http(_request: &FetchRequest<'_>, url: &str) -> Result<FetchOutcome, GitError> {
    Err(GitError::Protocol {
        message: format!("Smart HTTP fetch for `{url}` requires the `push` feature"),
    })
}

fn fetch_local_repo(
    src_path: &Path,
    dst_path: &Path,
    remote_name: &str,
) -> Result<FetchOutcome, GitError> {
    let src = open_repo(src_path)?;
    let dst = open_repo(dst_path)?;
    let snapshot = discover_local_refs(src_path)?;

    let mut tip_oids = BTreeSet::new();
    for hex in snapshot.branches.values().chain(snapshot.tags.values()) {
        tip_oids.insert(parse_oid(hex)?);
    }
    let objects_written = copy_missing_objects(&src, &dst, &tip_oids)?;
    apply_fetched_refs(&dst, remote_name, &snapshot)?;

    Ok(FetchOutcome {
        snapshot,
        objects_written,
    })
}

fn copy_missing_objects(
    src: &gix::Repository,
    dst: &gix::Repository,
    tips: &BTreeSet<ObjectId>,
) -> Result<usize, GitError> {
    let mut visited = BTreeSet::new();
    let mut cache = ClosureCache::new();
    let mut stack: Vec<ObjectId> = tips.iter().copied().collect();
    let mut pending_write: Vec<ObjectId> = Vec::new();

    while let Some(oid) = stack.pop() {
        if !visited.insert(oid) || is_object_closure_present(dst, oid, &mut cache) {
            continue;
        }
        let obj = src.find_object(oid).map_err(|err| GitError::Object {
            oid: oid.to_string(),
            reason: err.to_string(),
        })?;
        queue_object_children(src, oid, obj.kind, &mut stack)?;
        pending_write.push(oid);
    }

    // Write in reverse discovery order (blobs/trees/parents before tip commits)
    // so an interrupted transfer never leaves a reachable tip missing children.
    let mut written = 0_usize;
    for oid in pending_write.into_iter().rev() {
        if dst.objects.exists(&oid) {
            continue;
        }
        let obj = src.find_object(oid).map_err(|err| GitError::Object {
            oid: oid.to_string(),
            reason: err.to_string(),
        })?;
        let _ = dst
            .objects
            .write_buf(obj.kind, &obj.data)
            .map_err(|err| GitError::Object {
                oid: oid.to_string(),
                reason: format!("write fetched object: {err}"),
            })?;
        written += 1;
    }
    Ok(written)
}

pub(super) struct ClosureCache {
    verified: BTreeSet<ObjectId>,
    incomplete: BTreeSet<ObjectId>,
}

impl ClosureCache {
    pub(super) const fn new() -> Self {
        Self {
            verified: BTreeSet::new(),
            incomplete: BTreeSet::new(),
        }
    }
}

pub(super) fn is_object_closure_present(
    repo: &gix::Repository,
    root_oid: ObjectId,
    cache: &mut ClosureCache,
) -> bool {
    if cache.verified.contains(&root_oid) {
        return true;
    }
    if cache.incomplete.contains(&root_oid) {
        return false;
    }
    let mut visited = BTreeSet::new();
    let mut referrer = BTreeMap::new();
    let mut stack = vec![root_oid];
    while let Some(oid) = stack.pop() {
        if cache.verified.contains(&oid) || !visited.insert(oid) {
            continue;
        }
        let queued_from = stack.len();
        if cache.incomplete.contains(&oid) || !verify_object_and_queue(repo, oid, &mut stack) {
            mark_incomplete_chain(cache, &referrer, oid);
            return false;
        }
        record_referrers(
            stack.get(queued_from..).unwrap_or(&[]),
            oid,
            &visited,
            &mut referrer,
        );
    }
    cache.verified.append(&mut visited);
    true
}

fn mark_incomplete_chain(
    cache: &mut ClosureCache,
    referrer: &BTreeMap<ObjectId, ObjectId>,
    start: ObjectId,
) {
    let mut current = Some(start);
    while let Some(id) = current {
        cache.incomplete.insert(id);
        current = referrer.get(&id).copied();
    }
}

fn record_referrers(
    children: &[ObjectId],
    parent: ObjectId,
    visited: &BTreeSet<ObjectId>,
    referrer: &mut BTreeMap<ObjectId, ObjectId>,
) {
    for &child in children {
        if !visited.contains(&child) {
            referrer.entry(child).or_insert(parent);
        }
    }
}

fn verify_object_and_queue(
    repo: &gix::Repository,
    oid: ObjectId,
    stack: &mut Vec<ObjectId>,
) -> bool {
    let Ok(obj) = repo.find_object(oid) else {
        return false;
    };
    match obj.kind {
        ObjKind::Blob => true,
        ObjKind::Tag => queue_tag_target(repo, oid, stack).is_ok(),
        ObjKind::Commit => queue_commit_children(repo, oid, stack).is_ok(),
        ObjKind::Tree => verify_tree_and_queue_subtrees(repo, oid, stack),
    }
}

fn verify_tree_and_queue_subtrees(
    repo: &gix::Repository,
    oid: ObjectId,
    stack: &mut Vec<ObjectId>,
) -> bool {
    let Ok(tree) = repo.find_tree(oid) else {
        return false;
    };
    for entry_res in tree.iter() {
        let Ok(entry) = entry_res else {
            return false;
        };
        match entry.mode().kind() {
            EntryKind::Tree => stack.push(entry.oid().to_owned()),
            EntryKind::Commit => {}
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link => {
                if !repo.objects.exists(entry.oid()) {
                    return false;
                }
            }
        }
    }
    true
}

fn queue_object_children(
    src: &gix::Repository,
    oid: ObjectId,
    category: ObjKind,
    stack: &mut Vec<ObjectId>,
) -> Result<(), GitError> {
    match category {
        ObjKind::Blob => Ok(()),
        ObjKind::Tag => queue_tag_target(src, oid, stack),
        ObjKind::Commit => queue_commit_children(src, oid, stack),
        ObjKind::Tree => queue_tree_children(src, oid, stack),
    }
}

fn queue_tag_target(
    src: &gix::Repository,
    oid: ObjectId,
    stack: &mut Vec<ObjectId>,
) -> Result<(), GitError> {
    let tag = src.find_tag(oid).map_err(|err| GitError::Object {
        oid: oid.to_string(),
        reason: err.to_string(),
    })?;
    let target = tag
        .target_id()
        .map_err(|err| GitError::Object {
            oid: oid.to_string(),
            reason: err.to_string(),
        })?
        .detach();
    stack.push(target);
    Ok(())
}

fn queue_commit_children(
    src: &gix::Repository,
    oid: ObjectId,
    stack: &mut Vec<ObjectId>,
) -> Result<(), GitError> {
    let commit = src.find_commit(oid).map_err(|err| GitError::Object {
        oid: oid.to_string(),
        reason: err.to_string(),
    })?;
    let tree_oid = commit
        .tree_id()
        .map_err(|err| GitError::Object {
            oid: oid.to_string(),
            reason: err.to_string(),
        })?
        .detach();
    stack.push(tree_oid);
    for parent in commit.parent_ids() {
        stack.push(parent.detach());
    }
    Ok(())
}

fn queue_tree_children(
    src: &gix::Repository,
    oid: ObjectId,
    stack: &mut Vec<ObjectId>,
) -> Result<(), GitError> {
    let tree = src.find_tree(oid).map_err(|err| GitError::Object {
        oid: oid.to_string(),
        reason: err.to_string(),
    })?;
    for entry_res in tree.iter() {
        let entry = entry_res.map_err(|err| GitError::Object {
            oid: oid.to_string(),
            reason: err.to_string(),
        })?;
        if entry.mode().kind() != EntryKind::Commit {
            stack.push(entry.oid().to_owned());
        }
    }
    Ok(())
}

pub(super) fn apply_fetched_refs(
    dst: &gix::Repository,
    remote_name: &str,
    snapshot: &RemoteRefSnapshot,
) -> Result<(), GitError> {
    let prefix = format!("refs/remotes/{remote_name}/");
    let head_ref_name = format!("{prefix}HEAD");

    // Delete stale tracking refs first in their own transaction so replacing a
    // loose branch `foo` with `foo/bar` never hits a file/directory ref clash.
    let stale = collect_stale_remote_branches(dst, &prefix, &head_ref_name, &snapshot.branches)?;
    if !stale.is_empty() {
        let delete_edits: Vec<RefEdit> = stale
            .into_iter()
            .map(|stale_ref| {
                Ok(RefEdit {
                    change: Change::Delete {
                        expected: PreviousValue::Any,
                        log: RefLog::AndReference,
                    },
                    name: parse_full_name(&stale_ref)?,
                    deref: false,
                })
            })
            .collect::<Result<_, GitError>>()?;
        let _ = dst
            .edit_references(delete_edits)
            .map_err(|err| GitError::Object {
                oid: prefix.clone(),
                reason: format!("prune stale refs: {err}"),
            })?;
    }

    let mut edits = Vec::new();
    for (branch, hex) in &snapshot.branches {
        let oid = parse_oid(hex)?;
        let full = parse_full_name(&format!("{prefix}{branch}"))?;
        edits.push(update_oid_edit(full, oid));
    }
    for (tag, hex) in &snapshot.tags {
        let name = format!("refs/tags/{tag}");
        let existing = dst
            .try_find_reference(&name)
            .map_err(|err| GitError::Object {
                oid: name.clone(),
                reason: err.to_string(),
            })?;
        if existing.is_none() {
            let oid = parse_oid(hex)?;
            edits.push(update_oid_edit(parse_full_name(&name)?, oid));
        }
    }
    if let Some(default_branch) = snapshot.default_branch.as_deref()
        && snapshot.branches.contains_key(default_branch)
    {
        let head_name = parse_full_name(&head_ref_name)?;
        let target_name = parse_full_name(&format!("{prefix}{default_branch}"))?;
        edits.push(RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: "soro fetch".into(),
                },
                expected: PreviousValue::Any,
                new: Target::Symbolic(target_name),
            },
            name: head_name,
            deref: false,
        });
    }

    if !edits.is_empty() {
        let _ = dst.edit_references(edits).map_err(|err| GitError::Object {
            oid: prefix,
            reason: format!("update fetched refs: {err}"),
        })?;
    }
    Ok(())
}

fn collect_stale_remote_branches(
    dst: &gix::Repository,
    prefix: &str,
    head_ref_name: &str,
    live_branches: &BTreeMap<String, String>,
) -> Result<Vec<String>, GitError> {
    let platform = dst.references().map_err(|err| GitError::Object {
        oid: prefix.to_owned(),
        reason: err.to_string(),
    })?;
    let iter = platform.prefixed(prefix).map_err(|err| GitError::Object {
        oid: prefix.to_owned(),
        reason: err.to_string(),
    })?;
    let mut stale = Vec::new();
    for reference in iter.flatten() {
        let full = reference.name().as_bstr().to_string();
        if full == head_ref_name {
            continue;
        }
        if let Some(short) = full.strip_prefix(prefix)
            && !live_branches.contains_key(short)
        {
            stale.push(full);
        }
    }
    Ok(stale)
}

fn update_oid_edit(name: FullName, oid: ObjectId) -> RefEdit {
    RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: "soro fetch".into(),
            },
            expected: PreviousValue::Any,
            new: Target::Object(oid),
        },
        name,
        deref: false,
    }
}
