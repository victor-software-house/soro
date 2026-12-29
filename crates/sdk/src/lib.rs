//! Public workspace SDK and facade for `soro`.
//!
//! `soro-sdk` always exposes [`core`] (`soro-core`) and turns on [`git`],
//! [`forge`], and [`daemon`] behind opt-in Cargo features.

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;

#[doc(no_inline)]
pub use soro_core as core;
#[cfg(feature = "daemon")]
#[doc(no_inline)]
pub use soro_daemon as daemon;
#[cfg(feature = "forge")]
#[doc(no_inline)]
pub use soro_forge as forge;
#[cfg(feature = "git")]
#[doc(no_inline)]
pub use soro_git as git;

pub use crate::error::SdkError;

#[cfg(test)]
mod tests {
    use soro_core::CoreError;
    #[cfg(feature = "daemon")]
    use soro_daemon::DaemonError;

    use super::SdkError;

    #[test]
    fn sdk_error_forwards_crate_codes() {
        let core_err = SdkError::from(CoreError::InvalidManifest {
            path: "catalog.toml".to_owned(),
            reason: "empty".to_owned(),
        });
        assert_eq!(core_err.code(), "soro.core.invalid_manifest", "core code");

        #[cfg(feature = "daemon")]
        {
            let daemon_err = SdkError::from(DaemonError::Unavailable {
                reason: "offline".to_owned(),
            });
            assert_eq!(daemon_err.code(), "soro.daemon.unavailable", "daemon code");
        }
    }
}
