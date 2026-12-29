//! Plans mirror ref, tag, and release updates.

mod action;

use std::collections::{BTreeMap, BTreeSet};

pub use self::action::{
    ActionsChange, MirrorProbe, PlanInput, ReconcileMode, RepoSyncPlan, SyncAction, UpstreamProbe,
};
use crate::{
    lock::{LockedRepo, RepoLockStatus},
    model::{
        ActionsPolicy, DeletedRefPolicy, DivergedBranchPolicy, MirrorPolicy, MovedTagPolicy,
        UpstreamDeletedPolicy,
    },
};

/// Plans mirror updates for one repo with no I/O.
///
/// `is_ancestor(old_oid, new_oid)` checks if `old_oid` is an ancestor of
/// `new_oid` in commit history.
#[must_use]
pub fn plan_repo_sync<F>(input: &PlanInput<'_>, is_ancestor: F) -> RepoSyncPlan
where
    F: Fn(&str, &str) -> bool,
{
    match input.upstream {
        UpstreamProbe::Deleted { url } => plan_deleted_upstream(input, url),
        UpstreamProbe::Found {
            repo_id,
            canonical_url,
            default_branch: _,
            branches,
            all_branches,
            tags,
            all_tags,
            releases,
        } => {
            let found = FoundUpstream {
                repo_id: *repo_id,
                canonical_url,
                branches,
                all_branches,
                tags,
                all_tags,
                releases,
            };
            plan_active_upstream(input, &found, is_ancestor)
        }
    }
}

struct FoundUpstream<'a> {
    repo_id: Option<u64>,
    canonical_url: &'a str,
    branches: &'a BTreeMap<String, String>,
    all_branches: &'a BTreeSet<String>,
    tags: &'a BTreeMap<String, String>,
    all_tags: &'a BTreeSet<String>,
    releases: &'a BTreeMap<String, BTreeSet<String>>,
}

fn plan_deleted_upstream(input: &PlanInput<'_>, url: &str) -> RepoSyncPlan {
    let repo_id = input.locked.and_then(|locked| locked.repo_id);
    let action = match input.policy.on_upstream_deleted {
        UpstreamDeletedPolicy::Pause => SyncAction::PauseDeletedUpstream {
            repo_id,
            url: url.to_owned(),
        },
        UpstreamDeletedPolicy::Archive => SyncAction::ArchiveDeletedUpstream {
            repo_id,
            url: url.to_owned(),
        },
        UpstreamDeletedPolicy::Fail => SyncAction::FailDeletedUpstream {
            repo_id,
            url: url.to_owned(),
        },
    };
    RepoSyncPlan {
        repo_key: input.repo_key.to_owned(),
        next_status: RepoLockStatus::UpstreamDeleted,
        actions: vec![action],
    }
}

fn plan_active_upstream<F>(
    input: &PlanInput<'_>,
    upstream: &FoundUpstream<'_>,
    is_ancestor: F,
) -> RepoSyncPlan
where
    F: Fn(&str, &str) -> bool,
{
    let mut actions = Vec::new();
    if let Some(mismatch) =
        check_identity_mismatch(input.locked, upstream.repo_id, upstream.canonical_url)
    {
        return RepoSyncPlan {
            repo_key: input.repo_key.to_owned(),
            next_status: RepoLockStatus::Diverged,
            actions: vec![mismatch],
        };
    }
    if let Some(rename) = check_rename(input.locked, upstream.repo_id, upstream.canonical_url) {
        actions.push(rename);
    }
    if let Some(provision) = plan_provisioning(input) {
        actions.push(provision);
    }

    let empty_refs = BTreeMap::new();
    let empty_releases = BTreeMap::new();
    let (mirror_branches, mirror_tags, mirror_releases) = match input.mirror {
        MirrorProbe::Missing => (&empty_refs, &empty_refs, &empty_releases),
        MirrorProbe::Present {
            branches,
            tags,
            releases,
            actions_disabled: _,
            custom_properties_hash: _,
        } => (branches, tags, releases),
    };

    let mut diverged = false;
    plan_branches(
        upstream,
        mirror_branches,
        input.policy,
        input.archive_stamp,
        &is_ancestor,
        &mut actions,
        &mut diverged,
    );
    plan_tags(
        upstream,
        mirror_tags,
        input.policy,
        input.archive_stamp,
        &mut actions,
        &mut diverged,
    );
    if input.sync_releases {
        plan_releases(upstream.releases, mirror_releases, &mut actions);
    }

    RepoSyncPlan {
        repo_key: input.repo_key.to_owned(),
        next_status: if diverged { RepoLockStatus::Diverged } else { RepoLockStatus::Active },
        actions,
    }
}

