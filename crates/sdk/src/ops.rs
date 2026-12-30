//! High-level workspace operations (`init`, `status`, `lock`, `sync`, and
//! runtime helpers) shared by SDK consumers and the `soro` CLI.

#[cfg(all(feature = "git", feature = "forge", feature = "tasks"))]
mod mirror;
#[cfg(all(feature = "git", feature = "tasks"))]
mod sync;

#[cfg(feature = "tasks")]
use std::path::PathBuf;
use std::{
    collections::BTreeMap,
    fs,
    io::{Error as IoError, ErrorKind},
    path::Path,
};
#[cfg(all(feature = "git", feature = "tasks"))]
use std::{collections::BTreeSet, sync::Arc};

use bok::{Builder, EnumStr};
use serde::Serialize;
#[cfg(all(feature = "git", feature = "tasks"))]
use soro_core::ResolvedRepo;
use soro_core::{
    CatalogLock, CheckoutMode, LockRefsMode, LockedReleases, LockedRepo, LockedTags,
    RepoLockStatus, ResolvedCatalog,
};
#[cfg(all(feature = "daemon", feature = "tasks"))]
use soro_daemon::BoundDaemon;
#[cfg(all(feature = "git", feature = "tasks"))]
use soro_git::{parse_gitmodules, sync_gitmodules_file};
#[cfg(feature = "tasks")]
use tokio::runtime::Builder as RuntimeBuilder;
#[cfg(all(feature = "daemon", feature = "tasks"))]
use tokio::signal;
#[cfg(all(feature = "git", feature = "tasks"))]
use tokio::task::{Id as TaskId, JoinSet};

#[cfg(all(feature = "git", feature = "forge", feature = "tasks"))]
pub use self::mirror::{
    CatalogSyncSummary, MirrorRepoOutcome, MirrorSyncOptions, MirrorSyncReport,
    has_github_token_env, lock_catalog_live, sync_catalog_with_mirrors, sync_mirrors,
};
#[cfg(all(feature = "git", feature = "tasks"))]
use self::sync::sync_single_repo;
#[cfg(all(feature = "git", feature = "tasks"))]
pub use self::sync::{LiveBranchProbeReport, ProbeFailure, probe_live_branch_tips};
use crate::{
    error::SdkError,
    findings::canonical_upstream,
    lock_io::{lockfile_path, read_lockfile, write_lockfile_atomic},
};
#[cfg(all(feature = "git", feature = "tasks"))]
use crate::{findings::expected_submodule_entries, scheduler::WorkScheduler};
#[cfg(feature = "tasks")]
use crate::{
    findings::resolve_mirror_slug,
    tasks::{RepoFilter, select_repos},
};

/// Output format for `soro init`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum CatalogInitFormat {
    /// YAML catalog (`catalog.yaml`).
    #[default]
    Yaml,
    /// TOML catalog (`catalog.toml`).
    Toml,
    /// JSON catalog (`catalog.json`).
    Json,
}

impl CatalogInitFormat {
    /// Returns the default filename for this manifest format.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Yaml => "catalog.yaml",
            Self::Toml => "catalog.toml",
            Self::Json => "catalog.json",
        }
    }
}

/// Overwrite mode for [`init_catalog`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InitMode {
    /// Refuse to overwrite an existing catalog file.
    #[default]
    CreateOnly,
    /// Replace an existing catalog file.
    Overwrite,
}

/// Request options for [`init_catalog`].
#[derive(Debug, Clone, Builder)]
pub struct InitRequest<'a> {
    /// Target directory where the catalog file is written.
    pub dir: &'a Path,
    /// File format to emit.
    #[bok(default)]
    pub format: CatalogInitFormat,
    /// Default checkout directory recorded under `catalog.dir`.
    #[bok(default = "repos")]
    pub repo_dir: &'a str,
    /// Overwrite behavior when the target file already exists.
    #[bok(default)]
    pub mode: InitMode,
}

/// Result of initializing a starter catalog manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitSummary {
    /// Path of the written catalog file.
    pub manifest_path: String,
    /// Manifest format (`yaml`, `toml`, or `json`).
    pub format: CatalogInitFormat,
    /// True when the file was created or replaced.
    pub created: bool,
}

