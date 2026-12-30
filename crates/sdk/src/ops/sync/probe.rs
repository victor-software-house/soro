//! Live upstream branch tip probing and cached remote-tracking fallback for
//! `soro check`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::Serialize;
use soro_core::{CatalogLock, RepoLockStatus, ResolvedCatalog};
use soro_git::{
    GitError, HttpAuth, ProbeRequest, RemoteRefSnapshot, RemoteTransport, allowed_hosts_for_url,
    classify_remote, discover_local_refs, discover_upload_refs, gix, remote_host,
};
use tokio::task::{Id as TaskId, JoinError, JoinSet, spawn_blocking};

use super::resolve_https_auth;
use crate::{
    findings::{FindingSeverity, canonical_upstream},
    process::{ChildSpec, EnvPolicy, run_child_bounded},
    scheduler::WorkScheduler,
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

/// Fetches live branch tips in parallel for each locked repo.
///
/// Uses pure-Rust `gix` reads and Smart HTTP discovery, keeping an SSH-only
/// fallback until pure-Rust SSH lands.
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
        let Some((upstream, branch_names, checkout_dir)) =
            collect_probe_target(catalog, locked, key)
        else {
            continue;
        };
        let key_owned = key.clone();
        let root_dir = catalog.root_dir.clone();
        let sched = Arc::clone(&scheduler);
        let handle = join_set.spawn(async move {
            let outcome =
                probe_single_repo_tips(&upstream, &branch_names, &root_dir, http_timeout, &sched)
                    .await;
            (key_owned, checkout_dir, outcome)
        });
        task_keys.insert(handle.id(), key.clone());
    }

    collect_probe_report(&mut join_set, &task_keys).await
}

fn collect_probe_target(
    catalog: &ResolvedCatalog,
    locked: &CatalogLock,
    key: &str,
) -> Option<(String, Vec<String>, PathBuf)> {
    let repo_entry = catalog.repos.get(key)?;
    let branch_names: Vec<String> = locked
        .repos
        .get(key)
        .filter(|entry| entry.status != RepoLockStatus::UpstreamDeleted)
        .map_or_default(|entry| entry.branches.keys().cloned().collect());
    if branch_names.is_empty() {
        return None;
    }
    let upstream = canonical_upstream(&repo_entry.entry.upstream);
    let checkout_dir = catalog.root_dir.join(&repo_entry.rel_path);
    Some((upstream, branch_names, checkout_dir))
}

type ProbeTaskOutput = (String, PathBuf, Result<BTreeMap<String, String>, String>);

async fn collect_probe_report(
    join_set: &mut JoinSet<ProbeTaskOutput>,
    task_keys: &BTreeMap<TaskId, String>,
) -> LiveBranchProbeReport {
    let mut report = LiveBranchProbeReport::default();
    let mut ordered_failures: BTreeMap<String, ProbeFailure> = BTreeMap::new();
    while let Some(joined) = join_set.join_next().await {
        record_probe_join(joined, task_keys, &mut report, &mut ordered_failures);
    }
    report.failures = ordered_failures.into_values().collect();
    report
}

fn record_probe_join(
    joined: Result<ProbeTaskOutput, JoinError>,
    task_keys: &BTreeMap<TaskId, String>,
    report: &mut LiveBranchProbeReport,
    ordered_failures: &mut BTreeMap<String, ProbeFailure>,
) {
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

async fn probe_single_repo_tips(
    upstream: &str,
    branch_names: &[String],
    root_dir: &Path,
    timeout_secs: u64,
    scheduler: &WorkScheduler,
) -> Result<BTreeMap<String, String>, String> {
    let host = remote_host(upstream);
    if matches!(classify_remote(upstream), RemoteTransport::Ssh(_)) {
        return probe_ssh_tips_fallback(
            upstream,
            host,
            branch_names,
            root_dir,
            timeout_secs,
            scheduler,
        )
        .await;
    }

    let upstream_owned = upstream.to_owned();
    let timeout = Duration::from_secs(timeout_secs);
    let auth = resolve_https_auth(host);
    let requested: BTreeSet<String> = branch_names.iter().cloned().collect();

    let snapshot = scheduler
        .run_network(host, async move {
            spawn_blocking(move || probe_remote_snapshot(&upstream_owned, auth.as_ref(), timeout))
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

async fn probe_ssh_tips_fallback(
    upstream: &str,
    host: &str,
    branch_names: &[String],
    root_dir: &Path,
    timeout_secs: u64,
    scheduler: &WorkScheduler,
) -> Result<BTreeMap<String, String>, String> {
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
                        .timeout_secs(timeout_secs)
                        .build(),
                ),
            )
            .await
            .map_err(|err| redact_userinfo(&err.to_string().replace(upstream, "<upstream>")))?;
        if bounded.truncated {
            return Err("git ls-remote output exceeded byte cap".to_owned());
        }
        parse_ls_remote_lines(&bounded.output.stdout, &requested, &mut branches);
    }
    Ok(branches)
}

fn parse_ls_remote_lines(
    stdout: &str,
    requested: &BTreeSet<&str>,
    branches: &mut BTreeMap<String, String>,
) {
    for line in stdout.lines() {
        if let Some((oid, ref_name)) = line.split_once('\t')
            && let Some(branch) = ref_name.strip_prefix("refs/heads/")
            && requested.contains(branch)
        {
            branches.insert(branch.to_owned(), oid.trim().to_owned());
        }
    }
}

fn probe_remote_snapshot(
    upstream: &str,
    auth: Option<&HttpAuth>,
    timeout: Duration,
) -> Result<RemoteRefSnapshot, String> {
    let res = match classify_remote(upstream) {
        RemoteTransport::Local(path) => discover_local_refs(&path),
        RemoteTransport::SmartHttp(url) => {
            let hosts = allowed_hosts_for_url(&url);
            discover_upload_refs(
                &ProbeRequest::builder()
                    .remote_url(&url)
                    .allowed_hosts(&hosts)
                    .maybe_auth(auth)
                    .timeout(timeout)
                    .build(),
            )
        }
        RemoteTransport::Ssh(url) => Err(GitError::Protocol {
            message: format!("SSH remote `{url}` requires SSH fallback"),
        }),
    };
    res.map_err(|err| err.to_string())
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
        if let Some(branch) = full.strip_prefix("refs/remotes/origin/")
            && branch != "HEAD"
            && let Ok(oid) = reference.peel_to_id()
        {
            branches.insert(branch.to_owned(), oid.to_string());
        }
    }
    (!branches.is_empty()).then_some(branches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ls_remote_lines_and_redaction_and_ssh_guard() {
        let mut out = BTreeMap::new();
        let req = BTreeSet::from(["main", "release"]);
        for line in [
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\trefs/heads/main",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\trefs/heads/dev",
            "cccccccccccccccccccccccccccccccccccccccc\trefs/tags/v1.0.0",
            "malformed_line_without_tab",
        ] {
            parse_ls_remote_lines(line, &req, &mut out);
        }
        assert_eq!(out.len(), 1);
        assert_eq!(
            out.get("main").map(String::as_str),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            redact_userinfo("err https://u:pw@example.test/a.git https://plain.test/x"),
            "err https://***@example.test/a.git https://plain.test/x"
        );
        assert_eq!(redact_userinfo("plain"), "plain");
        let err =
            probe_remote_snapshot("ssh://git@example.test/a.git", None, Duration::from_secs(5))
                .expect_err("SSH must use fallback");
        assert!(err.contains("SSH fallback"));
    }
}
