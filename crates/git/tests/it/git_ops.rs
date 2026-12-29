//! Tests for `.gitmodules`, checkouts, ancestry, and HTTP sync.

use std::{collections::BTreeMap, fs};

use rstest::rstest;
use soro_core::CheckoutMode;
use soro_git::{
    CheckoutOutcome, CheckoutSpec, GitError, GitmodulesEntry, SubmoduleDrift,
    check_gitmodules_parity, gix, head_commit_hex, is_ancestor, is_worktree_dirty,
    parse_gitmodules, prepare_checkout, render_gitmodules, sync_gitmodules_file,
};

use crate::common::{broken_gitmodules, temp_workspace, write_commit, write_test_file};

fn sample_gitmodules() -> BTreeMap<String, GitmodulesEntry> {
    BTreeMap::from([
        (
            "repos/alpha".to_owned(),
            GitmodulesEntry {
                name: "alpha".to_owned(),
                path: "repos/alpha".to_owned(),
                url: "https://github.com/acme/alpha.git".to_owned(),
                branch: Some("main".to_owned()),
                extra: BTreeMap::from([("shallow".to_owned(), "true".to_owned())]),
            },
        ),
        (
            "repos/beta".to_owned(),
            GitmodulesEntry {
                name: "beta".to_owned(),
                path: "repos/beta".to_owned(),
                url: "https://github.com/acme/beta.git".to_owned(),
                branch: None,
                extra: BTreeMap::new(),
            },
        ),
    ])
}

#[rstest]
fn gitmodules_syncs_atomically_and_rejects_corrupt_input() {
    let dir = temp_workspace();
    let path = dir.path().join(".gitmodules");
    let expected = sample_gitmodules();

    assert!(
        sync_gitmodules_file(&path, &expected).expect("initial write succeeds"),
        "first write reports changed"
    );
    assert!(
        !sync_gitmodules_file(&path, &expected).expect("idempotent write succeeds"),
        "second identical write reports no change"
    );

    let mut without_extra = expected.clone();
    without_extra
        .get_mut("repos/alpha")
        .expect("alpha present")
        .extra
        .clear();
    assert!(
        !sync_gitmodules_file(&path, &without_extra).expect("preserves existing extra keys"),
        "existing extra key preserved without rewriting"
    );

    let raw = fs::read_to_string(&path).expect("reads .gitmodules");
    let parsed = parse_gitmodules(&path, &raw).expect("parses .gitmodules");
    assert_eq!(parsed, expected, "round-trip matches expected entries");
    assert!(
        check_gitmodules_parity(&expected, &parsed).is_empty(),
        "no drift after sync"
    );
    assert!(
        !render_gitmodules(expected.values())
            .expect("render succeeds")
            .is_empty(),
        "render produces non-empty content"
    );

    let injected = GitmodulesEntry {
        name: "bad\rsection".to_owned(),
        path: "repos/bad".to_owned(),
        url: "https://github.com/acme/bad.git".to_owned(),
        branch: None,
        extra: BTreeMap::new(),
    };
    assert_eq!(
        render_gitmodules([&injected])
            .expect_err("control chars rejected")
            .code(),
        "soro.git.submodule",
        "control char rejection code"
    );
    assert_eq!(
        parse_gitmodules(&path, &broken_gitmodules())
            .expect_err("missing url fails")
            .code(),
        "soro.git.submodule",
        "missing url code"
    );
    let broken_path = dir.path().join("broken.gitmodules");
    write_test_file(&broken_path, &broken_gitmodules());
    assert_eq!(
        sync_gitmodules_file(&broken_path, &expected)
            .expect_err("corrupt .gitmodules must not be overwritten")
            .code(),
        "soro.git.submodule",
        "corrupt file error"
    );
}

