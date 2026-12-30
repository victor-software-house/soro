//! Runs one mirror sync plan with `soro-core`, `soro-git`, and `soro-forge`.

use std::{
    collections::BTreeMap,
    io::Error as IoError,
    path::{Path, PathBuf},
    time::Duration,
};

use soro_core::{
    CheckoutMode, LockedRepo, MirrorProbe, PlanInput, ReconcileMode, RepoLockStatus,
    ResolvedCatalog, ResolvedRepo, SyncAction, UpstreamProbe, hash_properties, plan_repo_sync,
};
use soro_forge::{
    AllowedHosts, ForgeError, GitHubClient, MirrorSetupRequest, audit_mirror_rulesets,
    provision_mirror,
};
use soro_git::{
    CheckoutSpec, FetchRequest, GitError, HttpAuth, MirrorPushContext, RefActionResult,
    execute_ref_action, fetch_remote, gix, is_ancestor, prepare_checkout,
};
use tokio::task::spawn_blocking;

use super::{
    MirrorRepoOutcome, MirrorSyncOptions,
    lock::{PostSyncLockInput, build_post_sync_lock},
    remote::{
        apply_release_sync, ensure_parent_dir, mirror_object_dir, mirror_remote_url,
        upstream_fetch_url,
    },
};
use crate::error::SdkError;

pub(super) struct MirrorExecContext<'a> {
    pub(super) catalog: &'a ResolvedCatalog,
    pub(super) options: &'a MirrorSyncOptions<'a>,
    pub(super) client: &'a GitHubClient,
    pub(super) git_auth: &'a HttpAuth,
    pub(super) allowed_hosts: &'a AllowedHosts,
    pub(super) archive_stamp: &'a str,
}

pub(super) struct RepoExecTarget<'a> {
    pub(super) repo: &'a ResolvedRepo,
    pub(super) obj_dir: &'a Path,
    pub(super) upstream: &'a UpstreamProbe,
    pub(super) mirror_org: &'a str,
    pub(super) mirror_name: &'a str,
    pub(super) mirror_url: &'a str,
    pub(super) desired_props: &'a BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReleaseCreateMode {
    Create,
    UpdateExisting,
}

