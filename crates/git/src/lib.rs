//! Pure-Rust Git probing, HTTP pushes, and local checkouts for `soro`.
//!
//! Built on [`ctl_git`] and `gix`, keeping Git code out of [`soro_core`].

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod checkout;
pub mod error;
pub mod fetch;
pub mod gitmodules;
pub mod probe;
#[cfg(feature = "push")]
#[cfg_attr(docsrs, doc(cfg(feature = "push")))]
pub mod push;
mod repo_io;
pub mod worktree;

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
    fetch::{
        FetchOutcome, FetchRequest, RemoteTransport, classify_remote, fetch_remote, remote_host,
    },
    gitmodules::{
        GitmodulesEntry, SubmoduleDrift, check_gitmodules_parity, parse_gitmodules,
        render_gitmodules, sync_gitmodules_file,
    },
    probe::{RemoteRefSnapshot, discover_local_refs},
    worktree::{
        CheckoutRefOutcome, CheckoutTarget, checkout_worktree_ref, ref_exists,
        resolve_remote_default_branch,
    },
};
#[cfg(feature = "push")]
pub use crate::{
    probe::{ProbeRequest, discover_upload_refs},
    push::{MirrorPushContext, RefActionResult, execute_ref_action},
    repo_io::allowed_hosts_for_url,
};