#[rstest]
fn gitmodules_detects_url_branch_missing_and_extra_drift() {
    let expected = sample_gitmodules();
    let mut mutated = expected.clone();
    mutated.remove("repos/beta");
    mutated
        .get_mut("repos/alpha")
        .expect("alpha present")
        .url
        .push_str(".old");
    mutated
        .get_mut("repos/alpha")
        .expect("alpha present")
        .branch = Some("dev".to_owned());
    mutated.insert(
        "repos/extra".to_owned(),
        GitmodulesEntry {
            name: "extra".to_owned(),
            path: "repos/extra".to_owned(),
            url: "https://github.com/acme/extra.git".to_owned(),
            branch: None,
            extra: BTreeMap::new(),
        },
    );

    let drift = check_gitmodules_parity(&expected, &mutated);
    assert_eq!(
        drift,
        vec![
            SubmoduleDrift::UrlMismatch {
                path: "repos/alpha".to_owned(),
                expected_url: "https://github.com/acme/alpha.git".to_owned(),
                actual_url: "https://github.com/acme/alpha.git.old".to_owned(),
            },
            SubmoduleDrift::BranchMismatch {
                path: "repos/alpha".to_owned(),
                expected_branch: Some("main".to_owned()),
                actual_branch: Some("dev".to_owned()),
            },
            SubmoduleDrift::MissingEntry {
                path: "repos/beta".to_owned(),
                expected_url: "https://github.com/acme/beta.git".to_owned(),
            },
            SubmoduleDrift::ExtraEntry {
                path: "repos/extra".to_owned(),
                actual_url: "https://github.com/acme/extra.git".to_owned(),
            },
        ],
        "detects url, branch, missing, and extra drift"
    );
}

#[rstest]
fn bare_checkout_and_local_gix_ancestry_checks_work() {
    let dir = temp_workspace();
    let bare_dir = dir.path().join("bare.git");

    let bare_init = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&bare_dir)
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Bare)
            .build(),
    )
    .expect("bare init succeeds");
    assert_eq!(
        bare_init,
        CheckoutOutcome::Initialized {
            path: bare_dir.clone(),
            mode: CheckoutMode::Bare,
        },
        "bare repo initialized"
    );
    let bare_ready = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&bare_dir)
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Bare)
            .build(),
    )
    .expect("bare ready succeeds");
    assert_eq!(
        bare_ready,
        CheckoutOutcome::Ready {
            path: bare_dir.clone(),
            mode: CheckoutMode::Bare,
        },
        "bare repo ready on second pass"
    );
    assert!(
        !is_worktree_dirty(&bare_dir).expect("bare dirty check"),
        "bare repo is never dirty"
    );

    let repo = gix::open(&bare_dir).expect("opens bare repo");
    let c1 = write_commit(&repo, None, "initial");
    let c2 = write_commit(&repo, Some(c1), "second");
    let c3 = write_commit(&repo, Some(c1), "diverged");

    assert!(
        is_ancestor(&bare_dir, &c1.to_string(), &c2.to_string()).expect("ancestry check"),
        "c1 is ancestor of c2"
    );
    assert!(
        !is_ancestor(&bare_dir, &c2.to_string(), &c1.to_string()).expect("reverse ancestry"),
        "c2 is not ancestor of c1"
    );
    assert!(
        !is_ancestor(&bare_dir, &c2.to_string(), &c3.to_string()).expect("diverged check"),
        "c2 and c3 diverged"
    );
    assert!(
        is_ancestor(&bare_dir, &c1.to_string(), &c1.to_string()).expect("self ancestry"),
        "commit is its own ancestor"
    );
    let bad_oid = is_ancestor(&bare_dir, "not-hex", &c1.to_string()).expect_err("bad oid fails");
    assert_eq!(bad_oid.code(), "soro.git.object", "bad oid code");
}

