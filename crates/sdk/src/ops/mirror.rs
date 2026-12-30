//! End-to-end mirror sync and live lockfile updates over `soro-core`,
//! `soro-git`, and `soro-forge`.

mod execute;
mod lock;
mod probe;
mod remote;

use bok::Builder;
use serde::Serialize;
use soro_core::{
    CatalogLock, LockRefsMode, MirrorProbe, ReconcileMode, RepoLockStatus, ResolvedCatalog,
    ResolvedRepo, SyncAction,
};
use soro_forge::GitHubClient;
use soro_git::{HttpAuth, head_commit_hex};

pub(crate) use self::remote::parse_github_slug;
use self::{
    execute::{MirrorExecContext, execute_repo_mirror_plan},
    lock::build_locked_from_probe,
    probe::{probe_all_mirrors, probe_all_upstreams},
    remote::{
        build_default_github_client, default_allowed_hosts, env_github_token,
        resolve_mirror_git_auth, utc_archive_stamp,
    },
};
use crate::{
    error::SdkError,
    findings::{canonical_upstream, resolve_mirror_slug},
    lock_io::{lockfile_path, read_lockfile, write_lockfile_atomic},
    ops::{LockSummary, LockWriteMode, SyncRequest, SyncSummary, lock_catalog, sync_catalog},
    tasks::{RepoFilter, select_repos},
};

/// Options for [`sync_mirrors`], [`sync_catalog_with_mirrors`], and
/// [`lock_catalog_live`].
#[derive(Debug, Clone, Default, Builder)]
#[bok(on(_, default))]
#[non_exhaustive]
pub struct MirrorSyncOptions<'a> {
    /// Optional repo selection filter.
    pub filter: RepoFilter<'a>,
    /// Whether to re-verify settings and rulesets on provisioned mirrors.
    pub reconcile: ReconcileMode,
    /// Preview planned operations without mutating mirrors or disk.
    pub dry_run: bool,
    /// Refuse to update `catalog.lock`; require it to already match.
    pub locked: bool,
    /// Run `post_clone` and `post_sync` hooks when syncing local checkouts.
    #[bok(default = true)]
    pub run_hooks: bool,
    /// Optional pre-configured GitHub API client (defaults to env token).
    pub github_client: Option<&'a GitHubClient>,
    /// Optional Smart HTTP credentials for mirror pushes and fetches.
    pub git_auth: Option<&'a HttpAuth>,
    /// Optional Git Smart HTTP base URL override (used for local test servers).
    pub git_base_url: Option<&'a str>,
    /// Optional release uploads host override (used for local test servers).
    pub uploads_base_url: Option<&'a str>,
    /// Optional host allowlist override (defaults to GitHub plus remote hosts).
    pub allowed_hosts: Option<&'a AllowedHosts>,
    /// Optional UTC archive stamp (`YYYYMMDD-HHMMSS`) for diverged refs.
    pub archive_stamp: Option<&'a str>,
}

/// Mirror sync outcome for one repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MirrorRepoOutcome {
    /// Catalog repository key.
    pub repo_key: String,
    /// Target mirror slug (`org/repo`).
    pub mirror_repo: String,
    /// Resulting lock status for this repo.
    pub status: RepoLockStatus,
    /// True when the mirror repo was created or updated on this run.
    pub provisioned: bool,
    /// Active ruleset names reported by ruleset audit.
    pub active_rulesets: Vec<String>,
    /// Number of refs created, fast-forwarded, or force-updated.
    pub refs_pushed: usize,
    /// Number of diverged refs archived under `diverged/`.
    pub refs_archived: usize,
    /// Number of mirror refs pruned.
    pub refs_pruned: usize,
    /// Number of releases created or updated.
    pub releases_synced: usize,
    /// Ordered actions planned for this repo.
    pub actions: Vec<SyncAction>,
}

/// Result of running [`sync_mirrors`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MirrorSyncReport {
    /// Per-repo mirror outcomes in key order.
    pub repos: Vec<MirrorRepoOutcome>,
    /// True when `catalog.lock` was written on disk.
    pub lock_updated: bool,
}

/// Combined result of syncing workspace checkouts and private mirrors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CatalogSyncSummary {
    /// Local checkout sync summary.
    #[serde(flatten)]
    pub checkout: SyncSummary,
    /// Per-repo mirror sync outcomes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<MirrorRepoOutcome>,
}

struct ResolvedMirrorEnv {
    owned_client: Option<GitHubClient>,
    owned_auth: Option<HttpAuth>,
    owned_hosts: Option<AllowedHosts>,
    stamp: String,
}

