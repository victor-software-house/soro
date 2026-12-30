//! Forge probing, mirror setup, repo ID checks, and release sync for `soro`.
//!
//! Built on [`ctl_forge`], keeping forge API calls out of [`soro_core`].

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;
#[cfg(feature = "github")]
#[cfg_attr(docsrs, doc(cfg(feature = "github")))]
pub mod github_probe;
#[cfg(feature = "github")]
#[cfg_attr(docsrs, doc(cfg(feature = "github")))]
pub mod provision;
#[cfg(feature = "github")]
#[cfg_attr(docsrs, doc(cfg(feature = "github")))]
pub mod releases;

#[cfg(feature = "github")]
pub use ctl_forge::github::{GitHubClient, GitHubConfig, GitHubError};
pub use ctl_forge::{AllowedHosts, AuthError, HostError, Token, TokenResolver};
pub use soro_core::CoreError;

pub use crate::error::ForgeError;
#[cfg(feature = "github")]
pub use crate::{
    github_probe::{DEFAULT_PROBE_CHUNK_SIZE, GitHubProbeTarget, probe_github_batch},
    provision::{
        MirrorSettingsSnapshot, MirrorSetupRequest, ProvisionOutcome, RulesetAudit,
        audit_mirror_rulesets, inspect_mirror_settings, provision_mirror,
    },
    releases::{
        DEFAULT_MAX_ASSET_BYTES, FetchedRelease, ReleaseMakeLatest, ReleaseSyncOutcome,
        ReleaseSyncRequest, SourceReleaseAsset, fetch_release_by_tag, sync_release,
    },
};
