//! Pure-Rust per-repo fetch, safe fast-forward checkout, live branch probing,
//! and retryable `post_clone` hook helpers for [`super::sync_catalog`].

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Error as IoError,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::Serialize;
use soro_core::{CatalogLock, CheckoutMode, RepoLockStatus, ResolvedCatalog, ResolvedRepo};
use soro_git::{
    AllowedHosts, CheckoutOutcome, CheckoutSpec, CheckoutTarget, FetchRequest, GitError,
    ProbeRequest, RemoteRefSnapshot, RemoteTransport, checkout_worktree_ref, classify_remote,
    discover_local_refs, discover_upload_refs, fetch_remote, gix, prepare_checkout, ref_exists,
    remote_host,
};
use tokio::task::{Id as TaskId, JoinSet, spawn_blocking};

use crate::{
    error::SdkError,
    findings::{FindingSeverity, canonical_upstream, pin_as_branch},
    ops::{RepoSyncRow, SyncRequest},
    scheduler::WorkScheduler,
    tasks::{HookPhase, run_hooks},
};

/// One live upstream branch probe failure or cached fallback notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProbeFailure {
    /// Repo key whose upstream probe failed.
    pub repo_key: String,
    /// Redacted failure summary.
    pub reason: String,
    /// True when local cached remote tips were used instead.
    pub used_cached_tips: bool,
}

impl ProbeFailure {
    /// Returns warning severity when cached tips exist, error otherwise.
    #[must_use]
    pub const fn severity(&self) -> FindingSeverity {
        if self.used_cached_tips {
            FindingSeverity::Warning
        } else {
            FindingSeverity::Error
        }
    }
}

/// Result of probing live upstream branch tips for a catalog check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveBranchProbeReport {
    /// Live or cached branch tips keyed by repo key then branch name.
    pub live_branches: BTreeMap<String, BTreeMap<String, String>>,
    /// Repo keys whose tips came from local cached `refs/remotes/origin/*`.
    pub cached_keys: BTreeSet<String>,
    /// Probe failures or cached fallback notices in deterministic key order.
    pub failures: Vec<ProbeFailure>,
}

pub(super) async fn sync_single_repo(
    catalog: &ResolvedCatalog,
    repo: &ResolvedRepo,
    scheduler: &WorkScheduler,
    request: &SyncRequest<'_>,
) -> Result<RepoSyncRow, SdkError> {
    let target_dir = catalog.root_dir.join(&repo.rel_path);
    let remote_url = canonical_upstream(&repo.entry.upstream);
    let branch = pin_as_branch(&repo.entry.pin);
    let outcome = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&target_dir)
            .remote_url(&remote_url)
            .mode(repo.checkout)
            .maybe_branch(branch)
            .build(),
    )?;
    let marker = post_clone_marker_path(&target_dir, repo.checkout);
    let (action, phase) = match outcome {
        CheckoutOutcome::Initialized { path: _, mode: _ } => {
            write_post_clone_marker(&marker)?;
            fetch_and_checkout_repo(catalog, repo, &remote_url, &target_dir, scheduler).await?;
            ("initialized", Some(HookPhase::PostClone))
        }
        CheckoutOutcome::Ready { path: _, mode: _ } => {
            fetch_and_checkout_repo(catalog, repo, &remote_url, &target_dir, scheduler).await?;
            let hook_phase =
                if marker.exists() { HookPhase::PostClone } else { HookPhase::PostSync };
            ("updated", Some(hook_phase))
        }
        CheckoutOutcome::RemoteOnly => ("remote", None),
    };
    let hooks_run = if let (true, Some(hook_phase)) = (request.run_hooks, phase) {
        let count = scheduler
            .run_local(run_hooks(catalog, hook_phase, repo))
            .await?
            .len();
        if hook_phase == HookPhase::PostClone {
            let _ = fs::remove_file(&marker);
        }
        count
    } else {
        0
    };
    Ok(RepoSyncRow {
        repo_key: repo.key.clone(),
        rel_path: repo.rel_path.display().to_string(),
        checkout: repo.checkout,
        action: action.to_owned(),
        hooks_run,
    })
}

fn post_clone_marker_path(target_dir: &Path, mode: CheckoutMode) -> PathBuf {
    match mode {
        CheckoutMode::Bare => target_dir.join(".soro-post-clone-pending"),
        CheckoutMode::Clone | CheckoutMode::Submodule | CheckoutMode::Remote => {
            target_dir.join(".git/soro-post-clone-pending")
        }
    }
}

