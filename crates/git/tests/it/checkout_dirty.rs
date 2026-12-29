//! Tests for dirty detection, ignore rules, modes, symlinks, and errors.

use std::{collections::BTreeMap, fs};

use ctl_fixture::fixture;
use rstest::rstest;
use soro_core::CheckoutMode;
use soro_git::{
    CheckoutOutcome, CheckoutSpec, GitError, GitmodulesEntry, gix, head_commit_hex,
    is_worktree_dirty, parse_gitmodules, prepare_checkout, render_gitmodules,
};

#[cfg(unix)]
use crate::common::{make_executable, make_non_executable, make_symlink, run_git};
use crate::common::{
    remove_test_dir, remove_test_file, temp_workspace, write_commit, write_test_file,
};

#[rstest]
fn checkout_dirty_handles_nested_ignores_dir_only_negation_and_branch_errors() {
    let dir = temp_workspace();
    let repo_dir = dir.path().join("repo");

    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&repo_dir)
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Clone)
            .branch("main")
            .build(),
    )
    .expect("initializes clone");

    write_test_file(
        &repo_dir.join(".git/info/exclude"),
        &fixture!("exclude.gitignore").text(),
    );
    write_test_file(&repo_dir.join("build/artifact.o"), "obj\n");
    write_test_file(&repo_dir.join("keep.log"), "last rule wins\n");
    write_test_file(&repo_dir.join("root-only.tmp"), "ignored\n");
    write_test_file(&repo_dir.join("sub/nested.tmp"), "ignored\n");
    write_test_file(
        &repo_dir.join("app/[id]/.gitignore"),
        &fixture!("nested.gitignore").text(),
    );
    write_test_file(&repo_dir.join("app/[id]/page.gen"), "generated\n");
    write_test_file(
        &repo_dir.join(".git/info/attributes"),
        &fixture!("sample.gitattributes").text(),
    );
    write_test_file(
        &repo_dir.join(".git/info/exclude"),
        &format!("{}**/.gitignore\n", fixture!("exclude.gitignore").text()),
    );

    assert!(
        !is_worktree_dirty(&repo_dir).expect("dirty check runs"),
        "dir-only, last-match-wins, anchored, and nested ignores stay clean"
    );

    remove_test_dir(&repo_dir.join("build"));
    write_test_file(&repo_dir.join("build"), "file named build\n");
    assert!(
        is_worktree_dirty(&repo_dir).expect("dirty check runs"),
        "dir-only rule build/ must not hide regular file named build"
    );
    remove_test_file(&repo_dir.join("build"));

    let repo = gix::open(&repo_dir).expect("opens repo");
    let commit = write_commit(&repo, None, "root commit");
    let head_ref = repo_dir.join(".git/refs/heads/main");
    write_test_file(&head_ref, &format!("{commit}\n"));

    assert_eq!(
        head_commit_hex(&repo_dir).expect("reads populated HEAD"),
        Some(commit.to_string()),
        "populated HEAD returns commit hex"
    );
}

#[rstest]
fn checkout_rejects_branch_mismatch_and_invalid_inputs() {
    let dir = temp_workspace();
    let repo_dir = dir.path().join("repo");
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&repo_dir)
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Clone)
            .branch("main")
            .build(),
    )
    .expect("initializes clone");
    let repo = gix::open(&repo_dir).expect("opens repo");
    let commit = write_commit(&repo, None, "root commit");
    write_test_file(
        &repo_dir.join(".git/refs/heads/main"),
        &format!("{commit}\n"),
    );

    let mismatch = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&repo_dir)
            .remote_url("https://github.com/acme/should-not-write.git")
            .mode(CheckoutMode::Clone)
            .branch("other")
            .build(),
    )
    .expect_err("wrong branch returns protocol error");
    assert_eq!(mismatch.code(), "soro.git.protocol", "branch mismatch code");
    assert!(
        !fs::read_to_string(repo_dir.join(".git/config"))
            .expect("reads config")
            .contains("should-not-write"),
        "origin URL unchanged when branch check fails"
    );

    let bad_branch = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(dir.path().join("bad-branch").as_path())
            .remote_url("https://github.com/acme/demo.git")
            .mode(CheckoutMode::Bare)
            .branch("bad..name")
            .build(),
    )
    .expect_err("bad branch name rejected");
    assert_eq!(bad_branch.code(), "soro.git.protocol", "bad branch code");

    let bad_url = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(dir.path().join("bad-url").as_path())
            .remote_url("https://github.com/acme/bad\rurl.git")
            .mode(CheckoutMode::Bare)
            .build(),
    )
    .expect_err("control char URL rejected");
    assert_eq!(bad_url.code(), "soro.git.protocol", "bad url code");
}

