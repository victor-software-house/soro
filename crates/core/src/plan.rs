//! Pure sans-IO sync planner comparing policy, lock state, and live refs.

use std::collections::{BTreeMap, BTreeSet};

use bok::Builder;
use serde::Serialize;

use crate::{
    lock::{LockedRepo, RepoLockStatus},
    model::{
        ActionsPolicy, DeletedRefPolicy, DivergedBranchPolicy, MirrorPolicy, MovedTagPolicy,
        UpstreamDeletedPolicy,
    },
};

/// Live upstream probe result handed to [`plan_repo_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamProbe {
    /// Upstream repository exists and returned live metadata and refs.
    Found {
        /// Immutable forge numeric repository ID, when supported by the host.
        repo_id: Option<u64>,
        /// Canonical upstream URL returned by the forge.
        canonical_url: String,
        /// Upstream default branch name.
        default_branch: Option<String>,
        /// Matched branch names mapped to 40-hex commit hashes.
        branches: BTreeMap<String, String>,
        /// Matched tag names mapped to 40-hex object hashes.
        tags: BTreeMap<String, String>,
        /// Matched release tags mapped to matched asset names.
        releases: BTreeMap<String, BTreeSet<String>>,
    },
    /// Upstream repository returned gone or deleted.
    Deleted {
        /// Upstream URL that was probed.
        url: String,
    },
}

/// Live mirror probe result handed to [`plan_repo_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirrorProbe {
    /// Mirror repository does not exist yet on the target forge.
    Missing,
    /// Mirror repository exists with current refs, releases, and settings.
    Present {
        /// Existing mirror branches mapped to commit hashes.
        branches: BTreeMap<String, String>,
        /// Existing mirror tags mapped to object hashes.
        tags: BTreeMap<String, String>,
        /// Existing mirror release tags mapped to asset names.
        releases: BTreeMap<String, BTreeSet<String>>,
        /// Whether GitHub Actions is disabled on the mirror.
        actions_disabled: bool,
        /// BLAKE3 digest of current custom properties on the mirror.
        custom_properties_hash: String,
    },
}

/// Whether mirror provisioning should re-verify existing provisioned mirrors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReconcileMode {
    /// Trust cached `provisioned` lock state when unchanged.
    #[default]
    SkipProvisioned,
    /// Re-verify and patch mirror settings even when already provisioned.
    ForceReconcile,
}

/// Inputs required to compute one repository's [`RepoSyncPlan`].
#[derive(Debug, Builder)]
pub struct PlanInput<'a> {
    /// Catalog repository key.
    pub repo_key: &'a str,
    /// Expected mirror slug (`org/repo`).
    pub mirror_repo: &'a str,
    /// Desired Actions setting on the mirror.
    pub desired_actions: ActionsPolicy,
    /// BLAKE3 digest of desired custom properties on the mirror.
    pub desired_properties_hash: &'a str,
    /// Policy governing divergence, deletion, moved tags, and gone upstreams.
    pub policy: MirrorPolicy,
    /// Whether to mirror releases and assets.
    #[bok(default)]
    pub sync_releases: bool,
    /// Whether to force mirror settings reconciliation.
    #[bok(default)]
    pub reconcile: ReconcileMode,
    /// Deterministic UTC stamp (`YYYYMMDD-HHMMSS`) used for archive refs.
    pub archive_stamp: &'a str,
    /// Previous lock entry for this repository, if any.
    pub locked: Option<&'a LockedRepo>,
    /// Live upstream probe result.
    pub upstream: &'a UpstreamProbe,
    /// Live mirror probe result.
    pub mirror: &'a MirrorProbe,
}