fn check_identity_mismatch(
    locked: Option<&LockedRepo>,
    live_repo_id: Option<u64>,
    canonical_url: &str,
) -> Option<SyncAction> {
    let expected_repo_id = locked?.repo_id?;
    let actual_repo_id = live_repo_id?;
    (expected_repo_id != actual_repo_id).then(|| SyncAction::IdentityMismatch {
        expected_repo_id,
        actual_repo_id,
        url: canonical_url.to_owned(),
    })
}

fn check_rename(
    locked: Option<&LockedRepo>,
    live_repo_id: Option<u64>,
    canonical_url: &str,
) -> Option<SyncAction> {
    let locked = locked?;
    let repo_id = live_repo_id?;
    (locked.repo_id == Some(repo_id) && locked.upstream != canonical_url).then(|| {
        SyncAction::FollowRename {
            repo_id,
            old_url: locked.upstream.clone(),
            new_url: canonical_url.to_owned(),
        }
    })
}

fn plan_provisioning(input: &PlanInput<'_>) -> Option<SyncAction> {
    match input.mirror {
        MirrorProbe::Missing => {
            let actions_change = match input.desired_actions {
                ActionsPolicy::Disabled => Some(ActionsChange::Disable),
                ActionsPolicy::Enabled => Some(ActionsChange::Enable),
                ActionsPolicy::Inherit => None,
            };
            Some(SyncAction::ProvisionMirror {
                mirror_repo: input.mirror_repo.to_owned(),
                create_repo: true,
                actions_change,
                patch_properties: true,
            })
        }
        MirrorProbe::Present {
            branches: _,
            tags: _,
            releases: _,
            actions_disabled,
            custom_properties_hash,
        } => {
            if matches!(input.reconcile, ReconcileMode::SkipProvisioned)
                && is_locked_provisioned_current(input)
            {
                return None;
            }
            let actions_change = match (input.desired_actions, *actions_disabled) {
                (ActionsPolicy::Disabled, false) => Some(ActionsChange::Disable),
                (ActionsPolicy::Enabled, true) => Some(ActionsChange::Enable),
                (ActionsPolicy::Disabled, true)
                | (ActionsPolicy::Enabled, false)
                | (ActionsPolicy::Inherit, _) => None,
            };
            let patch_properties = custom_properties_hash != input.desired_properties_hash;
            (actions_change.is_some() || patch_properties).then(|| SyncAction::ProvisionMirror {
                mirror_repo: input.mirror_repo.to_owned(),
                create_repo: false,
                actions_change,
                patch_properties,
            })
        }
    }
}

fn is_locked_provisioned_current(input: &PlanInput<'_>) -> bool {
    input
        .locked
        .and_then(|locked| locked.provisioned.as_ref())
        .is_some_and(|prov| {
            let actions_ok = match input.desired_actions {
                ActionsPolicy::Disabled => prov.actions_disabled,
                ActionsPolicy::Enabled => !prov.actions_disabled,
                ActionsPolicy::Inherit => true,
            };
            prov.mirror_repo == input.mirror_repo
                && prov.custom_properties_hash == input.desired_properties_hash
                && actions_ok
        })
}

