//! Unit tests for live branch probe parsing, redaction, and SSH guards.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use rstest::rstest;

use super::{parse_ls_remote_lines, probe_remote_snapshot, redact_userinfo};

#[rstest]
#[case::requested_branch(
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\trefs/heads/main",
    Some(("main", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"))
)]
#[case::unrequested_branch("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\trefs/heads/dev", None)]
#[case::tag_ref("cccccccccccccccccccccccccccccccccccccccc\trefs/tags/v1.0.0", None)]
#[case::malformed("malformed_line_without_tab", None)]
fn parse_ls_remote_lines_filters_requested_branches(
    #[case] line: &str,
    #[case] expected: Option<(&str, &str)>,
) {
    let req = BTreeSet::from(["main", "release"]);
    let mut out = BTreeMap::new();
    parse_ls_remote_lines(line, &req, &mut out);
    let want: BTreeMap<String, String> = expected
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    assert_eq!(out, want);
}

#[rstest]
#[case::masks_credentials(
    "err https://u:pw@example.test/a.git https://plain.test/x",
    "err https://***@example.test/a.git https://plain.test/x"
)]
#[case::leaves_plain_text("plain", "plain")]
#[case::leaves_unauthenticated_url(
    "https://example.test/org/repo.git",
    "https://example.test/org/repo.git"
)]
fn redact_userinfo_masks_credentials(#[case] input: &str, #[case] expected: &str) {
    assert_eq!(redact_userinfo(input), expected);
}

#[rstest]
#[case::ssh_scheme("ssh://git@example.test/a.git")]
#[case::scp_syntax("git@example.test:acme/a.git")]
fn probe_remote_snapshot_rejects_ssh(#[case] remote: &str) {
    let err = probe_remote_snapshot(remote, None, Duration::from_secs(5))
        .expect_err("SSH must use fallback");
    assert!(err.contains("SSH fallback"));
}