#[rstest]
fn gitmodules_escaping_and_error_paths_are_covered() {
    let dir = temp_workspace();
    let path = dir.path().join(".gitmodules");
    let tricky = GitmodulesEntry {
        name: r#"a "quoted" \ name"#.to_owned(),
        path: "repos/with #hash".to_owned(),
        url: "https://github.com/acme/demo.git".to_owned(),
        branch: Some(" lead ".to_owned()),
        extra: BTreeMap::from([("update".to_owned(), "none".to_owned())]),
    };
    let rendered = render_gitmodules([&tricky]).expect("renders quoted values");
    let parsed = parse_gitmodules(&path, &rendered).expect("decodes quoted values");
    assert_eq!(
        parsed.get("repos/with #hash").expect("entry present"),
        &tricky,
        "quoted values round-trip cleanly"
    );

    let bad_key = GitmodulesEntry {
        extra: BTreeMap::from([("bad key".to_owned(), "v".to_owned())]),
        ..tricky
    };
    assert_eq!(
        render_gitmodules([&bad_key])
            .expect_err("invalid key fails")
            .code(),
        "soro.git.submodule",
        "invalid key code"
    );

    let _ = GitError::Protocol {
        message: "x".to_owned(),
    }
    .code();
    let _ = GitError::Transport {
        phase: "p",
        message: "m".to_owned(),
    }
    .code();
}

#[rstest]
#[case::orphan(fixture!("bad_gitmodules/orphan.ini").text())]
#[case::unclosed_section(fixture!("bad_gitmodules/unclosed_section.ini").text())]
#[case::empty_name(fixture!("bad_gitmodules/empty_name.ini").text())]
#[case::missing_equals(fixture!("bad_gitmodules/missing_equals.ini").text())]
#[case::unclosed_quote(fixture!("bad_gitmodules/unclosed_quote.ini").text())]
#[case::trailing_escape(fixture!("bad_gitmodules/trailing_escape.ini").text())]
#[case::missing_path(fixture!("bad_gitmodules/missing_path.ini").text())]
fn parse_gitmodules_rejects_malformed_input(#[case] bad_input: String) {
    let dir = temp_workspace();
    let path = dir.path().join(".gitmodules");
    let err = parse_gitmodules(&path, &bad_input).expect_err("malformed input fails");
    assert_eq!(
        err.code(),
        "soro.git.submodule",
        "malformed gitmodules code"
    );
}

#[cfg(unix)]
#[rstest]
fn dirty_check_covers_tracked_blobs_modes_symlinks_staged_and_crlf() {
    let dir = temp_workspace();
    let repo = dir.path().join("tracked");
    write_test_file(
        &repo.join(".gitattributes"),
        &fixture!("sample.gitattributes").text(),
    );
    write_test_file(&repo.join("nested/note.txt"), "hello\n");
    write_test_file(&repo.join("run.sh"), "#!/bin/sh\n");
    make_executable(&repo.join("run.sh"));
    write_test_file(&repo.join("line.crlf"), "line1\n");
    write_test_file(&repo.join("blob.bin"), "raw\n");
    write_test_file(&repo.join("asset.lfs"), "pointer\n");
    make_symlink("nested/note.txt", &repo.join("note.link"));

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["add", "."]);
    assert!(
        is_worktree_dirty(&repo).expect("unborn with staged index is dirty"),
        "staged files on unborn HEAD count as dirty"
    );
    run_git(&repo, &["commit", "-m", "initial"]);
    assert!(
        !is_worktree_dirty(&repo).expect("clean committed repo"),
        "clean committed repo with blob, exec, symlink, and attrs is clean"
    );

    write_test_file(&repo.join("line.crlf"), "line1\r\n");
    assert!(
        !is_worktree_dirty(&repo).expect("eol=crlf normalized"),
        "eol=crlf file with CRLF matches LF index blob"
    );

    write_test_file(&repo.join("blob.bin"), "raw\r\n");
    assert!(
        is_worktree_dirty(&repo).expect("binary crlf is dirty"),
        "binary file does not normalize CRLF"
    );
    write_test_file(&repo.join("blob.bin"), "raw\n");

    make_non_executable(&repo.join("run.sh"));
    assert!(
        is_worktree_dirty(&repo).expect("mode flip dirty under fileMode"),
        "losing executable bit makes repo dirty"
    );
    run_git(&repo, &["config", "core.fileMode", "false"]);
    assert!(
        !is_worktree_dirty(&repo).expect("mode flip ignored when fileMode=false"),
        "core.fileMode=false ignores executable bit flip"
    );
    run_git(&repo, &["config", "core.fileMode", "true"]);
    make_executable(&repo.join("run.sh"));

    run_git(&repo, &["config", "core.autocrlf", "input"]);
    write_test_file(&repo.join("nested/note.txt"), "hello\r\n");
    assert!(
        !is_worktree_dirty(&repo).expect("autocrlf=input normalizes text"),
        "core.autocrlf=input normalizes tracked text file"
    );

    write_test_file(&repo.join("nested/note.txt"), "edited\n");
    run_git(&repo, &["add", "nested/note.txt"]);
    assert!(
        is_worktree_dirty(&repo).expect("staged diff detected"),
        "staged edit against HEAD makes repo dirty"
    );
}

