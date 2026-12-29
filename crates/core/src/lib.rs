//! Core model, catalog schema, lockfile, and sync planner for `soro`.
//!
//! `soro-core` stays free of async runtimes, HTTP, Git, and daemon crates.
//! Callers can parse catalogs, resolve imports, and plan syncs in memory.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;

use bok::EnumStr;

pub use crate::error::CoreError;

/// Checkout mode for a repository declared in a `soro` catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case")]
pub enum CheckoutMode {
    /// Standalone Git working tree checkout.
    #[default]
    Clone,
    /// Git submodule tracked in `.gitmodules`.
    Submodule,
    /// Bare Git object cache with no working tree.
    Bare,
    /// Remote mirror only with no local checkout.
    Remote,
}

#[cfg(test)]
mod tests {
    use super::{CheckoutMode, CoreError};

    #[test]
    fn checkout_mode_round_trips() {
        assert_eq!(CheckoutMode::default(), CheckoutMode::Clone, "default mode");
        assert_eq!(
            CheckoutMode::Submodule.as_str(),
            "submodule",
            "kebab-case wire form"
        );
        let parsed: CheckoutMode = "remote".parse().expect("valid checkout mode");
        assert_eq!(parsed, CheckoutMode::Remote, "parsed mode matches");
    }

    #[test]
    fn core_error_exposes_stable_code() {
        let err = CoreError::InvalidManifest {
            path: "catalog.yaml".to_owned(),
            reason: "missing schema".to_owned(),
        };
        assert_eq!(err.code(), "soro.core.invalid_manifest", "stable code");
    }
}