impl ResolvedMirrorEnv {
    fn resolve(
        catalog: &ResolvedCatalog,
        options: &MirrorSyncOptions<'_>,
        lock_path: &Path,
    ) -> Result<Self, SdkError> {
        let owned_client = match options.github_client {
            Some(_) => None,
            None => Some(build_default_github_client(catalog)?),
        };
        let host = options
            .github_client
            .or(owned_client.as_ref())
            .map_or("github.com", GitHubClient::host);
        let owned_auth = match options.git_auth {
            Some(_) => None,
            None => Some(resolve_mirror_git_auth(host).ok_or_else(|| SdkError::Io {
                path: lock_path.to_path_buf(),
                source: IoError::other(
                    "missing GitHub token for mirror push (set SORO_GITHUB_TOKEN, GITHUB_TOKEN, or GH_TOKEN)",
                ),
            })?),
        };
        let owned_hosts = options
            .allowed_hosts
            .is_none()
            .then(|| default_allowed_hosts(host, options.git_base_url));
        let stamp = options
            .archive_stamp
            .map_or_else(utc_archive_stamp, str::to_owned);
        Ok(Self {
            owned_client,
            owned_auth,
            owned_hosts,
            stamp,
        })
    }
}

/// Syncs configured private mirrors in `catalog` and updates `catalog.lock`.
///
/// # Errors
///
/// Returns [`SdkError`] on forge probe errors, mirror setup failures, push
/// lease conflicts, divergence failures, or lockfile I/O errors.
pub async fn sync_mirrors(
    catalog: &ResolvedCatalog,
    options: &MirrorSyncOptions<'_>,
) -> Result<MirrorSyncReport, SdkError> {
    let selected = select_repos(catalog, &options.filter)?;
    let mirrored: Vec<(&ResolvedRepo, String)> = selected
        .into_iter()
        .filter(|repo| repo.entry.sync)
        .filter_map(|repo| resolve_mirror_slug(catalog, repo).map(|slug| (repo, slug)))
        .collect();
    if mirrored.is_empty() {
        return Ok(MirrorSyncReport::default());
    }

    let lock_path = lockfile_path(&catalog.root_dir);
    let requirement = if options.locked {
        LockRequirement::Required
    } else {
        LockRequirement::Optional
    };
    let existing_lock = read_existing_lock(&lock_path, requirement)?;

    let env_state = ResolvedMirrorEnv::resolve(catalog, options, &lock_path)?;
    let client = options
        .github_client
        .or(env_state.owned_client.as_ref())
        .ok_or_else(|| SdkError::Io {
            path: lock_path.clone(),
            source: IoError::other("missing GitHub client for mirror sync"),
        })?;
    let git_auth = options
        .git_auth
        .or(env_state.owned_auth.as_ref())
        .ok_or_else(|| SdkError::Io {
            path: lock_path.clone(),
            source: IoError::other("missing Git auth for mirror sync"),
        })?;
    let allowed_hosts = options
        .allowed_hosts
        .or(env_state.owned_hosts.as_ref())
        .ok_or_else(|| SdkError::Io {
            path: lock_path.clone(),
            source: IoError::other("missing allowed hosts for mirror sync"),
        })?;

    let upstreams = probe_all_upstreams(catalog, client, &mirrored, existing_lock.as_ref()).await?;
    let mirrors =
        probe_all_mirrors(client, &mirrored, existing_lock.as_ref(), options.reconcile).await?;

    let exec_ctx = MirrorExecContext {
        catalog,
        options,
        client,
        git_auth,
        allowed_hosts,
        archive_stamp: &env_state.stamp,
    };

    let mut next_lock = existing_lock.clone().unwrap_or_default();
    let mut outcomes = Vec::with_capacity(mirrored.len());
    let mut failures = Vec::new();
    for (repo, mirror_slug) in &mirrored {
        let Some(upstream_probe) = upstreams.get(&repo.key) else {
            failures.push(format!("{}: missing upstream probe result", repo.key));
            continue;
        };
        let mirror_probe = mirrors.get(&repo.key).unwrap_or(&MirrorProbe::Missing);
        let prev_locked = existing_lock.as_ref().and_then(|l| l.repos.get(&repo.key));
        match execute_repo_mirror_plan(
            &exec_ctx,
            repo,
            mirror_slug,
            prev_locked,
            upstream_probe,
            mirror_probe,
        )
        .await
        {
            Ok((outcome, updated_locked, repo_failures)) => {
                if let Some(entry) = updated_locked {
                    next_lock.repos.insert(repo.key.clone(), entry);
                }
                outcomes.push(outcome);
                failures.extend(repo_failures);
            }
            Err(err) => failures.push(format!("{}: {err}", repo.key)),
        }
    }

    let lock_updated = if !options.dry_run && !options.locked {
        write_lockfile_atomic(&lock_path, &next_lock)?
    } else {
        false
    };

    if failures.is_empty() {
        Ok(MirrorSyncReport {
            repos: outcomes,
            lock_updated,
        })
    } else {
        Err(SdkError::SyncPartialFailure { failures })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockRequirement {
    Optional,
    Required,
}

fn read_existing_lock(
    lock_path: &Path,
    requirement: LockRequirement,
) -> Result<Option<CatalogLock>, SdkError> {
    let existing = read_lockfile(lock_path)?;
    if requirement == LockRequirement::Required && existing.is_none() {
        return Err(SdkError::Io {
            path: lock_path.to_path_buf(),
            source: IoError::other("catalog.lock is missing under --locked"),
        });
    }
    Ok(existing)
}

/// Syncs workspace checkouts and any configured private mirrors together.
///
/// # Errors
///
/// Returns [`SdkError`] if checkout sync, mirror sync, or lockfile writes fail.
pub async fn sync_catalog_with_mirrors(
    catalog: &ResolvedCatalog,
    options: &MirrorSyncOptions<'_>,
) -> Result<CatalogSyncSummary, SdkError> {
    let mut checkout_req = SyncRequest::builder()
        .filter(options.filter.clone())
        .build();
    checkout_req.dry_run = options.dry_run;
    checkout_req.locked = options.locked;
    checkout_req.run_hooks = options.run_hooks;
    let mut checkout = sync_catalog(catalog, &checkout_req).await?;
    let mirror_report = sync_mirrors(catalog, options).await?;
    checkout.lock_updated = checkout.lock_updated || mirror_report.lock_updated;
    Ok(CatalogSyncSummary {
        checkout,
        mirrors: mirror_report.repos,
    })
}

/// Computes `catalog.lock` with live GitHub GraphQL and Git ref discovery.
///
/// Falls back cleanly to [`lock_catalog`] when no mirrored or GitHub repos need
/// live forge probing.
///
/// # Errors
///
/// Returns [`SdkError`] on forge probe, Git inspection, or lockfile I/O errors.
pub async fn lock_catalog_live(
    catalog: &ResolvedCatalog,
    refs_mode: Option<LockRefsMode>,
    write_mode: LockWriteMode,
    options: &MirrorSyncOptions<'_>,
) -> Result<LockSummary, SdkError> {
    let repos: Vec<(&ResolvedRepo, String)> = catalog
        .repos
        .values()
        .map(|repo| {
            let slug = resolve_mirror_slug(catalog, repo).unwrap_or_default();
            (repo, slug)
        })
        .collect();
    let has_github = repos
        .iter()
        .any(|(repo, _)| parse_github_slug(&canonical_upstream(&repo.entry.upstream)).is_some());
    if !has_github && options.github_client.is_none() {
        return lock_catalog(catalog, refs_mode, write_mode);
    }

    let owned_client = match options.github_client {
        Some(_) => None,
        None => Some(build_default_github_client(catalog)?),
    };
    let client = options
        .github_client
        .or(owned_client.as_ref())
        .ok_or_else(|| SdkError::Io {
            path: lockfile_path(&catalog.root_dir),
            source: IoError::other("missing GitHub client for live lock"),
        })?;
    let path = lockfile_path(&catalog.root_dir);
    let existing = read_lockfile(&path)?;
    let upstreams = probe_all_upstreams(catalog, client, &repos, existing.as_ref()).await?;
    let mode = refs_mode.unwrap_or(catalog.manifest.catalog.lock_refs);
    let mut next_lock = CatalogLock::default();

    for (repo, _) in &repos {
        let prev = existing.as_ref().and_then(|l| l.repos.get(&repo.key));
        let abs = catalog.root_dir.join(&repo.rel_path);
        let local_head = if repo.checkout != CheckoutMode::Remote && abs.exists() {
            head_commit_hex(&abs)?
        } else {
            None
        };
        let entry = build_locked_from_probe(repo, prev, local_head, upstreams.get(&repo.key), mode);
        next_lock.repos.insert(repo.key.clone(), entry);
    }

    let rendered = next_lock.to_toml_string()?;
    let existing_raw = fs::read_to_string(&path).ok();
    let drifted = existing_raw.as_deref() != Some(rendered.as_str());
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

/// Returns true when a GitHub token is present in the process environment.
#[must_use]
pub fn has_github_token_env() -> bool {
    env_github_token().is_some()
}
