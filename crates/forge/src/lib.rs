//! Forge probing, mirror setup, repo ID checks, and release sync for `soro`.
//!
//! Built on [`ctl_forge`], keeping forge API calls out of [`soro_core`].

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;

pub use ctl_forge::{AllowedHosts, AuthError, HostError, Token, TokenResolver};
pub use soro_core::CoreError;

pub use crate::error::ForgeError;

#[cfg(test)]
mod tests {
    use ctl_forge::{AuthError, HostError};

    use super::ForgeError;

    #[test]
    fn forge_error_codes_cover_auth_and_host() {
        let auth_err = ForgeError::from(AuthError::InvalidHeader);
        assert_eq!(auth_err.code(), "soro.forge.auth", "auth error code");

        let host_err = ForgeError::from(HostError::HostNotAllowed {
            host: "untrusted.test".to_owned(),
        });
        assert_eq!(host_err.code(), "soro.forge.host", "host error code");
    }
}
