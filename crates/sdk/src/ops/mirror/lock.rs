//! Lockfile builders for mirrors and probes.

use std::collections::{BTreeMap, BTreeSet};

use soro_core::{
    ActionsPolicy, LockRefsMode, LockedRelease, LockedReleases, LockedRepo, LockedTags,
    ProvisionedMirror, RepoLockStatus, ResolvedRepo, SyncAction, UpstreamProbe,
};

use crate::findings::canonical_upstream;

pub(super) struct PostSyncLockInput<'a> {
    pub(super) refs_mode: LockRefsMode,
    pub(super) repo: &'a ResolvedRepo,
    pub(super) mirror_slug: &'a str,
    pub(super) desired_hash: &'a str,
    pub(super) prev_locked: Option<&'a LockedRepo>,
    pub(super) upstream: &'a UpstreamProbe,
    pub(super) next_status: RepoLockStatus,
    pub(super) actions: &'a [SyncAction],
}

pub(super) fn build_post_sync_lock(input: &PostSyncLockInput<'_>) -> LockedRepo {
    let renamed_url = find_renamed_url(input.actions);
    let prev = input.prev_locked;
    match input.upstream {
        UpstreamProbe::Deleted { url } => LockedRepo {
            repo_id: prev.and_then(|p| p.repo_id),
            upstream: url.clone(),
            default_branch: prev.and_then(|p| p.default_branch.clone()),
            checkout_rev: prev.and_then(|p| p.checkout_rev.clone()),
            branches: prev.map_or_else(BTreeMap::new, |p| p.branches.clone()),
            tags: prev.map_or_else(LockedTags::default, |p| p.tags.clone()),
            releases: prev.map_or_else(LockedReleases::default, |p| p.releases.clone()),
            provisioned: prev.and_then(|p| p.provisioned.clone()),
            status: input.next_status,
        },
        UpstreamProbe::Found {
            repo_id,
            canonical_url,
            default_branch,
            branches,
            all_branches: _,
            tags,
            all_tags: _,
            releases,
        } => {
            let locked_tags = lock_tags(input.refs_mode, tags);
            let locked_releases = lock_releases(input.refs_mode, releases);
            let actions_disabled = match input.repo.mirror.actions {
                ActionsPolicy::Disabled => true,
                ActionsPolicy::Enabled => false,
                ActionsPolicy::Inherit => prev
                    .and_then(|p| p.provisioned.as_ref())
                    .is_some_and(|prov| prov.actions_disabled),
            };
            LockedRepo {
                repo_id: (*repo_id).or_else(|| prev.and_then(|p| p.repo_id)),
                upstream: renamed_url.unwrap_or_else(|| canonical_upstream(canonical_url)),
                default_branch: default_branch.clone(),
                checkout_rev: prev.and_then(|p| p.checkout_rev.clone()),
                branches: branches.clone(),
                tags: locked_tags,
                releases: locked_releases,
                provisioned: Some(ProvisionedMirror {
                    mirror_repo: input.mirror_slug.to_owned(),
                    custom_properties_hash: input.desired_hash.to_owned(),
                    actions_disabled,
                }),
                status: input.next_status,
            }
        }
    }
}

