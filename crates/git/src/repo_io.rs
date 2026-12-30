//! Shared internal `gix` repo helpers and host allowlists for `soro-git`.

use std::path::Path;

#[cfg(feature = "push")]
use ctl_git::AllowedHosts;
use ctl_git::gix::{self, ObjectId, refs::FullName};

use crate::error::GitError;
#[cfg(feature = "push")]
use crate::fetch::remote_host;

pub(crate) fn open_repo(path: &Path) -> Result<gix::Repository, GitError> {
    let mut repo = gix::open(path).map_err(|err| GitError::Object {
        oid: String::from("HEAD"),
        reason: format!("open repo {}: {err}", path.display()),
    })?;
    if repo.committer().is_none() {
        let mut cfg = repo.config_snapshot_mut();
        let _ = cfg.set_raw_value("user.name", "soro");
        let _ = cfg.set_raw_value("user.email", "soro@local");
    }
    Ok(repo)
}

pub(crate) fn parse_full_name(name: &str) -> Result<FullName, GitError> {
    FullName::try_from(name.to_owned()).map_err(|err| GitError::Protocol {
        message: format!("invalid git ref `{name}`: {err}"),
    })
}

pub(crate) fn parse_oid(hex: &str) -> Result<ObjectId, GitError> {
    ObjectId::from_hex(hex.as_bytes()).map_err(|err| GitError::Object {
        oid: hex.to_owned(),
        reason: err.to_string(),
    })
}

/// Builds a host allowlist scoped to the single host of `url`, permitting
/// insecure loopback HTTP only for `http://` URLs.
#[cfg(feature = "push")]
#[cfg_attr(docsrs, doc(cfg(feature = "push")))]
#[must_use]
pub fn allowed_hosts_for_url(url: &str) -> AllowedHosts {
    let host = remote_host(url);
    let hosts = AllowedHosts::new([host]);
    if url.starts_with("http://") {
        hosts.allow_insecure_loopback_http()
    } else {
        hosts
    }
}