/// Single deterministic action emitted by [`plan_repo_sync`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum SyncAction {
    /// Live upstream numeric ID differs from locked `repo_id`; abort sync.
    IdentityMismatch {
        /// Numeric ID recorded in `catalog.lock`.
        expected_repo_id: u64,
        /// Numeric ID returned by live forge probe.
        actual_repo_id: u64,
        /// Probed upstream URL.
        url: String,
    },
    /// Upstream kept its `repo_id` but changed canonical URL; follow rename.
    FollowRename {
        /// Immutable forge numeric ID.
        repo_id: u64,
        /// Previous locked upstream URL.
        old_url: String,
        /// New canonical upstream URL.
        new_url: String,
    },
    /// Upstream was deleted; pause mirror without deleting refs.
    PauseDeletedUpstream {
        /// Locked numeric ID, when known.
        repo_id: Option<u64>,
        /// Upstream URL that returned gone.
        url: String,
    },
    /// Upstream was deleted and policy requires marking as archived.
    ArchiveDeletedUpstream {
        /// Locked numeric ID, when known.
        repo_id: Option<u64>,
        /// Upstream URL that returned gone.
        url: String,
    },
    /// Upstream was deleted and policy requires failing the sync.
    FailDeletedUpstream {
        /// Locked numeric ID, when known.
        repo_id: Option<u64>,
        /// Upstream URL that returned gone.
        url: String,
    },
    /// Create or reconcile the target private mirror before pushing refs.
    ProvisionMirror {
        /// Target mirror slug (`org/repo`).
        mirror_repo: String,
        /// Whether the mirror repository must be created.
        create_repo: bool,
        /// Whether Actions must be disabled before the first push.
        disable_actions: bool,
        /// Whether custom properties must be patched.
        patch_properties: bool,
    },
    /// Push a new ref that does not yet exist on the mirror.
    CreateRef {
        /// Full ref name (`refs/heads/...` or `refs/tags/...`).
        ref_name: String,
        /// Target upstream commit or object hash.
        new_oid: String,
    },
    /// Fast-forward an existing mirror branch using a ref lease.
    FastForward {
        /// Full ref name (`refs/heads/...`).
        ref_name: String,
        /// Expected current mirror hash.
        old_oid: String,
        /// New upstream hash.
        new_oid: String,
    },
    /// Archive a non-fast-forward upstream tip without overwriting mirror
    /// history.
    ArchiveDiverged {
        /// Full ref name that diverged.
        ref_name: String,
        /// Archive ref name (`refs/heads/diverged/<name>/<stamp>` or tag form).
        archive_ref: String,
        /// Upstream hash saved into `archive_ref`.
        upstream_oid: String,
        /// Existing mirror hash left intact.
        mirror_oid: String,
    },
    /// Divergence encountered while policy is `fail`.
    FailDiverged {
        /// Full ref name that diverged.
        ref_name: String,
        /// Upstream hash.
        upstream_oid: String,
        /// Existing mirror hash.
        mirror_oid: String,
    },
    /// Force-update a diverged branch or moved tag with a ref lease.
    ForceUpdate {
        /// Full ref name.
        ref_name: String,
        /// Expected current mirror hash.
        old_oid: String,
        /// New upstream hash.
        new_oid: String,
    },
    /// Delete a mirror ref removed upstream when policy is `prune`.
    PruneRef {
        /// Full ref name to delete.
        ref_name: String,
        /// Expected current mirror hash.
        old_oid: String,
    },
    /// Keep a mirror ref removed upstream when policy is `keep`.
    PreserveDeleted {
        /// Full ref name retained on the mirror.
        ref_name: String,
        /// Existing mirror hash kept intact.
        mirror_oid: String,
    },
    /// Mirror a missing release or missing filtered release assets.
    SyncRelease {
        /// Release tag name.
        tag: String,
        /// Whether the release object itself is missing on the mirror.
        create_release: bool,
        /// Sorted asset names missing from the mirror release.
        missing_assets: Vec<String>,
    },
}

/// Complete ordered plan computed for one repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoSyncPlan {
    /// Catalog repository key.
    pub repo_key: String,
    /// Resulting lock status after this plan executes.
    pub next_status: RepoLockStatus,
    /// Ordered actions to apply.
    pub actions: Vec<SyncAction>,
}