/// Status row for one catalog repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoStatusRow {
    /// Catalog repo key.
    pub repo_key: String,
    /// Relative checkout path.
    pub rel_path: String,
    /// Logical group name, if any.
    pub group: Option<String>,
    /// Checkout mode.
    pub checkout: CheckoutMode,
    /// Upstream URL.
    pub upstream: String,
    /// True when the checkout directory exists on disk.
    pub present: bool,
    /// True when the local worktree has uncommitted changes.
    pub dirty: bool,
    /// Current local `HEAD` commit hash, if available.
    pub head_rev: Option<String>,
    /// Commit hash recorded in `catalog.lock`, if any.
    pub locked_rev: Option<String>,
    /// Lock status (`active`, `upstream-deleted`, `diverged`, or `unlocked`).
    pub lock_status: String,
    /// Target mirror slug when mirror org is configured.
    pub mirror_repo: Option<String>,
}

/// Write mode for [`lock_catalog`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LockWriteMode {
    /// Write `catalog.lock` atomically when contents differ.
    #[default]
    Write,
    /// Compute lock state without writing, reporting whether disk drifted.
    CheckOnly,
}

/// Result of [`lock_catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LockSummary {
    /// Lockfile path.
    pub lock_path: String,
    /// Number of repos recorded in the lockfile.
    pub repo_count: usize,
    /// True when `catalog.lock` was written to disk.
    pub wrote: bool,
    /// True when disk differed from the computed lockfile.
    pub drifted: bool,
    /// Lockfile verbosity mode used.
    pub refs_mode: LockRefsMode,
}

/// One repo outcome produced by [`sync_catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoSyncRow {
    /// Catalog repo key.
    pub repo_key: String,
    /// Relative checkout path.
    pub rel_path: String,
    /// Checkout mode.
    pub checkout: CheckoutMode,
    /// Short action label (`initialized`, `updated`, `remote`, `skipped`,
    /// `would-sync`).
    pub action: String,
    /// Number of hook commands run for this repo.
    pub hooks_run: usize,
}

/// Result of [`sync_catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncSummary {
    /// Root catalog directory.
    pub root_dir: String,
    /// True when run in dry-run mode with zero mutations.
    pub dry_run: bool,
    /// True when `.gitmodules` was updated on disk.
    pub gitmodules_updated: bool,
    /// True when `catalog.lock` was updated on disk.
    pub lock_updated: bool,
    /// Per-repo sync outcomes in deterministic key order.
    pub repos: Vec<RepoSyncRow>,
}

/// Request options for [`sync_catalog`].
#[cfg(feature = "tasks")]
#[derive(Debug, Clone, Default, Builder)]
pub struct SyncRequest<'a> {
    /// Optional repo selection filter.
    #[bok(default)]
    pub filter: RepoFilter<'a>,
    /// Preview planned operations without mutating disk.
    #[bok(default)]
    pub dry_run: bool,
    /// Refuse to update `catalog.lock`; require it to already exist and match.
    #[bok(default)]
    pub locked: bool,
    /// Run `post_clone` and `post_sync` hooks when true.
    #[bok(default = true)]
    pub run_hooks: bool,
}

/// Runs an async future to completion on a dedicated Tokio runtime.
///
/// # Errors
///
/// Returns [`SdkError::Io`] if the Tokio runtime cannot be created.
#[cfg(feature = "tasks")]
pub fn block_on<F>(future: F) -> Result<F::Output, SdkError>
where
    F: Future,
{
    let runtime = RuntimeBuilder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|source| SdkError::Io {
            path: PathBuf::from("tokio-runtime"),
            source,
        })?;
    Ok(runtime.block_on(future))
}

/// Writes a starter `catalog.{yaml,toml,json}` manifest in `request.dir`.
///
/// # Errors
///
/// Returns [`SdkError::Io`] if the file already exists under
/// [`InitMode::CreateOnly`] or if creating/writing fails.
pub fn init_catalog(request: &InitRequest<'_>) -> Result<InitSummary, SdkError> {
    let target = request.dir.join(request.format.file_name());
    if target.exists() && request.mode == InitMode::CreateOnly {
        return Err(SdkError::Io {
            path: target,
            source: IoError::new(
                ErrorKind::AlreadyExists,
                "catalog file already exists (pass --force to overwrite)",
            ),
        });
    }
    fs::create_dir_all(request.dir).map_err(|source| SdkError::Io {
        path: request.dir.to_path_buf(),
        source,
    })?;
    let body = render_starter_catalog(request.format, request.repo_dir);
    fs::write(&target, body).map_err(|source| SdkError::Io {
        path: target.clone(),
        source,
    })?;
    Ok(InitSummary {
        manifest_path: target.display().to_string(),
        format: request.format,
        created: true,
    })
}

