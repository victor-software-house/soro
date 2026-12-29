//! Per-repo fetch, safe fast-forward checkout, and retryable `post_clone`
//! hook helpers for [`super::sync_catalog`].

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Error as IoError,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Serialize;
use soro_core::{CatalogLock, CheckoutMode, RepoLockStatus, ResolvedCatalog, ResolvedRepo};
use soro_git::{CheckoutOutcome, CheckoutSpec, gix, prepare_checkout};
use tokio::task::{Id as TaskId, JoinSet};

use crate::{
    error::SdkError,
    findings::{FindingSeverity, canonical_upstream, pin_as_branch},
    ops::{RepoSyncRow, SyncRequest},
    process::{ChildSpec, EnvPolicy, run_child, run_child_bounded},
    scheduler::WorkScheduler,
    tasks::{HookPhase, run_hooks},
};

const LS_REMOTE_PATTERN_CHUNK: usize = 100;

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
    let host = upstream_host(remote_url);
    let timeout = catalog.manifest.catalog.timeouts.transfer;
    let task_timeout = catalog.manifest.catalog.timeouts.task;
    let empty_env = BTreeMap::new();
    let fetch_args = vec![
        "fetch".to_owned(),
        "--prune".to_owned(),
        "origin".to_owned(),
    ];
    let _ = scheduler
        .run_network(
            host,
            run_child(
                &ChildSpec::builder()
                    .program("git")
                    .args(&fetch_args)
                    .cwd(target_dir)
                    .env(&empty_env)
                    .env_policy(EnvPolicy::InheritOverlay)
                    .timeout_secs(timeout)
                    .build(),
            ),
        )
        .await?;

    if repo.checkout == CheckoutMode::Bare {
        return Ok(());
    }

    let _ = scheduler
        .run_network(
            host,
            run_child(
                &ChildSpec::builder()
                    .program("git")
                    .args(&[
                        "remote".to_owned(),
                        "set-head".to_owned(),
                        "origin".to_owned(),
                        "--auto".to_owned(),
                    ])
                    .cwd(target_dir)
                    .env(&empty_env)
                    .env_policy(EnvPolicy::InheritOverlay)
                    .timeout_secs(timeout)
                    .build(),
            ),
        )
        .await;

    checkout_target_ref(repo, target_dir, task_timeout, scheduler).await
}

async fn checkout_target_ref(
    repo: &ResolvedRepo,
    target_dir: &Path,
    timeout: u64,
    scheduler: &WorkScheduler,
) -> Result<(), SdkError> {
    let pin = repo.entry.pin.trim();
    match pin {
        "" | "latest" => {
            let default_branch = resolve_origin_default_branch(target_dir, timeout).await?;
            checkout_and_ff_branch(&default_branch, target_dir, timeout, scheduler).await
        }
        other => match other.strip_prefix("refs/heads/") {
            Some(branch) => checkout_and_ff_branch(branch, target_dir, timeout, scheduler).await,
            None if remote_branch_exists(other, target_dir).await => {
                checkout_and_ff_branch(other, target_dir, timeout, scheduler).await
            }
            None => checkout_detached_pin(other, target_dir, timeout, scheduler).await,
        },
    }
}

async fn checkout_detached_pin(
    pin: &str,
    target_dir: &Path,
    timeout: u64,
    scheduler: &WorkScheduler,
) -> Result<(), SdkError> {
    let empty_env = BTreeMap::new();
    let args = vec!["checkout".to_owned(), "--detach".to_owned(), pin.to_owned()];
    let _ = scheduler
        .run_local(run_child(
            &ChildSpec::builder()
                .program("git")
                .args(&args)
                .cwd(target_dir)
                .env(&empty_env)
                .env_policy(EnvPolicy::InheritOverlay)
                .timeout_secs(timeout)
                .build(),
        ))
        .await?;
    Ok(())
}

async fn checkout_and_ff_branch(
    branch: &str,
    target_dir: &Path,
    timeout: u64,
    scheduler: &WorkScheduler,
) -> Result<(), SdkError> {
    let empty_env = BTreeMap::new();
    let local_exists = git_ref_exists(&format!("refs/heads/{branch}"), target_dir).await;
    if !local_exists {
        let args = vec![
            "checkout".to_owned(),
            "-b".to_owned(),
            branch.to_owned(),
            format!("origin/{branch}"),
        ];
        let _ = scheduler
            .run_local(run_child(
                &ChildSpec::builder()
                    .program("git")
                    .args(&args)
                    .cwd(target_dir)
                    .env(&empty_env)
                    .env_policy(EnvPolicy::InheritOverlay)
                    .timeout_secs(timeout)
                    .build(),
            ))
            .await?;
        return Ok(());
    }

    let checkout_args = vec!["checkout".to_owned(), branch.to_owned()];
    let _ = scheduler
        .run_local(run_child(
            &ChildSpec::builder()
                .program("git")
                .args(&checkout_args)
                .cwd(target_dir)
                .env(&empty_env)
                .env_policy(EnvPolicy::InheritOverlay)
                .timeout_secs(timeout)
                .build(),
        ))
        .await?;

    let merge_args = vec![
        "merge".to_owned(),
        "--ff-only".to_owned(),
        format!("origin/{branch}"),
    ];
    let _ = scheduler
        .run_local(run_child(
            &ChildSpec::builder()
                .program("git")
                .args(&merge_args)
                .cwd(target_dir)
                .env(&empty_env)
                .env_policy(EnvPolicy::InheritOverlay)
                .timeout_secs(timeout)
                .build(),
        ))
        .await?;
    Ok(())
}

