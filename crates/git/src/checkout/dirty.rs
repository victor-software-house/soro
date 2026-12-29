//! Worktree, index, symlink, submodule, ignore, and attribute checks.

#[cfg(not(unix))]
use std::time::UNIX_EPOCH;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

use ctl_git::gix::{
    self, ObjectId,
    index::entry::{Mode as IndexMode, Stage, Stat},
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileModeCheck {
    Enforce,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryTarget {
    File,
    Dir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextPolicy {
    Binary,
    AutoText,
    ForceText,
    Unspecified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrPolicy {
    Binary,
    AutoText,
    ForceText,
    ExternalFilter,
}

struct TrackedEntry {
    slot: IndexSlot,
    oid: ObjectId,
    stat: Stat,
}

struct IgnoreRule {
    matcher: GlobMatcher,
    negated: bool,
    dir_only: bool,
}

struct AttrRule {
    matcher: GlobMatcher,
    text: Option<TextPolicy>,
    eol: Option<bool>,
    filter: Option<bool>,
}

/// Checks if `repo` has staged, edited, missing, or untracked files.
///
/// Honors global ignores (`core.excludesFile` or `git/ignore`),
/// `info/exclude`, nested `.gitignore`, `.gitattributes` (`text`, `eol`,
/// `binary`, `filter=`), `core.fileMode`, and `core.autocrlf`, while skipping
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
        if entry.stage() != Stage::Unconflicted {
            return Ok(true);
        }
        let rel = PathBuf::from(entry.path(&index).to_string());
        let slot = index_mode_to_slot(entry.mode);
        all_index.insert(rel.clone(), (slot, entry.id));
        if slot == IndexSlot::Commit {
            gitlinks.insert(rel);
        } else {
            tracked_files.insert(
                rel,
                TrackedEntry {
                    slot,
                    oid: entry.id,
                    stat: entry.stat,
                },
            );
        }
    }

    if has_staged_changes(repo, &all_index)? {
        Ok(true)
    } else {
        let mode_check = if repo
            .config_snapshot()
            .boolean("core.fileMode")
            .unwrap_or(cfg!(unix))
        {
            FileModeCheck::Enforce
        } else {
            FileModeCheck::Ignore
        };
        let normalize_crlf = autocrlf_enabled(repo);
        let mut state = WalkState {
            ignore_rules: load_base_ignore_rules(repo),
            attr_rules: load_global_attr_rules(repo),
            info_attr_rules: load_info_attr_rules(repo),
            seen_tracked: 0,
        };

        let dirty_walk = walk_worktree(
            &WalkContext {
                repo,
                work_dir,
                tracked_files: &tracked_files,
                gitlinks: &gitlinks,
                mode_check,
                normalize_crlf,
            },
            work_dir,
            &mut state,
        )?;

        Ok(dirty_walk || state.seen_tracked != tracked_files.len())
    }
}

struct WalkContext<'a> {
    repo: &'a gix::Repository,
    work_dir: &'a Path,
    tracked_files: &'a BTreeMap<PathBuf, TrackedEntry>,
    gitlinks: &'a BTreeSet<PathBuf>,
    mode_check: FileModeCheck,
    normalize_crlf: bool,
}

struct WalkState {
    ignore_rules: Vec<IgnoreRule>,
    attr_rules: Vec<AttrRule>,
    info_attr_rules: Vec<AttrRule>,
    seen_tracked: usize,
}

fn walk_worktree(
    ctx: &WalkContext<'_>,
    dir: &Path,
    state: &mut WalkState,
) -> Result<bool, GitError> {
    let saved_ignores = state.ignore_rules.len();
    let saved_attrs = state.attr_rules.len();
    let rel_dir = dir
        .strip_prefix(ctx.work_dir)
        .map_or_else(|_| PathBuf::new(), Path::to_path_buf);
    if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
        append_ignore_rules(&text, &rel_dir, &mut state.ignore_rules);
    }
    if let Ok(text) = fs::read_to_string(dir.join(".gitattributes")) {
        append_attr_rules(&text, &rel_dir, &mut state.attr_rules);
    }

    let result = walk_dir_entries(ctx, dir, state);
    state.ignore_rules.truncate(saved_ignores);
    state.attr_rules.truncate(saved_attrs);
    result
}

