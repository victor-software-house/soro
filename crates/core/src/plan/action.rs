//! Data types for the pure sans-IO sync planner.

use std::collections::{BTreeMap, BTreeSet};

use bok::{Builder, EnumStr};
use serde::Serialize;

use crate::{
    lock::{LockedRepo, RepoLockStatus},
    model::{ActionsPolicy, MirrorPolicy},
};

/// Live upstream probe result handed to [`crate::plan::plan_repo_sync`].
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
        /// Complete unfiltered set of branch names present upstream (prevents
        /// narrowing `mirror.branches` from erroneously pruning live branches).
        all_branches: BTreeSet<String>,
        /// Matched tag names mapped to 40-hex object hashes.
        tags: BTreeMap<String, String>,
        /// Complete unfiltered set of tag names present upstream (prevents
        /// narrowing `mirror.tags` from erroneously pruning live tags).
        all_tags: BTreeSet<String>,
        /// Matched release tags mapped to matched asset names.
        releases: BTreeMap<String, BTreeSet<String>>,
    },
    /// Upstream repository returned gone or deleted.
    Deleted {
        /// Upstream URL that was probed.
        url: String,
    },
}

/// Live mirror probe result handed to [`crate::plan::plan_repo_sync`].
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

/// Actions setting transition requested during mirror provisioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum ActionsChange {
    /// Disable GitHub Actions on the mirror before pushing refs.
    Disable,
    /// Enable GitHub Actions on the mirror.
    Enable,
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

/// Single deterministic action emitted by [`crate::plan::plan_repo_sync`].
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
        /// Optional Actions setting change to apply on the mirror.
        #[serde(skip_serializing_if = "Option::is_none")]
        actions_change: Option<ActionsChange>,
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
    /// Returns `true` when zero write or blocking actions are required
    /// (`PreserveDeleted` notices do not perform writes).
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.actions.iter().all(|action| {
            matches!(
                action,
                SyncAction::PreserveDeleted {
                    ref_name: _,
                    mirror_oid: _
                }
            )
        })
    }
}