pub(super) fn build_locked_from_probe(
    repo: &ResolvedRepo,
    prev: Option<&LockedRepo>,
    local_head: Option<String>,
    probe: Option<&UpstreamProbe>,
    mode: LockRefsMode,
) -> LockedRepo {
    let checkout_rev = local_head.or_else(|| prev.and_then(|p| p.checkout_rev.clone()));
    match probe {
        Some(UpstreamProbe::Found {
            repo_id,
            canonical_url,
            default_branch,
            branches,
            all_branches: _,
            tags,
            all_tags: _,
            releases,
        }) => LockedRepo {
            repo_id: (*repo_id).or_else(|| prev.and_then(|p| p.repo_id)),
            upstream: canonical_url.clone(),
            default_branch: default_branch
                .clone()
                .or_else(|| prev.and_then(|p| p.default_branch.clone())),
            checkout_rev,
            branches: branches.clone(),
            tags: lock_tags(mode, tags),
            releases: lock_releases(mode, releases),
            provisioned: prev.and_then(|p| p.provisioned.clone()),
            status: prev.map_or(RepoLockStatus::Active, |p| p.status),
        },
        Some(UpstreamProbe::Deleted { url }) => LockedRepo {
            repo_id: prev.and_then(|p| p.repo_id),
            upstream: url.clone(),
            default_branch: prev.and_then(|p| p.default_branch.clone()),
            checkout_rev,
            branches: prev.map_or_else(BTreeMap::new, |p| p.branches.clone()),
            tags: prev.map_or_else(LockedTags::default, |p| p.tags.clone()),
            releases: prev.map_or_else(LockedReleases::default, |p| p.releases.clone()),
            provisioned: prev.and_then(|p| p.provisioned.clone()),
            status: RepoLockStatus::UpstreamDeleted,
        },
        None => LockedRepo {
            repo_id: prev.and_then(|p| p.repo_id),
            upstream: repo.entry.upstream.clone(),
            default_branch: prev.and_then(|p| p.default_branch.clone()),
            checkout_rev,
            branches: prev.map_or_else(BTreeMap::new, |p| p.branches.clone()),
            tags: prev.map_or_else(LockedTags::default, |p| p.tags.clone()),
            releases: prev.map_or_else(LockedReleases::default, |p| p.releases.clone()),
            provisioned: prev.and_then(|p| p.provisioned.clone()),
            status: prev.map_or(RepoLockStatus::Active, |p| p.status),
        },
    }
}

pub(super) fn lock_tags(mode: LockRefsMode, tags: &BTreeMap<String, String>) -> LockedTags {
    match mode {
        LockRefsMode::Summary => LockedTags::summary_from(tags),
        LockRefsMode::Full => LockedTags::full_from(tags.clone()),
    }
}

pub(super) fn lock_releases(
    mode: LockRefsMode,
    releases: &BTreeMap<String, BTreeSet<String>>,
) -> LockedReleases {
    let rel_map: BTreeMap<String, LockedRelease> = releases
        .iter()
        .map(|(tag, assets)| {
            let asset_map = assets
                .iter()
                .map(|name| (name.clone(), "present".to_owned()))
                .collect();
            (
                tag.clone(),
                LockedRelease {
                    name: None,
                    assets: asset_map,
                },
            )
        })
        .collect();
    let latest_tag = rel_map.keys().next_back().cloned();
    match mode {
        LockRefsMode::Summary => LockedReleases::summary_from(&rel_map, latest_tag),
        LockRefsMode::Full => LockedReleases::full_from(rel_map),
    }
}

fn find_renamed_url(actions: &[SyncAction]) -> Option<String> {
    actions.iter().find_map(|action| match action {
        SyncAction::FollowRename {
            repo_id: _,
            old_url: _,
            new_url,
        } => Some(new_url.clone()),
        SyncAction::IdentityMismatch {
            expected_repo_id: _,
            actual_repo_id: _,
            url: _,
        }
        | SyncAction::PauseDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::ArchiveDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::FailDeletedUpstream { repo_id: _, url: _ }
        | SyncAction::ProvisionMirror {
            mirror_repo: _,
            create_repo: _,
            actions_change: _,
            patch_properties: _,
        }
        | SyncAction::CreateRef {
            ref_name: _,
            new_oid: _,
        }
        | SyncAction::FastForward {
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
        | SyncAction::FailDiverged {
            ref_name: _,
            upstream_oid: _,
            mirror_oid: _,
        }
        | SyncAction::ForceUpdate {
            ref_name: _,
            old_oid: _,
            new_oid: _,
        }
        | SyncAction::PruneRef {
            ref_name: _,
            old_oid: _,
        }
        | SyncAction::PreserveDeleted {
            ref_name: _,
            mirror_oid: _,
        }
        | SyncAction::SyncRelease {
            tag: _,
            create_release: _,
            missing_assets: _,
        } => None,
    })
}