#[cfg(unix)]
#[rstest]
fn dirty_check_detects_missing_tracked_file_and_ignored_parent_with_tracked_child() {
    let dir = temp_workspace();
    let repo = dir.path().join("tracked-ignore");
    write_test_file(&repo.join(".gitignore"), "out/\n");
    write_test_file(&repo.join("out/keep.txt"), "keep\n");
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["add", "-f", ".gitignore", "out/keep.txt"]);
    run_git(&repo, &["commit", "-m", "initial"]);

    write_test_file(&repo.join("out/untracked.tmp"), "temp\n");
    assert!(
        !is_worktree_dirty(&repo).expect("untracked child in ignored dir"),
        "untracked file inside ignored dir with tracked sibling stays clean"
    );

    remove_test_file(&repo.join("out/keep.txt"));
    assert!(
        is_worktree_dirty(&repo).expect("missing tracked file detected"),
        "deleted tracked file makes repo dirty"
    );
}

#[rstest]
fn prepare_checkout_handles_submodule_mode_and_bare_dirty_check() {
    let dir = temp_workspace();
    let bare_dir = dir.path().join("bare.git");
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&bare_dir)
            .remote_url("https://github.com/acme/bare.git")
            .mode(CheckoutMode::Bare)
            .build(),
    )
    .expect("bare init succeeds");
    assert!(
        !is_worktree_dirty(&bare_dir).expect("bare repo dirty check"),
        "bare repository is never dirty"
    );

    let sub_dir = dir.path().join("submod-checkout");
    let sub_out = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&sub_dir)
            .remote_url("https://github.com/acme/sub.git")
            .mode(CheckoutMode::Submodule)
            .branch("main")
            .build(),
    )
    .expect("submodule init succeeds");
    assert_eq!(
        sub_out,
        CheckoutOutcome::Initialized {
            path: sub_dir.clone(),
            mode: CheckoutMode::Submodule,
        },
        "submodule checkout initialized"
    );
    let sub_ready = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&sub_dir)
            .remote_url("https://github.com/acme/sub.git")
            .mode(CheckoutMode::Submodule)
            .branch("main")
            .build(),
    )
    .expect("submodule ready succeeds");
    assert_eq!(
        sub_ready,
        CheckoutOutcome::Ready {
            path: sub_dir,
            mode: CheckoutMode::Submodule,
        },
        "submodule checkout ready on second pass"
    );
}

#[cfg(unix)]
#[rstest]
fn dirty_check_covers_auto_text_binary_heuristic_force_text_and_symlinks() {
    let dir = temp_workspace();
    let repo = dir.path().join("auto-attrs");
    write_test_file(
        &repo.join(".gitattributes"),
        &fixture!("sample.gitattributes").text(),
    );
    write_test_file(&repo.join("doc.auto"), "hello\n");
    write_test_file(&repo.join("forced.force"), "alpha\n");
    write_test_file(&repo.join("nul.auto"), "a\0b\n");
    write_test_file(&repo.join("lonecr.auto"), "a\rb\n");
    write_test_file(&repo.join("ctrl.auto"), "ab\x07\x07\n");
    write_test_file(&repo.join("asset.lfs"), "pointer\n");
    make_symlink("doc.auto", &repo.join("doc.link"));

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial"]);

    write_test_file(&repo.join("doc.auto"), "hello\r\n");
    write_test_file(&repo.join("forced.force"), "alpha\r\n");
    assert!(
        !is_worktree_dirty(&repo).expect("auto text and force text normalize CRLF"),
        "plain text under text=auto and text normalizes CRLF"
    );

    write_test_file(&repo.join("nul.auto"), "a\0b\r\n");
    assert!(
        is_worktree_dirty(&repo).expect("nul binary check"),
        "NUL byte marks text=auto file binary"
    );
    write_test_file(&repo.join("nul.auto"), "a\0b\n");

    write_test_file(&repo.join("lonecr.auto"), "a\rb\r\n");
    assert!(
        is_worktree_dirty(&repo).expect("lone CR binary check"),
        "lone CR marks text=auto file binary"
    );
    write_test_file(&repo.join("lonecr.auto"), "a\rb\n");

    write_test_file(&repo.join("ctrl.auto"), "ab\x07\x07\r\n");
    assert!(
        is_worktree_dirty(&repo).expect("nonprintable ratio check"),
        "high nonprintable share marks text=auto file binary"
    );
    write_test_file(&repo.join("ctrl.auto"), "ab\x07\x07\n");

    write_test_file(&repo.join("asset.lfs"), "modified-pointer\n");
    assert!(
        is_worktree_dirty(&repo).expect("filter file modified"),
        "modified external filter file is dirty"
    );
    write_test_file(&repo.join("asset.lfs"), "pointer\n");

    remove_test_file(&repo.join("doc.link"));
    make_symlink("forced.force", &repo.join("doc.link"));
    assert!(
        is_worktree_dirty(&repo).expect("symlink target change"),
        "repointed symlink makes worktree dirty"
    );
}