fn quote_double_quoted_scalar(raw: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render_starter_catalog(format: CatalogInitFormat, repo_dir: &str) -> String {
    let quoted = quote_double_quoted_scalar(repo_dir);
    match format {
        CatalogInitFormat::Yaml => [
            "schema: 1",
            "catalog:",
            &format!("  dir: {quoted}"),
            "  checkout: clone",
            "  lock_refs: summary",
            "repos: {}",
            "",
        ]
        .join("\n"),
        CatalogInitFormat::Toml => [
            "schema = 1",
            "",
            "[catalog]",
            &format!("dir = {quoted}"),
            r#"checkout = "clone""#,
            r#"lock_refs = "summary""#,
            "",
            "[repos]",
            "",
        ]
        .join("\n"),
        CatalogInitFormat::Json => [
            "{",
            r#"  "schema": 1,"#,
            r#"  "catalog": {"#,
            &format!(r#"    "dir": {quoted},"#),
            r#"    "checkout": "clone","#,
            r#"    "lock_refs": "summary""#,
            "  },",
            r#"  "repos": {}"#,
            "}",
            "",
        ]
        .join("\n"),
    }
}

/// Inspects checkout presence, dirty state, `HEAD` revision, and lock status
/// for matching repos in `catalog`.
///
/// # Errors
///
/// Returns [`SdkError`] if repo filter parsing or Git inspection fails.
#[cfg(feature = "tasks")]
pub fn inspect_status(
    catalog: &ResolvedCatalog,
    lock: Option<&CatalogLock>,
    filter: &RepoFilter<'_>,
) -> Result<Vec<RepoStatusRow>, SdkError> {
    let selected = select_repos(catalog, filter)?;
    let mut rows = Vec::with_capacity(selected.len());
    for repo in selected {
        let abs = catalog.root_dir.join(&repo.rel_path);
        let present = repo.checkout == CheckoutMode::Remote || abs.exists();
        let (dirty, head_rev) = inspect_git_checkout(repo.checkout, &abs)?;
        let locked = lock.and_then(|l| l.repos.get(&repo.key));
        let locked_rev = locked.and_then(|l| l.checkout_rev.clone());
        let lock_status = locked.map_or_else(
            || "unlocked".to_owned(),
            |entry| entry.status.as_str().to_owned(),
        );
        let mirror_repo = resolve_mirror_slug(catalog, repo);
        rows.push(RepoStatusRow {
            repo_key: repo.key.clone(),
            rel_path: repo.rel_path.display().to_string(),
            group: repo.entry.group.clone(),
            checkout: repo.checkout,
            upstream: repo.entry.upstream.clone(),
            present,
            dirty,
            head_rev,
            locked_rev,
            lock_status,
            mirror_repo,
        });
    }
    Ok(rows)
}

#[cfg(feature = "git")]
fn inspect_git_checkout(
    checkout: CheckoutMode,
    abs: &Path,
) -> Result<(bool, Option<String>), SdkError> {
    if checkout == CheckoutMode::Remote || !abs.exists() {
        return Ok((false, None));
    }
    let head_rev = soro_git::head_commit_hex(abs)?;
    let dirty = matches!(checkout, CheckoutMode::Clone | CheckoutMode::Submodule)
        && soro_git::is_worktree_dirty(abs)?;
    Ok((dirty, head_rev))
}

#[cfg(not(feature = "git"))]
fn inspect_git_checkout(
    _checkout: CheckoutMode,
    _abs: &Path,
) -> Result<(bool, Option<String>), SdkError> {
    Ok((false, None))
}

/// Computes `catalog.lock` from `catalog` and local checkouts, either writing
/// it atomically or checking for drift.
///
/// # Errors
///
/// Returns [`SdkError`] on lockfile read/write or Git inspection failures.
pub fn lock_catalog(
    catalog: &ResolvedCatalog,
    refs_mode: Option<LockRefsMode>,
    write_mode: LockWriteMode,
) -> Result<LockSummary, SdkError> {
    lock_catalog_with_skip(catalog, refs_mode, write_mode, &[])
}

fn lock_catalog_with_skip(
    catalog: &ResolvedCatalog,
    refs_mode: Option<LockRefsMode>,
    write_mode: LockWriteMode,
    skip_head_keys: &[&str],
) -> Result<LockSummary, SdkError> {
    let mode = refs_mode.unwrap_or(catalog.manifest.catalog.lock_refs);
    let path = lockfile_path(&catalog.root_dir);
    let existing = read_lockfile(&path)?;
    let mut next_lock = CatalogLock::default();

    for repo in catalog.repos.values() {
        if skip_head_keys.contains(&repo.key.as_str()) {
            if let Some(entry) = existing.as_ref().and_then(|lock| lock.repos.get(&repo.key)) {
                next_lock.repos.insert(repo.key.clone(), entry.clone());
            }
            continue;
        }
        let prev = existing
            .as_ref()
            .and_then(|lock| lock.repos.get(&repo.key))
            .filter(|entry| {
                canonical_upstream(&entry.upstream) == canonical_upstream(&repo.entry.upstream)
            });
        let abs = catalog.root_dir.join(&repo.rel_path);
        let (_, local_head) = inspect_git_checkout(repo.checkout, &abs)?;
        let checkout_rev = local_head.or_else(|| prev.and_then(|p| p.checkout_rev.clone()));
        let tags = match prev {
            None => default_locked_tags(mode),
            Some(entry) => coerce_locked_tags(&entry.tags, mode, &path)?,
        };
        let releases = match prev {
            None => default_locked_releases(mode),
            Some(entry) => coerce_locked_releases(&entry.releases, mode, &path)?,
        };
        next_lock.repos.insert(
            repo.key.clone(),
            LockedRepo {
                repo_id: prev.and_then(|p| p.repo_id),
                upstream: repo.entry.upstream.clone(),
                default_branch: prev.and_then(|p| p.default_branch.clone()),
                checkout_rev,
                branches: prev.map_or_else(BTreeMap::new, |p| p.branches.clone()),
                tags,
                releases,
                provisioned: prev.and_then(|p| p.provisioned.clone()),
                status: prev.map_or(RepoLockStatus::Active, |p| p.status),
            },
        );
    }

    let rendered_next = next_lock.to_toml_string()?;
    let existing_raw = fs::read_to_string(&path).ok();
    let drifted = existing_raw.as_deref() != Some(rendered_next.as_str());
    let wrote = match write_mode {
        LockWriteMode::CheckOnly => false,
        LockWriteMode::Write => write_lockfile_atomic(&path, &next_lock)?,
    };

    Ok(LockSummary {
        lock_path: path.display().to_string(),
        repo_count: next_lock.repos.len(),
        wrote,
        drifted,
        refs_mode: mode,
    })
}

fn default_locked_tags(mode: LockRefsMode) -> LockedTags {
    match mode {
        LockRefsMode::Summary => LockedTags::summary_from(&BTreeMap::new()),
        LockRefsMode::Full => LockedTags::full_from(BTreeMap::new()),
    }
}

fn coerce_locked_tags(
    existing: &LockedTags,
    mode: LockRefsMode,
    lock_path: &Path,
) -> Result<LockedTags, SdkError> {
    match (existing, mode) {
        (LockedTags::Summary(summary), LockRefsMode::Summary) => {
            Ok(LockedTags::Summary(summary.clone()))
        }
        (LockedTags::Full(map), LockRefsMode::Full) => Ok(LockedTags::Full(map.clone())),
        (LockedTags::Full(map), LockRefsMode::Summary) => Ok(LockedTags::summary_from(map)),
        (LockedTags::Summary(summary), LockRefsMode::Full) if summary.count == 0 => {
            Ok(LockedTags::full_from(BTreeMap::new()))
        }
        (LockedTags::Summary(summary), LockRefsMode::Full) => Err(SdkError::Io {
            path: lock_path.to_path_buf(),
            source: IoError::other(format!(
                "cannot expand summary tag lock ({} tags) to full without live ref discovery",
                summary.count
            )),
        }),
    }
}

fn default_locked_releases(mode: LockRefsMode) -> LockedReleases {
    match mode {
        LockRefsMode::Summary => LockedReleases::summary_from(&BTreeMap::new(), None),
        LockRefsMode::Full => LockedReleases::full_from(BTreeMap::new()),
    }
}

fn coerce_locked_releases(
    existing: &LockedReleases,
    mode: LockRefsMode,
    lock_path: &Path,
) -> Result<LockedReleases, SdkError> {
    match (existing, mode) {
        (LockedReleases::Summary(summary), LockRefsMode::Summary) => {
            Ok(LockedReleases::Summary(summary.clone()))
        }
        (LockedReleases::Full(map), LockRefsMode::Full) => Ok(LockedReleases::Full(map.clone())),
        (LockedReleases::Full(map), LockRefsMode::Summary) => {
            Ok(LockedReleases::summary_from(map, None))
        }
        (LockedReleases::Summary(summary), LockRefsMode::Full) if summary.count == 0 => {
            Ok(LockedReleases::full_from(BTreeMap::new()))
        }
        (LockedReleases::Summary(summary), LockRefsMode::Full) => Err(SdkError::Io {
            path: lock_path.to_path_buf(),
            source: IoError::other(format!(
                "cannot expand summary release lock ({} releases) to full without live discovery",
                summary.count
            )),
        }),
    }
}

#[cfg(all(feature = "git", feature = "tasks"))]
fn static_sync_row(repo: &ResolvedRepo, action: &str) -> RepoSyncRow {
    RepoSyncRow {
        repo_key: repo.key.clone(),
        rel_path: repo.rel_path.display().to_string(),
        checkout: repo.checkout,
        action: action.to_owned(),
        hooks_run: 0,
    }
}

/// Syncs workspace checkouts, `.gitmodules`, `catalog.lock`, and lifecycle
/// hooks for matching repos.
///
/// # Errors
///
/// Returns [`SdkError`] when filter resolution, checkout preparation,
/// `.gitmodules` sync, lockfile validation/write, or hooks fail.
#[cfg(all(feature = "git", feature = "tasks"))]
pub async fn sync_catalog(
    catalog: &ResolvedCatalog,
    request: &SyncRequest<'_>,
) -> Result<SyncSummary, SdkError> {
    let selected = select_repos(catalog, &request.filter)?;
    if request.locked {
        let check = lock_catalog(catalog, None, LockWriteMode::CheckOnly)?;
        if check.drifted {
            return Err(SdkError::Io {
                path: PathBuf::from(&check.lock_path),
                source: IoError::other("catalog.lock is out of date under --locked"),
            });
        }
    }

    let mut ordered_rows: BTreeMap<usize, RepoSyncRow> = BTreeMap::new();
    let scheduler = Arc::new(WorkScheduler::from_config(
        catalog.manifest.catalog.concurrency,
    ));
    let mut join_set = JoinSet::new();
    let mut task_meta: BTreeMap<TaskId, (usize, String)> = BTreeMap::new();

    for (idx, repo) in selected.iter().enumerate() {
        if !repo.entry.sync {
            ordered_rows.insert(idx, static_sync_row(repo, "skipped"));
            continue;
        }
        if request.dry_run {
            ordered_rows.insert(idx, static_sync_row(repo, "would-sync"));
            continue;
        }

        let catalog_owned = catalog.clone();
        let repo_owned = (*repo).clone();
        let repo_key = repo.key.clone();
        let sched = Arc::clone(&scheduler);
        let run_hooks_flag = request.run_hooks;
        let dry_run = request.dry_run;
        let locked = request.locked;
        let handle = join_set.spawn(async move {
            let single_req = SyncRequest {
                filter: RepoFilter::default(),
                dry_run,
                locked,
                run_hooks: run_hooks_flag,
            };
            let res = sync_single_repo(&catalog_owned, &repo_owned, &sched, &single_req).await;
            (idx, repo_key, res)
        });
        task_meta.insert(handle.id(), (idx, repo.key.clone()));
    }

    let mut failed_by_idx: BTreeMap<usize, (String, String)> = BTreeMap::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((idx, _key, Ok(row))) => {
                ordered_rows.insert(idx, row);
            }
            Ok((idx, key, Err(err))) => {
                failed_by_idx.insert(idx, (key, err.to_string()));
            }
            Err(join_err) => {
                let (idx, key) = task_meta
                    .get(&join_err.id())
                    .cloned()
                    .unwrap_or_else(|| (usize::MAX, "unknown".to_owned()));
                failed_by_idx.insert(idx, (key, format!("sync task join error: {join_err}")));
            }
        }
    }

    finalize_sync_state(catalog, request, ordered_rows, failed_by_idx)
}