#[rstest]
fn clone_and_remote_checkouts_protect_dirty_trees() {
    let dir = temp_workspace();
    let remote_outcome = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(dir.path().join("unused").as_path())
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Remote)
            .build(),
    )
    .expect("remote mode succeeds");
    assert_eq!(remote_outcome, CheckoutOutcome::RemoteOnly, "remote only");

    let clone_dir = dir.path().join("clone");
    let clone_init = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Clone)
            .branch("trunk")
            .build(),
    )
    .expect("clone init succeeds");
    assert_eq!(
        clone_init,
        CheckoutOutcome::Initialized {
            path: clone_dir.clone(),
            mode: CheckoutMode::Clone,
        },
        "clone initialized"
    );
    assert_eq!(
        fs::read_to_string(clone_dir.join(".git/HEAD")).expect("reads HEAD"),
        "ref: refs/heads/trunk\n",
        "branch applied to initial HEAD"
    );
    assert!(
        head_commit_hex(&clone_dir)
            .expect("reads empty head")
            .is_none(),
        "fresh init has no HEAD commit"
    );

    let clone_ready = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url("https://github.com/acme/demo-renamed.git")
            .mode(CheckoutMode::Clone)
            .build(),
    )
    .expect("clean clone ready");
    assert_eq!(
        clone_ready,
        CheckoutOutcome::Ready {
            path: clone_dir.clone(),
            mode: CheckoutMode::Clone,
        },
        "clean clone ready"
    );
    assert!(
        fs::read_to_string(clone_dir.join(".git/config"))
            .expect("reads config")
            .contains("https://github.com/acme/demo-renamed.git"),
        "origin URL updated on existing clean repo"
    );
}

#[rstest]
fn clone_checkout_respects_excludes_and_rejects_dirty_worktree() {
    let dir = temp_workspace();
    let clone_dir = dir.path().join("clone");
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url("https://github.com/acme/demo-renamed.git")
            .mode(CheckoutMode::Clone)
            .branch("trunk")
            .build(),
    )
    .expect("clone init succeeds");

    write_test_file(&clone_dir.join(".gitignore"), "ignored.log\n");
    write_test_file(&clone_dir.join("ignored.log"), "build output\n");
    let dirty_gitignore = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url("https://github.com/acme/demo-renamed.git")
            .mode(CheckoutMode::Clone)
            .build(),
    )
    .expect_err("untracked .gitignore itself makes repo dirty");
    assert_eq!(
        dirty_gitignore.code(),
        "soro.git.dirty_worktree",
        "untracked file makes tree dirty"
    );
    fs::remove_file(clone_dir.join(".gitignore")).expect("removes temp .gitignore");
    write_test_file(&clone_dir.join(".git/info/exclude"), "ignored.log\n");
    let ignored_ready = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url("https://github.com/acme/demo-renamed.git")
            .mode(CheckoutMode::Clone)
            .branch("trunk")
            .build(),
    )
    .expect("excluded file does not trigger dirty error");
    assert_eq!(
        ignored_ready,
        CheckoutOutcome::Ready {
            path: clone_dir.clone(),
            mode: CheckoutMode::Clone,
        },
        "clean checkout ignores excluded file"
    );

    write_test_file(&clone_dir.join("local.rs"), "fn dirty() {}\n");
    let dirty_err = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url("https://github.com/acme/demo-renamed.git")
            .mode(CheckoutMode::Clone)
            .build(),
    )
    .expect_err("dirty worktree must be rejected");
    assert_eq!(
        dirty_err.code(),
        "soro.git.dirty_worktree",
        "dirty tree code"
    );
    let _ = GitError::DirtyWorktree { path: clone_dir }.code();
}

#[cfg(feature = "push")]
mod smart_http {
    use std::iter::repeat_n;

    use rstest::rstest;
    use soro_core::SyncAction;
    use soro_git::{
        AllowedHosts, HttpAuth, MirrorPushContext, ProbeRequest, PushOutcome, RefActionResult,
        discover_upload_refs, execute_ref_action, gix,
    };
    use tokio::task::spawn_blocking;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    use crate::common::{temp_workspace, write_commit};