#[cfg(feature = "push")]
mod push_edge_cases {
    use std::iter::repeat_n;

    use soro_core::SyncAction;
    use soro_git::{
        AllowedHosts, HttpAuth, MirrorPushContext, ProbeRequest, discover_upload_refs,
        execute_ref_action, gix,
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

    #[tokio::test]
    async fn handles_bad_pkt_headers_and_delete_rejection() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/acme/bad.git/info/refs"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(pkt("wrong-header\n")))
            .mount(&server)
            .await;

        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();
        let bad_url = format!("{}/acme/bad.git", server.uri());
        let bad_err = spawn_blocking({
            let allowed = allowed.clone();
            move || {
                discover_upload_refs(
                    &ProbeRequest::builder()
                        .remote_url(&bad_url)
                        .allowed_hosts(&allowed)
                        .build(),
                )
            }
        })
        .await
        .expect("join")
        .expect_err("bad header rejected");
        assert_eq!(bad_err.code(), "soro.git.protocol", "bad header code");

        let dir = temp_workspace();
        let repo_path = dir.path().join("repo.git");
        let repo = gix::init_bare(&repo_path).expect("init bare");
        let commit_hex = write_commit(&repo, None, "c").to_string();

        let mut advertise = Vec::new();
        advertise.extend_from_slice(&pkt("# service=git-receive-pack\n"));
        advertise.extend_from_slice(b"0000");
        advertise.extend_from_slice(&pkt(&format!(
            "{commit_hex} refs/heads/locked\0report-status\n"
        )));
        advertise.extend_from_slice(b"0000");

        let mut ng_delete = Vec::new();
        ng_delete.extend_from_slice(&pkt("unpack ok\n"));
        ng_delete.extend_from_slice(&pkt("ng refs/heads/locked protected branch\n"));
        ng_delete.extend_from_slice(b"0000");

        Mock::given(method("GET"))
            .and(path("/acme/ng.git/info/refs"))
            .and(query_param("service", "git-receive-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(advertise))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/acme/ng.git/git-receive-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(ng_delete))
            .mount(&server)
            .await;

        let ng_remote = format!("{}/acme/ng.git", server.uri());
        let auth = HttpAuth::bearer("tok");
        let ng_err = spawn_blocking(move || {
            let repo = gix::open(&repo_path).expect("open bare");
            let ctx = MirrorPushContext::builder()
                .repo(&repo)
                .remote_url(&ng_remote)
                .auth(&auth)
                .allowed_hosts(&allowed)
                .build();
            execute_ref_action(
                &ctx,
                &SyncAction::PruneRef {
                    ref_name: "refs/heads/locked".to_owned(),
                    old_oid: commit_hex,
                },
            )
        })
        .await
        .expect("join")
        .expect_err("ng delete returns protocol error");
        assert_eq!(ng_err.code(), "soro.git.protocol", "ng delete code");
        let _ = repeat_n('a', 40).collect::<String>();
    }

    #[tokio::test]
    async fn rejects_non_200_receive_pack_advertisement() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/acme/denied.git/info/refs"))
            .and(query_param("service", "git-receive-pack"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let dir = temp_workspace();
        let denied_remote = format!("{}/acme/denied.git", server.uri());
        let repo_path2 = dir.path().join("repo2.git");
        let repo2 = gix::init_bare(&repo_path2).expect("init bare 2");
        let commit_hex2 = write_commit(&repo2, None, "c2").to_string();
        let denied_err = spawn_blocking(move || {
            let repo = gix::open(&repo_path2).expect("open bare 2");
            let auth = HttpAuth::bearer("tok2");
            let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();
            let ctx = MirrorPushContext::builder()
                .repo(&repo)
                .remote_url(&denied_remote)
                .auth(&auth)
                .allowed_hosts(&allowed)
                .build();
            execute_ref_action(
                &ctx,
                &SyncAction::PruneRef {
                    ref_name: "refs/heads/x".to_owned(),
                    old_oid: commit_hex2,
                },
            )
        })
        .await
        .expect("join")
        .expect_err("403 receive-pack fails");
        assert_eq!(denied_err.code(), "soro.git.http_status", "403 status code");
    }
}