#[cfg(all(feature = "git", feature = "tasks"))]
fn finalize_sync_state(
    catalog: &ResolvedCatalog,
    request: &SyncRequest<'_>,
    ordered_rows: BTreeMap<usize, RepoSyncRow>,
    failed_by_idx: BTreeMap<usize, (String, String)>,
) -> Result<SyncSummary, SdkError> {
    let has_selected_submodules = ordered_rows
        .values()
        .any(|row| row.checkout == CheckoutMode::Submodule && row.action != "skipped");
    let failed_keys: BTreeSet<String> = failed_by_idx.values().map(|(k, _)| k.clone()).collect();
    let skip_refs: Vec<&str> = failed_keys.iter().map(String::as_str).collect();
    let mut failures: Vec<String> = failed_by_idx
        .into_values()
        .map(|(key, msg)| format!("{key}: {msg}"))
        .collect();

    let gitmodules_res = if !request.dry_run && has_selected_submodules {
        persist_gitmodules_preserving_failed(catalog, &failed_keys)
    } else {
        Ok(false)
    };
    let lock_res = if !request.dry_run && !request.locked {
        lock_catalog_with_skip(catalog, None, LockWriteMode::Write, &skip_refs).map(|s| s.wrote)
    } else {
        Ok(false)
    };

    if failures.is_empty() {
        return Ok(SyncSummary {
            root_dir: catalog.root_dir.display().to_string(),
            dry_run: request.dry_run,
            gitmodules_updated: gitmodules_res?,
            lock_updated: lock_res?,
            repos: ordered_rows.into_values().collect(),
        });
    }
    if let Err(err) = gitmodules_res {
        failures.push(format!(".gitmodules: {err}"));
    }
    if let Err(err) = lock_res {
        failures.push(format!("catalog.lock: {err}"));
    }
    Err(SdkError::SyncPartialFailure { failures })
}

