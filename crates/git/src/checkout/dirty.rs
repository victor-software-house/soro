//! Worktree, index, symlink, submodule, and ignore checks.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use ctl_git::gix::{
    self, ObjectId,
    index::entry::{Mode as IndexMode, Stage},
    objs::{self, Kind as ObjKind, tree::EntryKind},
};
use soro_core::GlobMatcher;

use crate::error::GitError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskEntry {
    File,
    Executable,
    Symlink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexSlot {
    File,
    Executable,
    Symlink,
    Commit,
}

/// Checks if `repo` has staged, edited, missing, or untracked files.
///
/// Honors `core.excludesFile`, `info/exclude`, nested `.gitignore` files,
/// `core.fileMode`, and `core.autocrlf`, while skipping submodule folders.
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
        if entry.stage() != Stage::Unconflicted {
            return Ok(true);
        }
        let rel = PathBuf::from(entry.path(&index).to_string());
        let slot = index_mode_to_slot(entry.mode);
        all_index.insert(rel.clone(), (slot, entry.id));
        if slot == IndexSlot::Commit {
            gitlinks.insert(rel);
        } else {
            tracked_files.insert(rel, (slot, entry.id));
        }
    }

    if has_staged_changes(repo, &all_index)? {
        Ok(true)
    } else {
        let check_file_mode = repo
            .config_snapshot()
            .boolean("core.fileMode")
            .unwrap_or(cfg!(unix));
        let normalize_crlf = autocrlf_enabled(repo);
        let mut ignore_rules = load_base_ignore_rules(repo)?;
        let mut seen_tracked = 0_usize;

        let dirty_walk = walk_worktree(
            &WalkContext {
                repo,
                work_dir,
                tracked_files: &tracked_files,
                gitlinks: &gitlinks,
                check_file_mode,
                normalize_crlf,
            },
            work_dir,
            &mut ignore_rules,
            &mut seen_tracked,
        )?;

        Ok(dirty_walk || seen_tracked != tracked_files.len())
    }
}

struct WalkContext<'a> {
    repo: &'a gix::Repository,
    work_dir: &'a Path,
    tracked_files: &'a BTreeMap<PathBuf, (IndexSlot, ObjectId)>,
    gitlinks: &'a BTreeSet<PathBuf>,
    check_file_mode: bool,
    normalize_crlf: bool,
}

fn walk_worktree(
    ctx: &WalkContext<'_>,
    dir: &Path,
    rules: &mut Vec<IgnoreRule>,
    seen_tracked: &mut usize,
) -> Result<bool, GitError> {
    let saved_len = rules.len();
    let rel_dir = dir
        .strip_prefix(ctx.work_dir)
        .map_or_else(|_| PathBuf::new(), Path::to_path_buf);
    if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
        append_ignore_rules(&text, &rel_dir, rules)?;
    }

    let result = walk_dir_entries(ctx, dir, rules, seen_tracked);
    rules.truncate(saved_len);
    result
}

fn walk_dir_entries(
    ctx: &WalkContext<'_>,
    dir: &Path,
    rules: &mut Vec<IgnoreRule>,
    seen_tracked: &mut usize,
) -> Result<bool, GitError> {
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
            .strip_prefix(ctx.work_dir)
            .map_or_else(|_| path.clone(), Path::to_path_buf);
        if ctx.gitlinks.contains(&rel) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(|source| GitError::Io {
            path: path.clone(),
            source,
        })?;
        let file_type = meta.file_type();
        if file_type.is_dir() {
            let has_tracked = ctx.tracked_files.keys().any(|key| key.starts_with(&rel));
            if !has_tracked && is_path_ignored(rules, &rel, EntryTarget::Dir) {
                continue;
            }
            if walk_worktree(ctx, &path, rules, seen_tracked)? {
                return Ok(true);
            }
            continue;
        }
        let disk_kind = classify_disk_entry(&meta);
        if let Some(&(expected_slot, expected_oid)) = ctx.tracked_files.get(&rel) {
            *seen_tracked += 1;
            if entry_differs(ctx, &rel, disk_kind, expected_slot, expected_oid)? {
                return Ok(true);
            }
        } else if !is_path_ignored(rules, &rel, EntryTarget::File) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn entry_differs(
    ctx: &WalkContext<'_>,
    rel: &Path,
    disk_kind: DiskEntry,
    expected_slot: IndexSlot,
    expected_oid: ObjectId,
) -> Result<bool, GitError> {
    if !mode_matches(disk_kind, expected_slot, ctx.check_file_mode) {
        return Ok(true);
    }
    let abs = ctx.work_dir.join(rel);
    let raw_bytes = match disk_kind {
        DiskEntry::Symlink => {
            let target =
                fs::read_link(&abs).map_err(|source| GitError::Io { path: abs, source })?;
            target.as_os_str().as_encoded_bytes().to_vec()
        }
        DiskEntry::File | DiskEntry::Executable => {
            let data = fs::read(&abs).map_err(|source| GitError::Io { path: abs, source })?;
            if ctx.normalize_crlf && !data.contains(&0) {
                normalize_crlf_bytes(&data)
            } else {
                data
            }
        }
    };
    let actual_oid = objs::compute_hash(ctx.repo.object_hash(), ObjKind::Blob, &raw_bytes)
        .map_err(|err| GitError::Object {
            oid: expected_oid.to_string(),
            reason: err.to_string(),
        })?;
    Ok(actual_oid != expected_oid)
}

fn mode_matches(disk: DiskEntry, slot: IndexSlot, check_file_mode: bool) -> bool {
    match (disk, slot) {
        (DiskEntry::Symlink, IndexSlot::Symlink)
        | (DiskEntry::File, IndexSlot::File)
        | (DiskEntry::Executable, IndexSlot::Executable) => true,
        (DiskEntry::File, IndexSlot::Executable) | (DiskEntry::Executable, IndexSlot::File) => {
            !check_file_mode
        }
        _ => false,
    }
}

fn classify_disk_entry(meta: &fs::Metadata) -> DiskEntry {
    if meta.file_type().is_symlink() {
        return DiskEntry::Symlink;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o111 != 0 {
            return DiskEntry::Executable;
        }
    }
    DiskEntry::File
}

fn normalize_crlf_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut idx = 0_usize;
    while let Some(&byte) = input.get(idx) {
        if byte == b'\r' && input.get(idx + 1) == Some(&b'\n') {
            out.push(b'\n');
            idx += 2;
        } else {
            out.push(byte);
            idx += 1;
        }
    }
    out
}

