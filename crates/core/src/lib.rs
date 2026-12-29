//! Core model, catalog schema, lockfile, target filters, and sync planner for
//! `soro`.
//!
//! `soro-core` stays free of async runtimes, HTTP, Git, and daemon crates.
//! Callers can parse catalogs, resolve imports, filter targets, write
//! `catalog.lock`, and plan mirror syncs in memory.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;
pub mod expr;
pub mod loader;
pub mod lock;
pub mod model;
pub mod pattern;
pub mod plan;

pub use crate::{
    error::CoreError,
    expr::{TargetExpr, TargetSubject},
    loader::{
        CATALOG_STEM, ResolvedCatalog, ResolvedRepo, discover_catalog, load_catalog,
        parse_catalog_str,
    },
    lock::{
        CatalogLock, LOCK_SCHEMA_VERSION, LockedRelease, LockedReleases, LockedRepo, LockedTags,
        ProvisionedMirror, ReleaseSummary, RepoLockStatus, TagSummary, hash_properties,
    },
    model::{
        ActionsPolicy, CATALOG_SCHEMA_VERSION, CatalogConfig, CatalogFile, CheckoutMode,
        ConcurrencyConfig, DaemonConfig, DeletedRefPolicy, DivergedBranchPolicy, ForkLink,
        HooksConfig, LockRefsMode, MirrorConfig, MirrorOverride, MirrorPolicy,
        MirrorPolicyOverride, MirrorVisibility, MovedTagPolicy, ReleaseMirrorConfig,
        ReleaseMirrorOverride, RepoEntry, TaskCommand, TaskDef, TimeoutConfig,
        UpstreamDeletedPolicy,
    },
    pattern::{GlobMatcher, MirrorNameContext, MirrorNameTemplate},
    plan::{
        ActionsChange, MirrorProbe, PlanInput, ReconcileMode, RepoSyncPlan, SyncAction,
        UpstreamProbe, plan_repo_sync,
    },
};