fn plan_branches<F>(
    upstream: &FoundUpstream<'_>,
    mirror: &BTreeMap<String, String>,
    policy: MirrorPolicy,
    archive_stamp: &str,
    is_ancestor: &F,
    actions: &mut Vec<SyncAction>,
    diverged: &mut bool,
) where
    F: Fn(&str, &str) -> bool,
{
    for (branch, up_oid) in upstream.branches {
        let ref_name = format!("refs/heads/{branch}");
        match mirror.get(branch) {
            None => actions.push(SyncAction::CreateRef {
                ref_name,
                new_oid: up_oid.clone(),
            }),
            Some(mirror_oid) if mirror_oid == up_oid => {}
            Some(mirror_oid) if is_ancestor(mirror_oid, up_oid) => {
                actions.push(SyncAction::FastForward {
                    ref_name,
                    old_oid: mirror_oid.clone(),
                    new_oid: up_oid.clone(),
                });
            }
            Some(mirror_oid) => {
                *diverged = true;
                match policy.on_diverged_branch {
                    DivergedBranchPolicy::Archive => {
                        let archive_prefix = format!("diverged/{branch}/");
                        if !already_archived(mirror, &archive_prefix, up_oid) {
                            actions.push(SyncAction::ArchiveDiverged {
                                ref_name,
                                archive_ref: format!("refs/heads/{archive_prefix}{archive_stamp}"),
                                upstream_oid: up_oid.clone(),
                                mirror_oid: mirror_oid.clone(),
                            });
                        }
                    }
                    DivergedBranchPolicy::Fail => actions.push(SyncAction::FailDiverged {
                        ref_name,
                        upstream_oid: up_oid.clone(),
                        mirror_oid: mirror_oid.clone(),
                    }),
                    DivergedBranchPolicy::Force => {
                        *diverged = false;
                        actions.push(SyncAction::ForceUpdate {
                            ref_name,
                            old_oid: mirror_oid.clone(),
                            new_oid: up_oid.clone(),
                        });
                    }
                }
            }
        }
    }

    for (branch, mirror_oid) in mirror {
        if branch.starts_with("diverged/")
            || upstream.branches.contains_key(branch)
            || upstream.all_branches.contains(branch)
        {
            continue;
        }
        let ref_name = format!("refs/heads/{branch}");
        match policy.on_deleted_ref {
            DeletedRefPolicy::Keep => actions.push(SyncAction::PreserveDeleted {
                ref_name,
                mirror_oid: mirror_oid.clone(),
            }),
            DeletedRefPolicy::Prune => actions.push(SyncAction::PruneRef {
                ref_name,
                old_oid: mirror_oid.clone(),
            }),
        }
    }
}

fn plan_tags(
    upstream: &FoundUpstream<'_>,
    mirror: &BTreeMap<String, String>,
    policy: MirrorPolicy,
    archive_stamp: &str,
    actions: &mut Vec<SyncAction>,
    diverged: &mut bool,
) {
    for (tag, up_oid) in upstream.tags {
        let ref_name = format!("refs/tags/{tag}");
        match mirror.get(tag) {
            None => actions.push(SyncAction::CreateRef {
                ref_name,
                new_oid: up_oid.clone(),
            }),
            Some(mirror_oid) if mirror_oid == up_oid => {}
            Some(mirror_oid) => match policy.on_moved_tag {
                MovedTagPolicy::Archive => {
                    *diverged = true;
                    let archive_prefix = format!("diverged/{tag}/");
                    if !already_archived(mirror, &archive_prefix, up_oid) {
                        actions.push(SyncAction::ArchiveDiverged {
                            ref_name,
                            archive_ref: format!("refs/tags/{archive_prefix}{archive_stamp}"),
                            upstream_oid: up_oid.clone(),
                            mirror_oid: mirror_oid.clone(),
                        });
                    }
                }
                MovedTagPolicy::Keep => {
                    *diverged = true;
                }
                MovedTagPolicy::Force => actions.push(SyncAction::ForceUpdate {
                    ref_name,
                    old_oid: mirror_oid.clone(),
                    new_oid: up_oid.clone(),
                }),
            },
        }
    }

    for (tag, mirror_oid) in mirror {
        if tag.starts_with("diverged/")
            || upstream.tags.contains_key(tag)
            || upstream.all_tags.contains(tag)
        {
            continue;
        }
        let ref_name = format!("refs/tags/{tag}");
        match policy.on_deleted_ref {
            DeletedRefPolicy::Keep => actions.push(SyncAction::PreserveDeleted {
                ref_name,
                mirror_oid: mirror_oid.clone(),
            }),
            DeletedRefPolicy::Prune => actions.push(SyncAction::PruneRef {
                ref_name,
                old_oid: mirror_oid.clone(),
            }),
        }
    }
}

fn plan_releases(
    upstream: &BTreeMap<String, BTreeSet<String>>,
    mirror: &BTreeMap<String, BTreeSet<String>>,
    actions: &mut Vec<SyncAction>,
) {
    for (tag, up_assets) in upstream {
        match mirror.get(tag) {
            None => actions.push(SyncAction::SyncRelease {
                tag: tag.clone(),
                create_release: true,
                missing_assets: up_assets.iter().cloned().collect(),
            }),
            Some(mirror_assets) => {
                let missing_assets: Vec<String> = up_assets
                    .iter()
                    .filter(|asset| !mirror_assets.contains(*asset))
                    .cloned()
                    .collect();
                if !missing_assets.is_empty() {
                    actions.push(SyncAction::SyncRelease {
                        tag: tag.clone(),
                        create_release: false,
                        missing_assets,
                    });
                }
            }
        }
    }
}

fn already_archived(mirror: &BTreeMap<String, String>, prefix: &str, upstream_oid: &str) -> bool {
    mirror
        .iter()
        .any(|(name, oid)| name.starts_with(prefix) && oid == upstream_oid)
}