    fn pkt(line: &str) -> Vec<u8> {
        let len = line.len() + 4;
        let mut out = format!("{len:04x}").into_bytes();
        out.extend_from_slice(line.as_bytes());
        out
    }

    fn sha(ch: char) -> String {
        repeat_n(ch, 40).collect()
    }

    #[tokio::test]
    async fn discovers_upload_pack_refs_and_redacts_secrets_on_error() {
        let server = MockServer::start().await;
        let main_oid = sha('a');
        let tag_oid = sha('b');
        let mut body = Vec::new();
        body.extend_from_slice(&pkt("# service=git-upload-pack\n"));
        body.extend_from_slice(b"0000");
        body.extend_from_slice(&pkt(&format!(
            "{main_oid} HEAD\0symref=HEAD:refs/heads/main multi_ack\n"
        )));
        body.extend_from_slice(&pkt(&format!("{main_oid} refs/heads/main\n")));
        body.extend_from_slice(&pkt(&format!("{tag_oid} refs/tags/v1.0.0\n")));
        body.extend_from_slice(&pkt(&format!("{main_oid} refs/tags/v1.0.0^{{}}\n")));
        body.extend_from_slice(b"0000");

        Mock::given(method("GET"))
            .and(path("/acme/demo.git/info/refs"))
            .and(query_param("service", "git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;

        let remote = format!("{}/acme/demo.git", server.uri());
        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();
        let auth = HttpAuth::basic("x-access-token", "top-secret-token");

        let snapshot = spawn_blocking({
            let remote = remote.clone();
            let allowed = allowed.clone();
            let auth = auth.clone();
            move || {
                discover_upload_refs(
                    &ProbeRequest::builder()
                        .remote_url(&remote)
                        .allowed_hosts(&allowed)
                        .auth(&auth)
                        .build(),
                )
            }
        })
        .await
        .expect("blocking join")
        .expect("probe succeeds");

        assert_eq!(
            snapshot.default_branch.as_deref(),
            Some("main"),
            "parsed default branch symref"
        );
        assert_eq!(
            snapshot.branches.get("main").map(String::as_str),
            Some(main_oid.as_str()),
            "parsed main branch"
        );
        assert_eq!(
            snapshot.tags.get("v1.0.0").map(String::as_str),
            Some(tag_oid.as_str()),
            "parsed v1.0.0 tag and skipped peeled entry"
        );

        Mock::given(method("GET"))
            .and(path("/acme/fail.git/info/refs"))
            .respond_with(ResponseTemplate::new(401).set_body_string(
                "denied for token top-secret-token and eC1hY2Nlc3MtdG9rZW46dG9wLXNlY3JldC10b2tlbg==",
            ))
            .mount(&server)
            .await;

        let fail_remote = format!("{}/acme/fail.git", server.uri());
        let err = spawn_blocking(move || {
            discover_upload_refs(
                &ProbeRequest::builder()
                    .remote_url(&fail_remote)
                    .allowed_hosts(&allowed)
                    .auth(&auth)
                    .build(),
            )
        })
        .await
        .expect("blocking join")
        .expect_err("401 returns error");
        assert_eq!(err.code(), "soro.git.http_status", "http status code");
        assert_eq!(
            err.to_string(),
            "git http GET info/refs failed with status 401: denied for token <redacted> and <redacted>",
            "error message redacts raw secret and base64 basic credential"
        );
    }

    async fn mount_receive_pack_mocks(server: &MockServer, commit_hex: &str) {
        let mut advertise = Vec::new();
        advertise.extend_from_slice(&pkt("# service=git-receive-pack\n"));
        advertise.extend_from_slice(b"0000");
        advertise.extend_from_slice(&pkt(&format!(
            "{commit_hex} refs/heads/stale\0report-status\n"
        )));
        advertise.extend_from_slice(b"0000");

        let mut ok_push = Vec::new();
        ok_push.extend_from_slice(&pkt("unpack ok\n"));
        ok_push.extend_from_slice(&pkt("ok refs/heads/main\n"));
        ok_push.extend_from_slice(b"0000");

        let mut ok_delete = Vec::new();
        ok_delete.extend_from_slice(&pkt("unpack ok\n"));
        ok_delete.extend_from_slice(&pkt("ok refs/heads/stale\n"));
        ok_delete.extend_from_slice(b"0000");

        Mock::given(method("GET"))
            .and(path("/acme-mirrors/demo.git/info/refs"))
            .and(query_param("service", "git-receive-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(advertise))
            .mount(server)
            .await;

        Mock::given(method("POST"))
            .and(path("/acme-mirrors/demo.git/git-receive-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(ok_push))
            .up_to_n_times(1)
            .mount(server)
            .await;

        Mock::given(method("POST"))
            .and(path("/acme-mirrors/demo.git/git-receive-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(ok_delete))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn executes_create_delete_and_lease_conflict_actions() {
        let server = MockServer::start().await;
        let dir = temp_workspace();
        let repo_path = dir.path().join("repo.git");
        let repo = gix::init_bare(&repo_path).expect("init bare");
        let commit_hex = write_commit(&repo, None, "mirror commit").to_string();
        mount_receive_pack_mocks(&server, &commit_hex).await;

        let remote = format!("{}/acme-mirrors/demo.git", server.uri());
        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();
        let auth = HttpAuth::bearer("mirror-token");

        let (created, deleted, lease_err, skipped) = spawn_blocking(move || {
            let repo = gix::open(&repo_path).expect("reopen bare repo");
            let ctx = MirrorPushContext::builder()
                .repo(&repo)
                .remote_url(&remote)
                .auth(&auth)
                .allowed_hosts(&allowed)
                .build();

            let created = execute_ref_action(
                &ctx,
                &SyncAction::CreateRef {
                    ref_name: "refs/heads/main".to_owned(),
                    new_oid: commit_hex.clone(),
                },
            )
            .expect("create push succeeds");
            let deleted = execute_ref_action(
                &ctx,
                &SyncAction::PruneRef {
                    ref_name: "refs/heads/stale".to_owned(),
                    old_oid: commit_hex,
                },
            )
            .expect("prune delete succeeds");
            let lease_err = execute_ref_action(
                &ctx,
                &SyncAction::PruneRef {
                    ref_name: "refs/heads/stale".to_owned(),
                    old_oid: sha('f'),
                },
            )
            .expect_err("wrong lease rejected");
            let skipped = execute_ref_action(
                &ctx,
                &SyncAction::PreserveDeleted {
                    ref_name: "refs/heads/kept".to_owned(),
                    mirror_oid: sha('e'),
                },
            )
            .expect("non-ref action skipped");

            (created, deleted, lease_err, skipped)
        })
        .await
        .expect("blocking join");

        assert!(
            matches!(
                created,
                RefActionResult::Pushed {
                    ref_name: _,
                    outcome: PushOutcome::Updated {
                        old_oid: _,
                        new_oid: _
                    }
                }
            ),
            "create ref updated remote"
        );
        assert!(
            matches!(
                deleted,
                RefActionResult::Deleted {
                    ref_name: _,
                    old_oid: _
                }
            ),
            "prune deleted remote ref"
        );
        assert_eq!(
            lease_err.code(),
            "soro.git.push",
            "lease conflict error code"
        );
        assert_eq!(skipped, RefActionResult::Skipped, "non-ref action skipped");
    }

    #[rstest]
    fn rejects_unlisted_host_before_network_io() {
        let allowed = AllowedHosts::new(["github.com"]);
        let err = discover_upload_refs(
            &ProbeRequest::builder()
                .remote_url("https://untrusted.example/acme/demo.git")
                .allowed_hosts(&allowed)
                .build(),
        )
        .expect_err("unlisted host rejected");
        assert_eq!(err.code(), "soro.git.push", "host rejection error code");
    }
}