pub(super) async fn execute_repo_mirror_plan(
    ctx: &MirrorExecContext<'_>,
    repo: &ResolvedRepo,
    mirror_slug: &str,
    prev_locked: Option<&LockedRepo>,
    upstream: &UpstreamProbe,
    mirror: &MirrorProbe,
) -> Result<(MirrorRepoOutcome, Option<LockedRepo>, Vec<String>), SdkError> {
    let desired_props = repo.mirror.effective_custom_properties();
    let desired_hash = hash_properties(&desired_props);
    let obj_dir = mirror_object_dir(ctx.catalog, repo);
    let mirror_url = mirror_remote_url(ctx.options.git_base_url, ctx.client.host(), mirror_slug);
    let needs_objects = is_upstream_found(upstream) && !ctx.options.dry_run;

    if needs_objects {
        prepare_object_store(ctx, repo, &obj_dir, upstream, mirror, &mirror_url).await?;
    }

    let mut plan_input = PlanInput::builder()
        .repo_key(&repo.key)
        .mirror_repo(mirror_slug)
        .desired_actions(repo.mirror.actions)
        .desired_properties_hash(&desired_hash)
        .policy(repo.mirror.policy)
        .reconcile(ctx.options.reconcile)
        .archive_stamp(ctx.archive_stamp)
        .maybe_locked(prev_locked)
        .upstream(upstream)
        .mirror(mirror)
        .build();
    plan_input.sync_releases = repo.mirror.releases.enabled;

    let plan = plan_repo_sync(&plan_input, |old_oid, new_oid| {
        obj_dir.exists() && is_ancestor(&obj_dir, old_oid, new_oid).unwrap_or(false)
    });

    if ctx.options.dry_run {
        let outcome = empty_outcome(&repo.key, mirror_slug, plan.next_status, plan.actions);
        return Ok((outcome, prev_locked.cloned(), Vec::new()));
    }

    if let Some(msg) = check_identity_mismatch(&repo.key, &plan.actions) {
        let outcome = empty_outcome(
            &repo.key,
            mirror_slug,
            RepoLockStatus::Diverged,
            plan.actions,
        );
        return Ok((outcome, prev_locked.cloned(), vec![msg]));
    }

    let (mirror_org, mirror_name) = mirror_slug.split_once('/').ok_or_else(|| {
        SdkError::Forge(ForgeError::InvalidSlug {
            slug: mirror_slug.to_owned(),
        })
    })?;

    let target = RepoExecTarget {
        repo,
        obj_dir: &obj_dir,
        upstream,
        mirror_org,
        mirror_name,
        mirror_url: &mirror_url,
        desired_props: &desired_props,
    };

    let mut outcome = empty_outcome(&repo.key, mirror_slug, plan.next_status, Vec::new());
    let mut audited_rulesets = false;
    let mut failures = Vec::new();
    for action in &plan.actions {
        apply_sync_action(
            ctx,
            &target,
            action,
            &mut outcome,
            &mut audited_rulesets,
            &mut failures,
        )
        .await?;
    }

    if ctx.options.reconcile == ReconcileMode::ForceReconcile
        && !audited_rulesets
        && is_mirror_present(mirror)
    {
        let audit = audit_mirror_rulesets(ctx.client, mirror_org, mirror_name).await?;
        outcome.active_rulesets = audit.active_names;
    }

    let updated_lock = build_post_sync_lock(&PostSyncLockInput {
        refs_mode: ctx.catalog.manifest.catalog.lock_refs,
        repo,
        mirror_slug,
        desired_hash: &desired_hash,
        prev_locked,
        upstream,
        next_status: plan.next_status,
        actions: &plan.actions,
    });
    outcome.actions = plan.actions;

    Ok((outcome, Some(updated_lock), failures))
}

fn empty_outcome(
    repo_key: &str,
    mirror_slug: &str,
    status: RepoLockStatus,
    actions: Vec<SyncAction>,
) -> MirrorRepoOutcome {
    MirrorRepoOutcome {
        repo_key: repo_key.to_owned(),
        mirror_repo: mirror_slug.to_owned(),
        status,
        provisioned: false,
        active_rulesets: Vec::new(),
        refs_pushed: 0,
        refs_archived: 0,
        refs_pruned: 0,
        releases_synced: 0,
        actions,
    }
}

const fn is_upstream_found(upstream: &UpstreamProbe) -> bool {
    match upstream {
        UpstreamProbe::Deleted { url: _ } => false,
        UpstreamProbe::Found {
            repo_id: _,
            canonical_url: _,
            default_branch: _,
            branches: _,
            all_branches: _,
            tags: _,
            all_tags: _,
            releases: _,
        } => true,
    }
}

const fn is_mirror_present(mirror: &MirrorProbe) -> bool {
    match mirror {
        MirrorProbe::Missing => false,
        MirrorProbe::Present {
            branches: _,
            tags: _,
            releases: _,
            actions_disabled: _,
            custom_properties_hash: _,
        } => true,
    }
}

fn check_identity_mismatch(repo_key: &str, actions: &[SyncAction]) -> Option<String> {
    let SyncAction::IdentityMismatch {
        expected_repo_id,
        actual_repo_id,
        url,
    } = actions.first()?
    else {
        return None;
    };
    Some(format!(
        "{repo_key}: upstream repo_id mismatch at {url} (locked {expected_repo_id}, live {actual_repo_id})"
    ))
}