async fn resolve_origin_default_branch(
    target_dir: &Path,
    timeout: u64,
) -> Result<String, SdkError> {
    let empty_env = BTreeMap::new();
    let symref_args = vec![
        "symbolic-ref".to_owned(),
        "--short".to_owned(),
        "refs/remotes/origin/HEAD".to_owned(),
    ];
    if let Ok(out) = run_child(
        &ChildSpec::builder()
            .program("git")
            .args(&symref_args)
            .cwd(target_dir)
            .env(&empty_env)
            .env_policy(EnvPolicy::InheritOverlay)
            .timeout_secs(timeout)
            .build(),
    )
    .await
        && let Some(branch) = out.stdout.trim().strip_prefix("origin/")
        && !branch.is_empty()
    {
        return Ok(branch.to_owned());
    }

    let ls_args = vec![
        "ls-remote".to_owned(),
        "--symref".to_owned(),
        "origin".to_owned(),
        "HEAD".to_owned(),
    ];
    if let Ok(out) = run_child(
        &ChildSpec::builder()
            .program("git")
            .args(&ls_args)
            .cwd(target_dir)
            .env(&empty_env)
            .env_policy(EnvPolicy::InheritOverlay)
            .timeout_secs(timeout)
            .build(),
    )
    .await
        && let Some(branch) = parse_ls_remote_head_symref(&out.stdout)
    {
        return Ok(branch);
    }

    Err(SdkError::Io {
        path: target_dir.to_path_buf(),
        source: IoError::other("unable to resolve default branch from origin HEAD"),
    })
}

fn parse_ls_remote_head_symref(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("ref: refs/heads/")
            && let Some((branch, target)) = rest.split_once('\t')
            && target.trim() == "HEAD"
            && !branch.is_empty()
        {
            return Some(branch.to_owned());
        }
    }
    None
}

async fn remote_branch_exists(name: &str, target_dir: &Path) -> bool {
    git_ref_exists(&format!("refs/remotes/origin/{name}"), target_dir).await
}

async fn git_ref_exists(full_ref: &str, target_dir: &Path) -> bool {
    let empty_env = BTreeMap::new();
    run_child(
        &ChildSpec::builder()
            .program("git")
            .args(&[
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                "--quiet".to_owned(),
                full_ref.to_owned(),
            ])
            .cwd(target_dir)
            .env(&empty_env)
            .env_policy(EnvPolicy::InheritOverlay)
            .timeout_secs(10)
            .build(),
    )
    .await
    .is_ok()
}

fn upstream_host(upstream: &str) -> &str {
    upstream.split_once("://").map_or("local", |(_, rest)| {
        rest.split('/')
            .next()
            .filter(|host| !host.is_empty())
            .unwrap_or("local")
    })
}

/// Fetches live branch tips in parallel for each locked repo.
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
    let http_timeout = catalog.manifest.catalog.timeouts.http;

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
        let root_dir = catalog.root_dir.clone();
        let checkout_dir = catalog.root_dir.join(&repo_entry.rel_path);
        let sched = Arc::clone(&scheduler);
        let handle = join_set.spawn(async move {
            let outcome =
                probe_single_repo_tips(&upstream, &branch_names, &root_dir, http_timeout, &sched)
                    .await;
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
    root_dir: &Path,
    timeout: u64,
    scheduler: &WorkScheduler,
) -> Result<BTreeMap<String, String>, String> {
    let host = upstream_host(upstream);
    let empty_env = BTreeMap::new();
    let requested: BTreeSet<&str> = branch_names.iter().map(String::as_str).collect();
    let mut branches = BTreeMap::new();

    for chunk in branch_names.chunks(LS_REMOTE_PATTERN_CHUNK) {
        let mut args = vec![
            "ls-remote".to_owned(),
            "--heads".to_owned(),
            "--".to_owned(),
            upstream.to_owned(),
        ];
        args.extend(chunk.iter().map(|branch| format!("refs/heads/{branch}")));
        let bounded = scheduler
            .run_network(
                host,
                run_child_bounded(
                    &ChildSpec::builder()
                        .program("git")
                        .args(&args)
                        .cwd(root_dir)
                        .env(&empty_env)
                        .env_policy(EnvPolicy::InheritOverlay)
                        .timeout_secs(timeout)
                        .build(),
                ),
            )
            .await
            .map_err(|err| format_probe_error(&err, upstream))?;
        if bounded.truncated {
            return Err("git ls-remote output exceeded byte cap".to_owned());
        }
        for line in bounded.output.stdout.lines() {
            if let Some((oid, ref_name)) = line.split_once('\t')
                && let Some(branch) = ref_name.strip_prefix("refs/heads/")
                && requested.contains(branch)
            {
                branches.insert(branch.to_owned(), oid.trim().to_owned());
            }
        }
    }
    Ok(branches)
}

fn format_probe_error(err: &SdkError, upstream: &str) -> String {
    if let SdkError::ChildFailed {
        argv: _,
        status,
        stderr,
    } = err
    {
        let safe_stderr = redact_userinfo(&stderr.replace(upstream, "<upstream>"));
        format!("git ls-remote failed ({status}): {safe_stderr}")
    } else if let SdkError::ChildTimeout {
        argv: _,
        timeout_secs,
        stderr: _,
    } = err
    {
        format!("git ls-remote timed out after {timeout_secs}s")
    } else {
        redact_userinfo(&err.to_string().replace(upstream, "<upstream>"))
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
        let (authority, tail) = after_scheme.split_at(auth_end);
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
