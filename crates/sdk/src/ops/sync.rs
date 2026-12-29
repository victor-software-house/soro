//! Per-repo fetch, checkout, and retryable `post_clone` hook helpers for
//! [`super::sync_catalog`].

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use soro_core::{CheckoutMode, ResolvedCatalog, ResolvedRepo};
use soro_git::{CheckoutOutcome, CheckoutSpec, prepare_checkout};

use crate::{
    error::SdkError,
    findings::pin_as_branch,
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
    let branch = pin_as_branch(&repo.entry.pin);
    let outcome = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&target_dir)
            .remote_url(&repo.entry.upstream)
            .mode(repo.checkout)
            .maybe_branch(branch)
            .build(),
    )?;
    let marker = post_clone_marker_path(&target_dir, repo.checkout);
    let (action, phase) = match outcome {
        CheckoutOutcome::Initialized { path: _, mode: _ } => {
            write_post_clone_marker(&marker)?;
            fetch_and_checkout_repo(catalog, repo, &target_dir, scheduler).await?;
            ("initialized", Some(HookPhase::PostClone))
        }
        CheckoutOutcome::Ready { path: _, mode: _ } => {
            fetch_and_checkout_repo(catalog, repo, &target_dir, scheduler).await?;
            let hook_phase =
                if marker.exists() { HookPhase::PostClone } else { HookPhase::PostSync };
            ("updated", Some(hook_phase))
        }
        CheckoutOutcome::RemoteOnly => ("remote", None),
    };
    let hooks_run = if let (true, Some(hook_phase)) = (request.run_hooks, phase) {
        let count = run_hooks(catalog, hook_phase, repo).await?.len();
        if hook_phase == HookPhase::PostClone {
            let _ = fs::remove_file(&marker);
        }
        count
    } else {
        if phase == Some(HookPhase::PostClone) {
            let _ = fs::remove_file(&marker);
        }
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
    target_dir: &Path,
    scheduler: &WorkScheduler,
) -> Result<(), SdkError> {
    let host = upstream_host(&repo.entry.upstream);
    let timeout = catalog.manifest.catalog.timeouts.transfer;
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

    if let Some(args) = build_checkout_args(repo, target_dir).await {
        let _ = scheduler
            .run_local(run_child(
                &ChildSpec::builder()
                    .program("git")
                    .args(&args)
                    .cwd(target_dir)
                    .env(&empty_env)
                    .env_policy(EnvPolicy::InheritOverlay)
                    .timeout_secs(catalog.manifest.catalog.timeouts.task)
                    .build(),
            ))
            .await?;
    }
    Ok(())
}

async fn build_checkout_args(repo: &ResolvedRepo, target_dir: &Path) -> Option<Vec<String>> {
    if let Some(branch) = pin_as_branch(&repo.entry.pin) {
        return Some(vec![
            "checkout".to_owned(),
            "-B".to_owned(),
            branch.to_owned(),
            format!("origin/{branch}"),
        ]);
    }
    if repo.entry.pin != "latest" {
        return Some(vec![
            "checkout".to_owned(),
            "--detach".to_owned(),
            repo.entry.pin.clone(),
        ]);
    }
    let empty_env = BTreeMap::new();
    let symref_args = vec![
        "symbolic-ref".to_owned(),
        "--short".to_owned(),
        "refs/remotes/origin/HEAD".to_owned(),
    ];
    let branch = run_child(
        &ChildSpec::builder()
            .program("git")
            .args(&symref_args)
            .cwd(target_dir)
            .env(&empty_env)
            .env_policy(EnvPolicy::InheritOverlay)
            .timeout_secs(10)
            .build(),
    )
    .await
    .ok()
    .and_then(|out| out.stdout.trim().strip_prefix("origin/").map(str::to_owned))
    .or_else(|| detect_remote_head_branch(target_dir));
    branch.map(|name| {
        vec![
            "checkout".to_owned(),
            "-B".to_owned(),
            name.clone(),
            format!("origin/{name}"),
        ]
    })
}

fn detect_remote_head_branch(target_dir: &Path) -> Option<String> {
    let remotes_dir = target_dir.join(".git/refs/remotes/origin");
    for candidate in ["main", "master"] {
        if remotes_dir.join(candidate).is_file() {
            return Some(candidate.to_owned());
        }
    }
    fs::read_dir(remotes_dir).ok()?.find_map(|entry| {
        let name = entry.ok()?.file_name().into_string().ok()?;
        (name != "HEAD").then_some(name)
    })
}

fn upstream_host(upstream: &str) -> &str {
    upstream.split_once("://").map_or("local", |(_, rest)| {
        rest.split('/')
            .next()
            .filter(|host| !host.is_empty())
            .unwrap_or("local")
    })
}