impl RepoSyncPlan {
    /// Returns `true` when zero write or blocking actions are required.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.actions.is_empty()
    }
}

/// Plans all mirror actions for one repository without performing any I/O.
///
/// `is_ancestor(old_oid, new_oid)` reports whether `old_oid` is an ancestor of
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
            tags,
            releases,
        } => plan_active_upstream(
            input,
            *repo_id,
            canonical_url,
            branches,
            tags,
            releases,
            is_ancestor,
        ),
    }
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
    live_repo_id: Option<u64>,
    canonical_url: &str,
    upstream_branches: &BTreeMap<String, String>,
    upstream_tags: &BTreeMap<String, String>,
    upstream_releases: &BTreeMap<String, BTreeSet<String>>,
    is_ancestor: F,
) -> RepoSyncPlan
where
    F: Fn(&str, &str) -> bool,
{
    let mut actions = Vec::new();
    if let Some(mismatch) = check_identity_mismatch(input.locked, live_repo_id, canonical_url) {
        return RepoSyncPlan {
            repo_key: input.repo_key.to_owned(),
            next_status: RepoLockStatus::Diverged,
            actions: vec![mismatch],
        };
    }
    if let Some(rename) = check_rename(input.locked, live_repo_id, canonical_url) {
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
        upstream_branches,
        mirror_branches,
        input.policy,
        input.archive_stamp,
        &is_ancestor,
        &mut actions,
        &mut diverged,
    );
    plan_tags(
        upstream_tags,
        mirror_tags,
        input.policy,
        input.archive_stamp,
        &mut actions,
        &mut diverged,
    );
    if input.sync_releases {
        plan_releases(upstream_releases, mirror_releases, &mut actions);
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
    let want_actions_disabled = matches!(input.desired_actions, ActionsPolicy::Disabled);
    match input.mirror {
        MirrorProbe::Missing => Some(SyncAction::ProvisionMirror {
            mirror_repo: input.mirror_repo.to_owned(),
            create_repo: true,
            disable_actions: want_actions_disabled,
            patch_properties: true,
        }),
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
            let disable_actions = want_actions_disabled && !actions_disabled;
            let patch_properties = custom_properties_hash != input.desired_properties_hash;
            (disable_actions || patch_properties).then(|| SyncAction::ProvisionMirror {
                mirror_repo: input.mirror_repo.to_owned(),
                create_repo: false,
                disable_actions,
                patch_properties,
            })
        }
    }
}

fn is_locked_provisioned_current(input: &PlanInput<'_>) -> bool {
    let want_actions_disabled = matches!(input.desired_actions, ActionsPolicy::Disabled);
    input
        .locked
        .and_then(|locked| locked.provisioned.as_ref())
        .is_some_and(|prov| {
            prov.mirror_repo == input.mirror_repo
                && prov.custom_properties_hash == input.desired_properties_hash
                && (!want_actions_disabled || prov.actions_disabled)
        })
}

fn plan_branches<F>(
    upstream: &BTreeMap<String, String>,
    mirror: &BTreeMap<String, String>,
    policy: MirrorPolicy,
    archive_stamp: &str,
    is_ancestor: &F,
    actions: &mut Vec<SyncAction>,
    diverged: &mut bool,
) where
    F: Fn(&str, &str) -> bool,
{
    for (branch, up_oid) in upstream {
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
        if branch.starts_with("diverged/") || upstream.contains_key(branch) {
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
    upstream: &BTreeMap<String, String>,
    mirror: &BTreeMap<String, String>,
    policy: MirrorPolicy,
    archive_stamp: &str,
    actions: &mut Vec<SyncAction>,
    diverged: &mut bool,
) {
    for (tag, up_oid) in upstream {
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
        if tag.starts_with("diverged/") || upstream.contains_key(tag) {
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
