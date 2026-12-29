//! Pure-Rust Git probing, HTTP pushes, and local checkouts for `soro`.
//!
//! Built on [`ctl_git`] and `gix`, keeping Git code out of [`soro_core`].

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod checkout;
pub mod error;
pub mod gitmodules;
#[cfg(feature = "push")]
#[cfg_attr(docsrs, doc(cfg(feature = "push")))]
pub mod probe;
#[cfg(feature = "push")]
#[cfg_attr(docsrs, doc(cfg(feature = "push")))]
pub mod push;

#[cfg(feature = "push")]
pub use ctl_git::{AllowedHosts, HttpAuth, Lease, PushError, PushOutcome};
pub use ctl_git::{RemoteRepo, RepoSlug, gix, parse_remote, parse_slug};
pub use soro_core::CheckoutMode;

pub use crate::{
    checkout::{
        CheckoutOutcome, CheckoutSpec, head_commit_hex, is_ancestor, is_worktree_dirty,
        prepare_checkout,
    },
    error::GitError,
    gitmodules::{
        GitmodulesEntry, SubmoduleDrift, check_gitmodules_parity, parse_gitmodules,
        render_gitmodules, sync_gitmodules_file,
    },
};
#[cfg(feature = "push")]
pub use crate::{
    probe::{ProbeRequest, RemoteRefSnapshot, discover_upload_refs},
    push::{MirrorPushContext, RefActionResult, execute_ref_action},
};