fn walk_dir_entries(
    ctx: &WalkContext<'_>,
    dir: &Path,
    state: &mut WalkState,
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
        if meta.file_type().is_dir() {
            let has_tracked = ctx
                .tracked_files
                .range(rel.clone()..)
                .next()
                .is_some_and(|(key, _)| key.starts_with(&rel));
            if !has_tracked && is_path_ignored(&state.ignore_rules, &rel, EntryTarget::Dir) {
                continue;
            }
            if walk_worktree(ctx, &path, state)? {
                return Ok(true);
            }
            continue;
        }
        let disk_entry = classify_disk_entry(&meta);
        if let Some(tracked) = ctx.tracked_files.get(&rel) {
            state.seen_tracked += 1;
            if entry_differs(
                ctx,
                &state.attr_rules,
                &state.info_attr_rules,
                &rel,
                &meta,
                disk_entry,
                tracked,
            )? {
                return Ok(true);
            }
        } else if !is_path_ignored(&state.ignore_rules, &rel, EntryTarget::File) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn entry_differs(
    ctx: &WalkContext<'_>,
    attr_rules: &[AttrRule],
    info_attr_rules: &[AttrRule],
    rel: &Path,
    meta: &fs::Metadata,
    disk_entry: DiskEntry,
    tracked: &TrackedEntry,
) -> Result<bool, GitError> {
    if !mode_matches(disk_entry, tracked.slot, ctx.mode_check) {
        return Ok(true);
    }
    let abs = ctx.work_dir.join(rel);
    match disk_entry {
        DiskEntry::Symlink => {
            let target =
                fs::read_link(&abs).map_err(|source| GitError::Io { path: abs, source })?;
            let actual = hash_blob(ctx.repo, target.as_os_str().as_encoded_bytes(), tracked.oid)?;
            Ok(actual != tracked.oid)
        }
        DiskEntry::File | DiskEntry::Executable => {
            let policy = resolve_attr_policy(attr_rules, info_attr_rules, rel);
            file_blob_differs(ctx, policy, &abs, meta, tracked)
        }
    }
}

const BINARY_SNIFF_LIMIT: usize = 8000;

/// Checks if the first 8000 bytes look binary, matching Git.
fn looks_binary(data: &[u8]) -> bool {
    let limit = data.len().min(BINARY_SNIFF_LIMIT);
    let sample = data.get(..limit).unwrap_or(data);
    let mut printable = 0_usize;
    let mut nonprintable = 0_usize;
    let mut idx = 0_usize;
    while let Some(&byte) = sample.get(idx) {
        match byte {
            0 => return true,
            b'\r' => {
                if data.get(idx + 1) == Some(&b'\n') {
                    printable += 1;
                    idx += 2;
                    continue;
                }
                return true;
            }
            b'\n' | b'\t' | 0x08 | 0x0c | 0x1b => {
                printable += 1;
            }
            0x1a if idx + 1 == data.len() => {}
            0x01..=0x1f | 0x7f => {
                nonprintable += 1;
            }
            _ => {
                printable += 1;
            }
        }
        idx += 1;
    }
    (printable >> 7) < nonprintable
}

fn file_blob_differs(
    ctx: &WalkContext<'_>,
    policy: Option<AttrPolicy>,
    abs: &Path,
    meta: &fs::Metadata,
    tracked: &TrackedEntry,
) -> Result<bool, GitError> {
    if policy == Some(AttrPolicy::ExternalFilter) && stat_cache_matches(meta, &tracked.stat) {
        return Ok(false);
    }
    let data = fs::read(abs).map_err(|source| GitError::Io {
        path: abs.to_path_buf(),
        source,
    })?;
    if hash_blob(ctx.repo, &data, tracked.oid)? == tracked.oid {
        return Ok(false);
    }
    match policy {
        Some(AttrPolicy::Binary | AttrPolicy::ExternalFilter) => Ok(true),
        Some(AttrPolicy::ForceText) => {
            let normalized = normalize_crlf_bytes(&data);
            Ok(hash_blob(ctx.repo, &normalized, tracked.oid)? != tracked.oid)
        }
        Some(AttrPolicy::AutoText) => {
            if looks_binary(&data) {
                Ok(true)
            } else {
                let normalized = normalize_crlf_bytes(&data);
                Ok(hash_blob(ctx.repo, &normalized, tracked.oid)? != tracked.oid)
            }
        }
        None => {
            if ctx.normalize_crlf && !looks_binary(&data) {
                let normalized = normalize_crlf_bytes(&data);
                Ok(hash_blob(ctx.repo, &normalized, tracked.oid)? != tracked.oid)
            } else {
                Ok(true)
            }
        }
    }
}

fn hash_blob(
    repo: &gix::Repository,
    bytes: &[u8],
    expected_oid: ObjectId,
) -> Result<ObjectId, GitError> {
    objs::compute_hash(repo.object_hash(), ObjKind::Blob, bytes).map_err(|err| GitError::Object {
        oid: expected_oid.to_string(),
        reason: err.to_string(),
    })
}

fn stat_cache_matches(meta: &fs::Metadata, stat: &Stat) -> bool {
    let low_size = meta.len() & u64::from(u32::MAX);
    let size_matches = stat.size > 0 && low_size == u64::from(stat.size);
    #[cfg(unix)]
    let unix_matches = {
        use std::os::unix::fs::MetadataExt as _;
        let secs_ok =
            stat.mtime.secs > 0 && u32::try_from(meta.mtime()).ok() == Some(stat.mtime.secs);
        let nsecs_ok = stat.mtime.nsecs == 0
            || u32::try_from(meta.mtime_nsec()).ok() == Some(stat.mtime.nsecs);
        let ino_ok = stat.ino == 0 || (meta.ino() & u64::from(u32::MAX)) == u64::from(stat.ino);
        secs_ok && nsecs_ok && ino_ok
    };
    #[cfg(not(unix))]
    let unix_matches = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .is_some_and(|mtime| {
            stat.mtime.secs > 0
                && (mtime.as_secs() & u64::from(u32::MAX)) == u64::from(stat.mtime.secs)
                && (stat.mtime.nsecs == 0 || mtime.subsec_nanos() == stat.mtime.nsecs)
        });
    size_matches && unix_matches
}

fn mode_matches(disk: DiskEntry, slot: IndexSlot, mode_check: FileModeCheck) -> bool {
    match (disk, slot) {
        (DiskEntry::Symlink, IndexSlot::Symlink)
        | (DiskEntry::File, IndexSlot::File)
        | (DiskEntry::Executable, IndexSlot::Executable) => true,
        (DiskEntry::File, IndexSlot::Executable) | (DiskEntry::Executable, IndexSlot::File) => {
            mode_check == FileModeCheck::Ignore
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

fn load_base_ignore_rules(repo: &gix::Repository) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    if let Some(global_path) = resolve_global_excludes_path(repo)
        && let Ok(text) = fs::read_to_string(&global_path)
    {
        append_ignore_rules(&text, Path::new(""), &mut rules);
    }
    let info_exclude = repo.git_dir().join("info/exclude");
    if let Ok(text) = fs::read_to_string(&info_exclude) {
        append_ignore_rules(&text, Path::new(""), &mut rules);
    }
    rules
}

fn resolve_global_excludes_path(repo: &gix::Repository) -> Option<PathBuf> {
    if let Some(raw_global) = repo.config_snapshot().string("core.excludesFile") {
        let raw = String::from_utf8_lossy(raw_global.as_ref()).into_owned();
        if raw.is_empty() {
            return None;
        }
        return Some(expand_home_tilde(&raw));
    }
    env::var_os("XDG_CONFIG_HOME")
        .filter(|val| !val.is_empty())
        .map(|xdg| PathBuf::from(xdg).join("git/ignore"))
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/git/ignore")))
}

fn expand_home_tilde(raw: &str) -> PathBuf {
    match (raw.strip_prefix("~/"), env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(raw),
    }
}

fn load_global_attr_rules(repo: &gix::Repository) -> Vec<AttrRule> {
    let mut rules = Vec::new();
    if let Some(global_path) = resolve_global_attributes_path(repo)
        && let Ok(text) = fs::read_to_string(&global_path)
    {
        append_attr_rules(&text, Path::new(""), &mut rules);
    }
    rules
}

fn load_info_attr_rules(repo: &gix::Repository) -> Vec<AttrRule> {
    let mut rules = Vec::new();
    let info_attrs = repo.git_dir().join("info/attributes");
    if let Ok(text) = fs::read_to_string(&info_attrs) {
        append_attr_rules(&text, Path::new(""), &mut rules);
    }
    rules
}

fn resolve_global_attributes_path(repo: &gix::Repository) -> Option<PathBuf> {
    if let Some(raw_global) = repo.config_snapshot().string("core.attributesFile") {
        let raw = String::from_utf8_lossy(raw_global.as_ref()).into_owned();
        if raw.is_empty() {
            return None;
        }
        return Some(expand_home_tilde(&raw));
    }
    env::var_os("XDG_CONFIG_HOME")
        .filter(|val| !val.is_empty())
        .map(|xdg| PathBuf::from(xdg).join("git/attributes"))
        .or_else(|| {
            env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/git/attributes"))
        })
}

fn escape_glob_prefix(base_dir: &Path) -> String {
    if base_dir.as_os_str().is_empty() {
        return String::new();
    }
    let mut escaped = String::new();
    for ch in base_dir.to_string_lossy().replace('\\', "/").chars() {
        if ch == '!' {
            escaped.push_str("{!}");
        } else if matches!(ch, '*' | '?' | '[' | ']' | '{' | '}') {
            escaped.push('[');
            escaped.push(ch);
            escaped.push(']');
        } else {
            escaped.push(ch);
        }
    }
    format!("{escaped}/")
}

fn append_ignore_rules(text: &str, base_dir: &Path, out: &mut Vec<IgnoreRule>) {
    let base_prefix = escape_glob_prefix(base_dir);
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
        let Ok(matcher) = GlobMatcher::compile(patterns.iter().map(String::as_str), None) else {
            continue;
        };
        out.push(IgnoreRule {
            matcher,
            negated,
            dir_only,
        });
    }
}

fn append_attr_rules(text: &str, base_dir: &Path, out: &mut Vec<AttrRule>) {
    let base_prefix = escape_glob_prefix(base_dir);
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(pattern) = parts.next() else {
            continue;
        };
        let Some((text, eol, filter)) = parse_attr_updates(parts) else {
            continue;
        };
        let patterns = expand_ignore_patterns(&base_prefix, pattern);
        let Ok(matcher) = GlobMatcher::compile(patterns.iter().map(String::as_str), None) else {
            continue;
        };
        out.push(AttrRule {
            matcher,
            text,
            eol,
            filter,
        });
    }
}

fn parse_attr_updates<'a>(
    tokens: impl Iterator<Item = &'a str>,
) -> Option<(Option<TextPolicy>, Option<bool>, Option<bool>)> {
    let mut text = None;
    let mut eol = None;
    let mut filter = None;
    for token in tokens {
        match token {
            "binary" | "-text" => text = Some(TextPolicy::Binary),
            "!text" => text = Some(TextPolicy::Unspecified),
            "text" => text = Some(TextPolicy::ForceText),
            "text=auto" => text = Some(TextPolicy::AutoText),
            "eol=crlf" | "eol=lf" => eol = Some(true),
            "-eol" | "!eol" => eol = Some(false),
            "-filter" | "!filter" => filter = Some(false),
            other if other.starts_with("filter=") && other.len() > "filter=".len() => {
                filter = Some(true);
            }
            _ => {}
        }
    }
    (text.is_some() || eol.is_some() || filter.is_some()).then_some((text, eol, filter))
}

