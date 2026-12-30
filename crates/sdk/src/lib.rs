//! Public workspace SDK, scheduler, task runner, checks, and facade for `soro`.
//!
//! `soro-sdk` always exposes [`core`] (`soro-core`), lockfile I/O, and typed
//! workspace checks, and turns on [`git`], [`forge`], [`daemon`], [`tasks`],
//! and [`forkctl`] behind opt-in Cargo features.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;
pub mod findings;
#[cfg(feature = "forkctl")]
#[cfg_attr(docsrs, doc(cfg(feature = "forkctl")))]
pub mod forkctl;
pub mod lock_io;
pub mod ops;
#[cfg(feature = "tasks")]
#[cfg_attr(docsrs, doc(cfg(feature = "tasks")))]
pub mod process;
#[cfg(feature = "tasks")]
#[cfg_attr(docsrs, doc(cfg(feature = "tasks")))]
pub mod scheduler;
#[cfg(feature = "tasks")]
#[cfg_attr(docsrs, doc(cfg(feature = "tasks")))]
pub mod tasks;

#[doc(no_inline)]
pub use soro_core as core;
#[cfg(feature = "daemon")]
#[cfg_attr(docsrs, doc(cfg(feature = "daemon")))]
#[doc(no_inline)]
pub use soro_daemon as daemon;
#[cfg(feature = "forge")]
#[cfg_attr(docsrs, doc(cfg(feature = "forge")))]
#[doc(no_inline)]
pub use soro_forge as forge;
#[cfg(feature = "git")]
#[cfg_attr(docsrs, doc(cfg(feature = "git")))]
#[doc(no_inline)]
pub use soro_git as git;

#[cfg(feature = "forkctl")]
pub use crate::forkctl::{ForkLagReport, check_fork_lag, parse_forkctl_status_json};
#[cfg(all(feature = "daemon", feature = "tasks"))]
pub use crate::ops::serve_daemon;
#[cfg(all(feature = "git", feature = "forge", feature = "tasks"))]
pub use crate::ops::{
    CatalogSyncSummary, MirrorRepoOutcome, MirrorSyncOptions, MirrorSyncReport,
    has_github_token_env, lock_catalog_live, sync_catalog_with_mirrors, sync_mirrors,
};
#[cfg(all(feature = "git", feature = "tasks"))]
pub use crate::ops::{LiveBranchProbeReport, ProbeFailure, probe_live_branch_tips, sync_catalog};
pub use crate::{
    error::SdkError,
    findings::{
        CatalogFinding, FindingSeverity, canonical_upstream, check_catalog_lock_drift,
        check_pre_push_freshness, check_pre_push_freshness_with_cached, check_workspace_integrity,
    },
    lock_io::{LOCKFILE_NAME, lockfile_path, read_lockfile, write_lockfile_atomic},
    ops::{
        CatalogInitFormat, InitMode, InitRequest, InitSummary, LockSummary, LockWriteMode,
        RepoStatusRow, RepoSyncRow, SyncSummary, init_catalog, lock_catalog,
    },
};
#[cfg(feature = "tasks")]
pub use crate::{
    ops::{SyncRequest, block_on, inspect_status},
    process::{
        BoundedChildOutput, ChildOutput, ChildSpec, DEFAULT_MAX_OUTPUT_BYTES, EnvPolicy, run_child,
        run_child_bounded,
    },
    scheduler::WorkScheduler,
    tasks::{
        HookPhase, RepoCommandReport, RepoFilter, RunOptions, exec_command, run_hooks, run_task,
        select_repos,
    },
};
