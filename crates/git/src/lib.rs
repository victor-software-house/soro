//! Pure-Rust Git probing, HTTP pushes, and local checkouts for `soro`.
//!
//! Built on [`ctl_git`] and `gix`, keeping Git code out of [`soro_core`].

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod error;

pub use ctl_git::{RemoteRepo, RepoSlug, parse_remote, parse_slug};
pub use soro_core::CheckoutMode;

pub use crate::error::GitError;

#[cfg(test)]
mod tests {
    use ctl_git::RepoError;

    use super::{GitError, parse_slug};

    #[test]
    fn git_error_codes_cover_remote_and_repo() {
        let remote_err = GitError::from(parse_slug("not-a-slug").expect_err("invalid slug"));
        assert_eq!(remote_err.code(), "soro.git.remote", "remote error code");

        let repo_err = GitError::from(RepoError::MissingRemoteUrl {
            name: "origin".to_owned(),
        });
        assert_eq!(repo_err.code(), "soro.git.repo", "repo error code");
    }
}