#[cfg(all(feature = "git", feature = "tasks"))]
fn persist_gitmodules_preserving_failed(
    catalog: &ResolvedCatalog,
    failed_keys: &BTreeSet<String>,
) -> Result<bool, SdkError> {
    let mut entries = expected_submodule_entries(catalog);
    let gm_path = catalog.root_dir.join(".gitmodules");
    if !failed_keys.is_empty() {
        let existing = match fs::read_to_string(&gm_path) {
            Ok(text) => parse_gitmodules(&gm_path, &text)?,
            Err(err) if err.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(source) => {
                return Err(SdkError::Io {
                    path: gm_path,
                    source,
                });
            }
        };
        for key in failed_keys {
            if let Some(repo) = catalog.repos.get(key) {
                entries.remove(&repo.rel_path.display().to_string());
            }
        }
        for key in failed_keys {
            let Some(repo) = catalog.repos.get(key) else {
                continue;
            };
            let path = repo.rel_path.display().to_string();
            let previous = existing
                .values()
                .find(|entry| entry.name == *key)
                .or_else(|| {
                    existing
                        .get(&path)
                        .filter(|entry| !catalog.repos.contains_key(&entry.name))
                });
            if let Some(prev_entry) = previous {
                if let Some(occupant) = entries.get(&prev_entry.path) {
                    return Err(SdkError::Io {
                        path: gm_path,
                        source: IoError::new(
                            ErrorKind::AlreadyExists,
                            format!(
                                "cannot preserve failed submodule `{key}` at `{}`: path is occupied by `{}`",
                                prev_entry.path, occupant.name
                            ),
                        ),
                    });
                }
                entries.insert(prev_entry.path.clone(), prev_entry.clone());
            }
        }
    }
    if entries.is_empty() {
        return Ok(false);
    }
    sync_gitmodules_file(&gm_path, &entries).map_err(SdkError::from)
}

/// Runs the `soro` Unix socket daemon until interrupted (`Ctrl+C`) or stopped
/// by an RPC `Stop` request.
///
/// # Errors
///
/// Returns [`SdkError::Daemon`] or [`SdkError::Io`] on bind or runtime errors.
#[cfg(all(feature = "daemon", feature = "tasks"))]
pub fn serve_daemon(config: soro_daemon::DaemonServerConfig) -> Result<(), SdkError> {
    block_on(async move {
        let bound = BoundDaemon::bind(config)?;
        let shutdown = bound.shutdown_handle();
        let ctrl_c = tokio::spawn(async move {
            if signal::ctrl_c().await.is_ok() {
                shutdown.request();
            }
        });
        let result = bound.serve().await;
        ctrl_c.abort();
        result?;
        Ok::<(), SdkError>(())
    })?
}