fn write_post_clone_marker(marker: &Path) -> Result<(), SdkError> {
    if let Some(parent) = marker.parent()
        && parent.is_dir()
    {
        fs::write(marker, b"pending\n").map_err(|source| SdkError::Io {
            path: marker.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

async fn fetch_and_checkout_repo(
    catalog: &ResolvedCatalog,
    repo: &ResolvedRepo,
    remote_url: &str,
    target_dir: &Path,
    scheduler: &WorkScheduler,
) -> Result<(), SdkError> {
    let host = remote_host(remote_url);
    let timeout = Duration::from_secs(catalog.manifest.catalog.timeouts.transfer);
    let fetch_dir = target_dir.to_path_buf();
    let fetch_url = remote_url.to_owned();

    let _ = scheduler
        .run_network(host, async move {
            run_blocking_git(fetch_dir, move |dir| {
                fetch_remote(
                    &FetchRequest::builder()
                        .repo_dir(dir)
                        .remote_url(&fetch_url)
                        .timeout(timeout)
                        .build(),
                )
            })
            .await
        })
        .await?;

    if repo.checkout == CheckoutMode::Bare {
        return Ok(());
    }

    let checkout_dir = target_dir.to_path_buf();
    let pin = repo.entry.pin.trim().to_owned();
    scheduler
        .run_local(async move {
            run_blocking_git(checkout_dir, move |dir| apply_worktree_pin(dir, &pin)).await
        })
        .await
}

fn apply_worktree_pin(target_dir: &Path, pin: &str) -> Result<(), GitError> {
    let target = match pin {
        "" | "latest" => CheckoutTarget::DefaultBranch,
        other => match other.strip_prefix("refs/heads/") {
            Some(branch) => CheckoutTarget::Branch(branch),
            None if ref_exists(target_dir, &format!("refs/remotes/origin/{other}"))? => {
                CheckoutTarget::Branch(other)
            }
            None => CheckoutTarget::Detached(other),
        },
    };
    let _ = checkout_worktree_ref(target_dir, "origin", target)?;
    Ok(())
}

async fn run_blocking_git<T, F>(path: PathBuf, work: F) -> Result<T, SdkError>
where
    T: Send + 'static,
    F: FnOnce(&Path) -> Result<T, GitError> + Send + 'static,
{
    let err_path = path.clone();
    let joined = spawn_blocking(move || work(&path))
        .await
        .map_err(|err| SdkError::Io {
            path: err_path,
            source: IoError::other(format!("git worker panicked or cancelled: {err}")),
        })?;
    joined.map_err(SdkError::Git)
}

/// Fetches live branch tips in parallel for each locked repo using pure-Rust
/// `gix` local reads or Smart HTTP `info/refs` discovery.
///
/// Reports probe errors as findings and falls back to local tips if present.
pub async fn probe_live_branch_tips(
    catalog: &ResolvedCatalog,
    locked: &CatalogLock,
    selected_keys: &BTreeSet<String>,
) -> LiveBranchProbeReport {
    let scheduler = Arc::new(WorkScheduler::from_config(
        catalog.manifest.catalog.concurrency,
    ));
    let mut join_set = JoinSet::new();
    let mut task_keys: BTreeMap<TaskId, String> = BTreeMap::new();
    let http_timeout = Duration::from_secs(catalog.manifest.catalog.timeouts.http);

    for key in selected_keys {
        let Some(repo_entry) = catalog.repos.get(key) else {
            continue;
        };
        let branch_names: Vec<String> = locked
            .repos
            .get(key)
            .filter(|entry| entry.status != RepoLockStatus::UpstreamDeleted)
            .map_or_default(|entry| entry.branches.keys().cloned().collect());
        if branch_names.is_empty() {
            continue;
        }
        let key_owned = key.clone();
        let upstream = canonical_upstream(&repo_entry.entry.upstream);
        let checkout_dir = catalog.root_dir.join(&repo_entry.rel_path);
        let sched = Arc::clone(&scheduler);
        let handle = join_set.spawn(async move {
            let outcome =
                probe_single_repo_tips(&upstream, &branch_names, http_timeout, &sched).await;
            (key_owned, checkout_dir, outcome)
        });
        task_keys.insert(handle.id(), key.clone());
    }

    let mut report = LiveBranchProbeReport::default();
    let mut ordered_failures: BTreeMap<String, ProbeFailure> = BTreeMap::new();
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((key, _checkout_dir, Ok(branches))) => {
                report.live_branches.insert(key, branches);
            }
            Ok((key, checkout_dir, Err(reason))) => {
                let cached = read_local_remote_branch_tips(&checkout_dir);
                let used_cached_tips = cached.is_some();
                if let Some(tips) = cached {
                    report.cached_keys.insert(key.clone());
                    report.live_branches.insert(key.clone(), tips);
                }
                ordered_failures.insert(
                    key.clone(),
                    ProbeFailure {
                        repo_key: key,
                        reason,
                        used_cached_tips,
                    },
                );
            }
            Err(join_err) => {
                let repo_key = task_keys
                    .get(&join_err.id())
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_owned());
                ordered_failures.insert(
                    repo_key.clone(),
                    ProbeFailure {
                        repo_key,
                        reason: format!("probe task failed: {join_err}"),
                        used_cached_tips: false,
                    },
                );
            }
        }
    }
    report.failures = ordered_failures.into_values().collect();
    report
}

async fn probe_single_repo_tips(
    upstream: &str,
    branch_names: &[String],
    timeout: Duration,
    scheduler: &WorkScheduler,
) -> Result<BTreeMap<String, String>, String> {
    let host = remote_host(upstream);
    let upstream_owned = upstream.to_owned();
    let requested: BTreeSet<String> = branch_names.iter().cloned().collect();

    let snapshot = scheduler
        .run_network(host, async move {
            spawn_blocking(move || probe_remote_snapshot(&upstream_owned, timeout))
                .await
                .map_err(|err| format!("probe worker failed: {err}"))?
        })
        .await
        .map_err(|reason| redact_userinfo(&reason.replace(upstream, "<upstream>")))?;

    let filtered = snapshot
        .branches
        .into_iter()
        .filter(|(branch, _)| requested.contains(branch))
        .collect();
    Ok(filtered)
}

fn probe_remote_snapshot(upstream: &str, timeout: Duration) -> Result<RemoteRefSnapshot, String> {
    let res = match classify_remote(upstream) {
        RemoteTransport::Local(path) => discover_local_refs(&path),
        RemoteTransport::SmartHttp(url) => {
            let hosts = allowed_hosts_for_url(&url);
            discover_upload_refs(
                &ProbeRequest::builder()
                    .remote_url(&url)
                    .allowed_hosts(&hosts)
                    .timeout(timeout)
                    .build(),
            )
        }
        RemoteTransport::Ssh(url) => Err(GitError::Protocol {
            message: format!(
                "SSH remote `{url}` is not supported by pure-Rust transport; use an HTTPS remote URL"
            ),
        }),
    };
    res.map_err(|err| err.to_string())
}

fn allowed_hosts_for_url(url: &str) -> AllowedHosts {
    let host = remote_host(url);
    let hosts = AllowedHosts::new([host]);
    if url.starts_with("http://") {
        hosts.allow_insecure_loopback_http()
    } else {
        hosts
    }
}

fn redact_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after_scheme)) = rest.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        let auth_end = after_scheme
            .find(['/', ' ', '\t', '\n', '"', '\''])
            .unwrap_or(after_scheme.len());
        let Some((authority, tail)) = after_scheme.split_at_checked(auth_end) else {
            out.push_str(after_scheme);
            return out;
        };
        if let Some((_, host)) = authority.rsplit_once('@') {
            out.push_str("***@");
            out.push_str(host);
        } else {
            out.push_str(authority);
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn read_local_remote_branch_tips(checkout_dir: &Path) -> Option<BTreeMap<String, String>> {
    let repo = gix::open(checkout_dir).ok()?;
    let platform = repo.references().ok()?;
    let iter = platform.prefixed("refs/remotes/origin/").ok()?;
    let mut branches = BTreeMap::new();
    for mut reference in iter.flatten() {
        let full = reference.name().as_bstr().to_string();
        let Some(branch) = full.strip_prefix("refs/remotes/origin/") else {
            continue;
        };
        if branch == "HEAD" {
            continue;
        }
        if let Ok(oid) = reference.peel_to_id() {
            branches.insert(branch.to_owned(), oid.to_string());
        }
    }
    (!branches.is_empty()).then_some(branches)
}