fn resolve_attr_policy(
    rules: &[AttrRule],
    info_rules: &[AttrRule],
    rel: &Path,
) -> Option<AttrPolicy> {
    let normalized = rel.to_string_lossy().replace('\\', "/");
    let mut text = TextPolicy::Unspecified;
    let mut eol = false;
    let mut filter = false;
    for rule in rules.iter().chain(info_rules.iter()) {
        if rule.matcher.is_match(&normalized) {
            if let Some(updated_text) = rule.text {
                text = updated_text;
            }
            if let Some(updated_eol) = rule.eol {
                eol = updated_eol;
            }
            if let Some(updated_filter) = rule.filter {
                filter = updated_filter;
            }
        }
    }
    if filter {
        Some(AttrPolicy::ExternalFilter)
    } else {
        match text {
            TextPolicy::Binary => Some(AttrPolicy::Binary),
            TextPolicy::AutoText => Some(AttrPolicy::AutoText),
            TextPolicy::ForceText => Some(AttrPolicy::ForceText),
            TextPolicy::Unspecified => eol.then_some(AttrPolicy::ForceText),
        }
    }
}

fn expand_ignore_patterns(base_prefix: &str, cleaned: &str) -> Vec<String> {
    cleaned.strip_prefix('/').map_or_else(
        || {
            if cleaned.contains('/') {
                vec![format!("{base_prefix}{cleaned}")]
            } else {
                vec![
                    format!("{base_prefix}{cleaned}"),
                    format!("{base_prefix}**/{cleaned}"),
                ]
            }
        },
        |anchored| vec![format!("{base_prefix}{anchored}")],
    )
}

fn is_path_ignored(rules: &[IgnoreRule], rel: &Path, target: EntryTarget) -> bool {
    if let Some(parent) = rel.parent().filter(|dir| !dir.as_os_str().is_empty())
        && is_path_ignored(rules, parent, EntryTarget::Dir)
    {
        return true;
    }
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