async fn prepare_object_store(
    ctx: &MirrorExecContext<'_>,
    repo: &ResolvedRepo,
    obj_dir: &Path,
    upstream: &UpstreamProbe,
    mirror: &MirrorProbe,
    mirror_url: &str,
) -> Result<(), SdkError> {
    let UpstreamProbe::Found {
        repo_id: _,
        canonical_url,
        default_branch: _,
        branches: _,
        all_branches: _,
        tags: _,
        all_tags: _,
        releases: _,
    } = upstream
    else {
        return Ok(());
    };
    let fetch_url = upstream_fetch_url(ctx.options.git_base_url, canonical_url);
    ensure_parent_dir(obj_dir)?;
    if repo.checkout == CheckoutMode::Remote || !obj_dir.exists() {
        let _ = prepare_checkout(
            &CheckoutSpec::builder()
                .target_dir(obj_dir)
                .remote_url(&fetch_url)
                .mode(CheckoutMode::Bare)
                .build(),
        )?;
    }

    let timeout = Duration::from_secs(ctx.catalog.manifest.catalog.timeouts.transfer);
    fetch_into_store(
        obj_dir,
        &fetch_url,
        "origin",
        Some(ctx.git_auth),
        ctx.allowed_hosts,
        timeout,
    )
    .await?;

    if let MirrorProbe::Present {
        branches,
        tags,
        releases: _,
        actions_disabled: _,
        custom_properties_hash: _,
    } = mirror
        && (!branches.is_empty() || !tags.is_empty())
    {
        fetch_into_store(
            obj_dir,
            mirror_url,
            "mirror",
            Some(ctx.git_auth),
            ctx.allowed_hosts,
            timeout,
        )
        .await?;
    }
    Ok(())
}

async fn fetch_into_store(
    obj_dir: &Path,
    remote_url: &str,
    remote_name: &str,
    auth: Option<&HttpAuth>,
    allowed_hosts: &AllowedHosts,
    timeout: Duration,
) -> Result<(), SdkError> {
    let dir_owned = obj_dir.to_path_buf();
    let url_owned = remote_url.to_owned();
    let name_owned = remote_name.to_owned();
    let auth_owned = auth.cloned();
    let hosts_owned = allowed_hosts.clone();
    let err_path = dir_owned.clone();
    let res = spawn_blocking(move || {
        fetch_remote(
            &FetchRequest::builder()
                .repo_dir(&dir_owned)
                .remote_url(&url_owned)
                .remote_name(&name_owned)
                .maybe_auth(auth_owned.as_ref())
                .allowed_hosts(&hosts_owned)
                .timeout(timeout)
                .build(),
        )
    })
    .await
    .map_err(|err| SdkError::Io {
        path: err_path,
        source: IoError::other(format!("mirror fetch worker failed: {err}")),
    })?;
    let _ = res?;
    Ok(())
}

