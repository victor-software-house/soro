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
pub use crate::{
    error::SdkError,
    findings::{
        CatalogFinding, FindingSeverity, check_catalog_lock_drift, check_pre_push_freshness,
        check_workspace_integrity,
    },
    lock_io::{LOCKFILE_NAME, lockfile_path, read_lockfile, write_lockfile_atomic},
};
#[cfg(feature = "tasks")]
pub use crate::{
    process::{ChildOutput, ChildSpec, DEFAULT_MAX_OUTPUT_BYTES, EnvPolicy, run_child},
    scheduler::WorkScheduler,
    tasks::{
        HookPhase, RepoCommandReport, RepoFilter, RunOptions, exec_command, run_hooks, run_task,
        select_repos,
    },
};