fn autocrlf_enabled(repo: &gix::Repository) -> bool {
    let snap = repo.config_snapshot();
    if snap.boolean("core.autocrlf") == Some(true) {
        return true;
    }
    snap.string("core.autocrlf").is_some_and(|val| {
        let bytes: &[u8] = val.as_ref();
        bytes.eq_ignore_ascii_case(b"input")
    })
}

fn has_staged_changes(
    repo: &gix::Repository,
    all_index: &BTreeMap<PathBuf, (IndexSlot, ObjectId)>,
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
    out: &mut BTreeMap<PathBuf, (IndexSlot, ObjectId)>,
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
        match entry.mode().kind() {
            EntryKind::Tree => {
                collect_tree_entries(repo, entry.oid().to_owned(), &rel, out)?;
            }
            EntryKind::Blob => {
                out.insert(rel, (IndexSlot::File, entry.oid().to_owned()));
            }
            EntryKind::BlobExecutable => {
                out.insert(rel, (IndexSlot::Executable, entry.oid().to_owned()));
            }
            EntryKind::Link => {
                out.insert(rel, (IndexSlot::Symlink, entry.oid().to_owned()));
            }
            EntryKind::Commit => {
                out.insert(rel, (IndexSlot::Commit, entry.oid().to_owned()));
            }
        }
    }
    Ok(())
}

fn index_mode_to_slot(mode: IndexMode) -> IndexSlot {
    [
        (IndexMode::COMMIT, IndexSlot::Commit),
        (IndexMode::SYMLINK, IndexSlot::Symlink),
        (IndexMode::FILE_EXECUTABLE, IndexSlot::Executable),
    ]
    .into_iter()
    .find_map(|(known, slot)| (mode == known).then_some(slot))
    .unwrap_or(IndexSlot::File)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryTarget {
    File,
    Dir,
}

struct IgnoreRule {
    matcher: GlobMatcher,
    negated: bool,
    dir_only: bool,
}

fn load_base_ignore_rules(repo: &gix::Repository) -> Result<Vec<IgnoreRule>, GitError> {
    let mut rules = Vec::new();
    if let Some(raw_global) = repo.config_snapshot().string("core.excludesFile") {
        let path = PathBuf::from(String::from_utf8_lossy(raw_global.as_ref()).as_ref());
        if let Ok(text) = fs::read_to_string(&path) {
            append_ignore_rules(&text, Path::new(""), &mut rules)?;
        }
    }
    let info_exclude = repo.git_dir().join("info/exclude");
    if let Ok(text) = fs::read_to_string(&info_exclude) {
        append_ignore_rules(&text, Path::new(""), &mut rules)?;
    }
    Ok(rules)
}

fn append_ignore_rules(
    text: &str,
    base_dir: &Path,
    out: &mut Vec<IgnoreRule>,
) -> Result<(), GitError> {
    let base_prefix = if base_dir.as_os_str().is_empty() {
        String::new()
    } else {
        format!("{}/", base_dir.to_string_lossy().replace('\\', "/"))
    };
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, after_bang) = trimmed
            .strip_prefix('!')
            .map_or((false, trimmed), |rest| (true, rest));
        let dir_only = after_bang.ends_with('/');
        let cleaned = after_bang.trim_end_matches('/');
        if cleaned.is_empty() {
            continue;
        }
        let patterns = expand_ignore_patterns(&base_prefix, cleaned);
        let matcher =
            GlobMatcher::compile(patterns.iter().map(String::as_str), None).map_err(|err| {
                GitError::Protocol {
                    message: format!("compile gitignore pattern `{cleaned}`: {err}"),
                }
            })?;
        out.push(IgnoreRule {
            matcher,
            negated,
            dir_only,
        });
    }
    Ok(())
}

fn expand_ignore_patterns(base_prefix: &str, cleaned: &str) -> Vec<String> {
    if let Some(anchored) = cleaned.strip_prefix('/') {
        vec![format!("{base_prefix}{anchored}")]
    } else if cleaned.contains('/') {
        vec![format!("{base_prefix}{cleaned}")]
    } else {
        vec![
            format!("{base_prefix}{cleaned}"),
            format!("{base_prefix}**/{cleaned}"),
        ]
    }
}

fn is_path_ignored(rules: &[IgnoreRule], rel: &Path, target: EntryTarget) -> bool {
    let normalized = rel.to_string_lossy().replace('\\', "/");
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && target == EntryTarget::File {
            continue;
        }
        if rule.matcher.is_match(&normalized) {
            ignored = !rule.negated;
        }
    }
    ignored
}