async fn apply_sync_action(
    ctx: &MirrorExecContext<'_>,
    target: &RepoExecTarget<'_>,
    action: &SyncAction,
    outcome: &mut MirrorRepoOutcome,
    audited_rulesets: &mut bool,
    failures: &mut Vec<String>,
) -> Result<(), SdkError> {
    match action {
        SyncAction::ProvisionMirror {
            mirror_repo: _,
            create_repo,
            actions_change,
            patch_properties,
        } => {
            let mut setup_req = MirrorSetupRequest::builder()
                .org(target.mirror_org)
                .repo(target.mirror_name)
                .visibility(target.repo.mirror.visibility)
                .maybe_actions_change(*actions_change)
                .custom_properties(target.desired_props)
                .build();
            setup_req.create_repo = *create_repo;
            setup_req.patch_properties = *patch_properties;
            let setup = provision_mirror(ctx.client, &setup_req).await?;
            outcome.provisioned =
                setup.created_repo || setup.actions_updated.is_some() || setup.properties_patched;
            let audit =
                audit_mirror_rulesets(ctx.client, target.mirror_org, target.mirror_name).await?;
            outcome.active_rulesets = audit.active_names;
            *audited_rulesets = true;
        }
        SyncAction::CreateRef {
            ref_name: _,
            new_oid: _,
        }
        | SyncAction::FastForward {
            ref_name: _,
            old_oid: _,
            new_oid: _,
        }
        | SyncAction::ForceUpdate {
            ref_name: _,
            old_oid: _,
            new_oid: _,
        }
        | SyncAction::ArchiveDiverged {
            ref_name: _,
            archive_ref: _,
            upstream_oid: _,
            mirror_oid: _,
        }
        | SyncAction::PruneRef {
            ref_name: _,
            old_oid: _,
        } => {
            let result = run_ref_action_blocking(
                target.obj_dir,
                target.mirror_url,
                ctx.git_auth,
                ctx.allowed_hosts,
                Duration::from_secs(ctx.catalog.manifest.catalog.timeouts.transfer),
                action,
            )
            .await?;
            record_ref_action(target.repo, action, &result, outcome, failures);
        }
        SyncAction::FailDiverged {
            ref_name,
            upstream_oid,
            mirror_oid,
        } => {
            failures.push(format!(
                "{}: diverged ref `{ref_name}` (mirror {mirror_oid}, upstream {upstream_oid})",
                target.repo.key
            ));
        }
        SyncAction::FailDeletedUpstream { repo_id: _, url } => {
            failures.push(format!("{}: upstream deleted at {url}", target.repo.key));
        }
        SyncAction::SyncRelease {
            tag,
            create_release,
            missing_assets,
        } => {
            let mode = if *create_release {
                ReleaseCreateMode::Create
            } else {
                ReleaseCreateMode::UpdateExisting
            };
            apply_release_sync(ctx, target, tag, mode, missing_assets).await?;
            outcome.releases_synced += 1;
        }
        SyncAction::IdentityMismatch {
            expected_repo_id: _,
            actual_repo_id: _,
            url: _,
        }
        | SyncAction::FollowRename {
            repo_id: _,
            old_url: _,
            new_url: _,
        }
        | SyncAction::PauseDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::ArchiveDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::PreserveDeleted {
            ref_name: _,
            mirror_oid: _,
        } => {}
    }
    Ok(())
}

fn record_ref_action(
    repo: &ResolvedRepo,
    action: &SyncAction,
    result: &RefActionResult,
    outcome: &mut MirrorRepoOutcome,
    failures: &mut Vec<String>,
) {
    match (action, result) {
        (
            SyncAction::ArchiveDiverged {
                ref_name,
                archive_ref,
                upstream_oid: _,
                mirror_oid: _,
            },
            RefActionResult::Pushed {
                ref_name: _,
                outcome: _,
            },
        ) => {
            outcome.refs_archived += 1;
            failures.push(format!(
                "{}: diverged ref `{ref_name}` archived at `{archive_ref}`",
                repo.key
            ));
        }
        (
            _,
            RefActionResult::Pushed {
                ref_name: _,
                outcome: _,
            },
        ) => {
            outcome.refs_pushed += 1;
        }
        (
            _,
            RefActionResult::Deleted {
                ref_name: _,
                old_oid: _,
            },
        ) => {
            outcome.refs_pruned += 1;
        }
        (_, RefActionResult::Skipped) => {}
    }
}

async fn run_ref_action_blocking(
    obj_dir: &Path,
    mirror_url: &str,
    auth: &HttpAuth,
    allowed_hosts: &AllowedHosts,
    timeout: Duration,
    action: &SyncAction,
) -> Result<RefActionResult, SdkError> {
    let dir_owned: PathBuf = obj_dir.to_path_buf();
    let url_owned = mirror_url.to_owned();
    let auth_owned = auth.clone();
    let hosts_owned = allowed_hosts.clone();
    let action_owned = action.clone();
    let err_path = dir_owned.clone();
    let res = spawn_blocking(move || {
        let repo = gix::open(&dir_owned).map_err(|err| GitError::Repository {
            path: dir_owned.clone(),
            reason: err.to_string(),
        })?;
        let push_ctx = MirrorPushContext::builder()
            .repo(&repo)
            .remote_url(&url_owned)
            .auth(&auth_owned)
            .allowed_hosts(&hosts_owned)
            .timeout(timeout)
            .build();
        execute_ref_action(&push_ctx, &action_owned)
    })
    .await
    .map_err(|err| SdkError::Io {
        path: err_path,
        source: IoError::other(format!("mirror push worker failed: {err}")),
    })?;
    Ok(res?)
}
