//! Pure-Rust per-repo fetch, safe fast-forward checkout, and retryable
//! `post_clone` hook helpers for [`super::sync_catalog`].

mod probe;

use std::{
    collections::BTreeMap,
    env, fs,
    io::Error as IoError,
    path::{Path, PathBuf},
    time::Duration,
};

use soro_core::{CheckoutMode, ResolvedCatalog, ResolvedRepo};
use soro_git::{
    CheckoutOutcome, CheckoutSpec, CheckoutTarget, FetchRequest, GitError, HttpAuth,
    RemoteTransport, checkout_worktree_ref, classify_remote, fetch_remote, prepare_checkout,
    ref_exists, remote_host,
};
use tokio::task::spawn_blocking;

pub use self::probe::{LiveBranchProbeReport, ProbeFailure, probe_live_branch_tips};
use crate::{
    error::SdkError,
    findings::{canonical_upstream, pin_as_branch},
    ops::{RepoSyncRow, SyncRequest},
    process::{ChildSpec, EnvPolicy, run_child},
    scheduler::WorkScheduler,
    tasks::{HookPhase, run_hooks},
};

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
    let timeout_secs = catalog.manifest.catalog.timeouts.transfer;
    match classify_remote(remote_url) {
        RemoteTransport::Ssh(_) => {
            fetch_ssh_fallback(target_dir, host, timeout_secs, scheduler).await?;
        }
        RemoteTransport::Local(_) | RemoteTransport::SmartHttp(_) => {
            let fetch_dir = target_dir.to_path_buf();
            let fetch_url = remote_url.to_owned();
            let timeout = Duration::from_secs(timeout_secs);
            let auth = resolve_https_auth(host);
            let _ = scheduler
                .run_network(host, async move {
                    run_blocking_git(fetch_dir, move |dir| {
                        fetch_remote(
                            &FetchRequest::builder()
                                .repo_dir(dir)
                                .remote_url(&fetch_url)
                                .maybe_auth(auth.as_ref())
                                .timeout(timeout)
                                .build(),
                        )
                    })
                    .await
                })
                .await?;
        }
    }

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

async fn fetch_ssh_fallback(
    target_dir: &Path,
    host: &str,
    timeout_secs: u64,
    scheduler: &WorkScheduler,
) -> Result<(), SdkError> {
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
                    .timeout_secs(timeout_secs)
                    .build(),
            ),
        )
        .await?;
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
                    .timeout_secs(timeout_secs)
                    .build(),
            ),
        )
        .await;
    Ok(())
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

pub(super) fn resolve_https_auth(host: &str) -> Option<HttpAuth> {
    resolve_https_auth_with(host, |name| env::var(name).ok())
}

fn resolve_https_auth_with(
    host: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<HttpAuth> {
    let env_token = |name: &str| lookup(name).filter(|val| !val.trim().is_empty());
    let token = if host.eq_ignore_ascii_case("github.com") {
        env_token("SORO_GITHUB_TOKEN")
            .or_else(|| env_token("GITHUB_TOKEN"))
            .or_else(|| env_token("GH_TOKEN"))
            .or_else(|| env_token("SORO_GIT_TOKEN"))
    } else {
        env_token("SORO_GIT_TOKEN")
    };
    token.map(|secret| HttpAuth::basic("x-access-token", secret))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::github_primary("github.com", &[("SORO_GITHUB_TOKEN", "s1"), ("GITHUB_TOKEN", "g1")], true)]
    #[case::github_fallback("GITHUB.COM", &[("GITHUB_TOKEN", "  "), ("GH_TOKEN", "gh1")], true)]
    #[case::github_empty("github.com", &[("GITHUB_TOKEN", "   ")], false)]
    #[case::other_ignores_gh_token("example.test", &[("GITHUB_TOKEN", "gh1")], false)]
    #[case::other_uses_git_token("example.test", &[("SORO_GIT_TOKEN", "git1")], true)]
    fn resolve_https_auth_with_selects_expected_token(
        #[case] host: &str,
        #[case] vars: &[(&str, &str)],
        #[case] expected_some: bool,
    ) {
        let auth = resolve_https_auth_with(host, |name| {
            vars.iter()
                .find_map(|&(k, v)| (k == name).then(|| v.to_owned()))
        });
        assert_eq!(auth.is_some(), expected_some);
    }
}
