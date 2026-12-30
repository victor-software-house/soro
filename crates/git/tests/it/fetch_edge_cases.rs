//! Edge-case tests for fetch and checkout.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::{
    fs::{self, Permissions},
    path::Path,
};

use rstest::rstest;
use soro_core::CheckoutMode;
use soro_git::{
    CheckoutSpec, CheckoutTarget, FetchRequest, GitError, checkout_worktree_ref, fetch_remote,
    head_commit_hex, is_worktree_dirty, prepare_checkout,
};

use crate::common::{create_test_dir, temp_workspace, write_test_file};
#[cfg(unix)]
use crate::common::{make_symlink, run_git};

#[cfg(unix)]
#[rstest]
fn checkout_rejects_gitattributes_external_filter_and_bare_repo_and_unknown_ref() {
    let dir = temp_workspace();
    let upstream = dir.path().join("upstream");
    create_test_dir(&upstream);
    run_git(&upstream, &["init", "-b", "main"]);
    write_test_file(&upstream.join(".gitattributes"), "*.bin filter=lfs\n");
    write_test_file(&upstream.join("data.bin"), "binary payload\n");
    run_git(&upstream, &["add", "."]);
    run_git(&upstream, &["commit", "-m", "add lfs attribute"]);

    let remote_str = upstream.display().to_string();

    let bare_dir = dir.path().join("bare.git");
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&bare_dir)
            .remote_url(&remote_str)
            .mode(CheckoutMode::Bare)
            .build(),
    )
    .expect("prepares bare repo");
    let _ = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&bare_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("fetches bare repo");
    let bare_err = checkout_worktree_ref(&bare_dir, "origin", CheckoutTarget::DefaultBranch)
        .expect_err("bare repo cannot materialize worktree");
    assert!(
        matches!(bare_err, GitError::Protocol { message: _ }),
        "expected protocol error for bare checkout, got {bare_err:?}"
    );

    let clone_dir = dir.path().join("clone");
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url(&remote_str)
            .mode(CheckoutMode::Clone)
            .build(),
    )
    .expect("prepares clone");
    let _ = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("fetches clone");

    let filter_err = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::DefaultBranch)
        .expect_err("external filter must abort checkout");
    assert!(
        matches!(filter_err, GitError::Protocol { message: _ }),
        "expected protocol error for .gitattributes filter, got {filter_err:?}"
    );

    let missing_err =
        checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Branch("nonexistent"))
            .expect_err("unknown branch fails");
    assert!(
        matches!(missing_err, GitError::Protocol { message: _ }),
        "expected protocol error for unknown branch, got {missing_err:?}"
    );
}

#[cfg(unix)]
#[expect(clippy::expect_used, reason = "integration test helper")]
fn commit_v2_transitions(upstream: &Path, v1_head: &str) {
    run_git(
        upstream,
        &["rm", "morph", "link_slot", "deep/sub/stale.txt"],
    );
    write_test_file(&upstream.join("morph/nested.txt"), "now a dir\n");
    write_test_file(&upstream.join("link_slot"), "now a file\n");
    write_test_file(&upstream.join("bin/run.sh"), "#!/bin/sh\n");
    fs::set_permissions(upstream.join("bin/run.sh"), Permissions::from_mode(0o755))
        .expect("chmod +x");
    run_git(upstream, &["add", "."]);
    run_git(
        upstream,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{v1_head},submod"),
        ],
    );
    run_git(upstream, &["commit", "-m", "v2 transitions"]);
    run_git(upstream, &["tag", "-f", "v1.0.0"]);
}

#[cfg(unix)]
#[rstest]
fn checkout_handles_type_transitions_annotated_tags_and_preserves_populated_dirs() {
    let dir = temp_workspace();
    let upstream = dir.path().join("upstream");
    create_test_dir(&upstream);
    run_git(&upstream, &["init", "-b", "main"]);
    write_test_file(&upstream.join("morph"), "initial file\n");
    write_test_file(&upstream.join("deep/sub/stale.txt"), "will vanish\n");
    make_symlink("morph", &upstream.join("link_slot"));
    run_git(&upstream, &["add", "."]);
    run_git(&upstream, &["commit", "-m", "v1"]);
    run_git(&upstream, &["tag", "-a", "v1.0.0", "-m", "annotated v1"]);
    let v1_head = head_commit_hex(&upstream)
        .expect("reads v1 head")
        .expect("v1 head exists");

    let remote_str = upstream.display().to_string();
    let clone_dir = dir.path().join("clone");
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url(&remote_str)
            .mode(CheckoutMode::Clone)
            .build(),
    )
    .expect("prepares clone");
    let first = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("first fetch succeeds");
    assert!(first.objects_written > 0);
    let second = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("second fetch succeeds");
    assert_eq!(second.objects_written, 0, "idempotent fetch writes 0");

    let tag_co = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Detached("v1.0.0"))
        .expect("peels annotated tag");
    assert_eq!(tag_co.head_oid, v1_head);
    assert!(tag_co.branch.is_none());

    commit_v2_transitions(&upstream, &v1_head);
    let _ = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("fetches v2");
    let branch_co = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Branch("main"))
        .expect("checks out transitioned tree");
    assert_eq!(branch_co.branch.as_deref(), Some("main"));
    assert_eq!(
        fs::read_to_string(clone_dir.join("morph/nested.txt")).expect("reads transitioned file"),
        "now a dir\n"
    );
    assert_eq!(
        fs::read_to_string(clone_dir.join("link_slot")).expect("reads replaced symlink"),
        "now a file\n"
    );
    let exec_mode = fs::metadata(clone_dir.join("bin/run.sh"))
        .expect("exec meta")
        .permissions()
        .mode();
    assert_ne!(exec_mode & 0o111, 0, "executable bit preserved");
    assert!(clone_dir.join("submod").is_dir(), "gitlink dir created");
    assert!(!clone_dir.join("deep").exists(), "empty parent dirs pruned");
    assert!(!is_worktree_dirty(&clone_dir).expect("dirty check"));

    run_git(&upstream, &["rm", "-r", "morph"]);
    write_test_file(&upstream.join("morph"), "back to file\n");
    run_git(&upstream, &["add", "morph"]);
    run_git(&upstream, &["commit", "-m", "v3 back to file"]);
    let _ = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("fetches v3");
    write_test_file(&clone_dir.join(".git/info/exclude"), "morph/ignored.txt\n");
    write_test_file(&clone_dir.join("morph/ignored.txt"), "keep me\n");
    let blocked = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Branch("main"))
        .expect_err("ignored file in directory blocks file replacement");
    assert!(
        matches!(blocked, GitError::Protocol { message: _ }),
        "expected protocol error for non-empty dir replacement, got {blocked:?}"
    );
    fs::remove_file(clone_dir.join("morph/ignored.txt")).expect("removes ignored file");

    let v3_co = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Branch("main"))
        .expect("empty dir after stale removal transitions cleanly to file");
    assert_eq!(v3_co.branch.as_deref(), Some("main"));
    assert_eq!(
        fs::read_to_string(clone_dir.join("morph")).expect("reads morph file"),
        "back to file\n"
    );
}

#[cfg(feature = "push")]
mod smart_http_edge_cases {
    use std::io::Write as _;

    use flate2::{Compression, write::ZlibEncoder};
    use rstest::rstest;
    use soro_core::CheckoutMode;
    use soro_git::{
        AllowedHosts, CheckoutSpec, FetchRequest, GitError, fetch_remote,
        gix::{
            self, ObjectId,
            actor::Signature,
            date::Time,
            hash::{self, Kind as HashKind},
            objs::{
                Blob, Commit, Kind as ObjKind, Tag, Tree, WriteTo as _,
                tree::{Entry, EntryKind},
            },
        },
        prepare_checkout,
    };
    use tokio::task::spawn_blocking;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    use crate::common::temp_workspace;

    fn pkt(payload: &[u8]) -> Vec<u8> {
        let len = payload.len() + 4;
        let mut out = format!("{len:04x}").into_bytes();
        out.extend_from_slice(payload);
        out
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn zlib_compress(raw: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).expect("compresses");
        enc.finish().expect("finishes")
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn push_pack_entry_header(out: &mut Vec<u8>, obj_type: u8, mut size: usize) {
        let mut byte = (obj_type << 4) | u8::try_from(size & 0x0f).expect("4 bits");
        size >>= 4;
        if size > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        while size > 0 {
            let mut next = u8::try_from(size & 0x7f).expect("7 bits");
            size >>= 7;
            if size > 0 {
                next |= 0x80;
            }
            out.push(next);
        }
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn finalize_pack(mut body: Vec<u8>) -> Vec<u8> {
        let mut hasher = hash::hasher(HashKind::Sha1);
        hasher.update(&body);
        let digest = hasher.try_finalize().expect("hashes pack");
        body.extend_from_slice(digest.as_bytes());
        body
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn build_tagged_pack() -> (ObjectId, ObjectId, Vec<u8>) {
        let tmp = temp_workspace();
        let repo = gix::init_bare(tmp.path()).expect("init bare");

        let blob_bytes = b"tagged content\n";
        let blob_oid = repo
            .write_object(Blob {
                data: blob_bytes.to_vec(),
            })
            .expect("writes blob")
            .detach();
        let tree = Tree {
            entries: vec![Entry {
                mode: EntryKind::Blob.into(),
                filename: "hello.txt".into(),
                oid: blob_oid,
            }],
        };
        let mut tree_bytes = Vec::new();
        tree.write_to(&mut tree_bytes).expect("encodes tree");
        let tree_oid = repo.write_object(&tree).expect("writes tree").detach();

        let sig = Signature {
            name: "Tester".into(),
            email: "tester@example.test".into(),
            time: Time::new(1_700_000_000, 0),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new().into(),
            author: sig.clone(),
            committer: sig.clone(),
            encoding: None,
            message: "commit\n".into(),
            extra_headers: Vec::new(),
        };
        let mut commit_bytes = Vec::new();
        commit.write_to(&mut commit_bytes).expect("encodes commit");
        let commit_oid = repo.write_object(&commit).expect("writes commit").detach();

        let tag = Tag {
            target: commit_oid,
            target_kind: ObjKind::Commit,
            name: "v1.0.0".into(),
            tagger: Some(sig),
            message: "release v1\n".into(),
            signature: None,
        };
        let mut tag_bytes = Vec::new();
        tag.write_to(&mut tag_bytes).expect("encodes tag");
        let tag_oid = repo.write_object(&tag).expect("writes tag").detach();

        let mut pack = Vec::new();
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2_u32.to_be_bytes());
        pack.extend_from_slice(&4_u32.to_be_bytes());
        push_pack_entry_header(&mut pack, 3, blob_bytes.len());
        pack.extend_from_slice(&zlib_compress(blob_bytes));
        push_pack_entry_header(&mut pack, 2, tree_bytes.len());
        pack.extend_from_slice(&zlib_compress(&tree_bytes));
        push_pack_entry_header(&mut pack, 1, commit_bytes.len());
        pack.extend_from_slice(&zlib_compress(&commit_bytes));
        push_pack_entry_header(&mut pack, 4, tag_bytes.len());
        pack.extend_from_slice(&zlib_compress(&tag_bytes));

        (commit_oid, tag_oid, finalize_pack(pack))
    }

    fn info_refs_body(commit_oid: ObjectId, tag_oid: Option<ObjectId>) -> Vec<u8> {
        let mut info = Vec::new();
        info.extend_from_slice(&pkt(b"# service=git-upload-pack\n"));
        info.extend_from_slice(b"0000");
        info.extend_from_slice(&pkt(format!(
            "{commit_oid} HEAD\0symref=HEAD:refs/heads/main side-band-64k ofs-delta\n"
        )
        .as_bytes()));
        info.extend_from_slice(&pkt(format!("{commit_oid} refs/heads/main\n").as_bytes()));
        if let Some(tag) = tag_oid {
            info.extend_from_slice(&pkt(format!("{tag} refs/tags/v1.0.0\n").as_bytes()));
        }
        info.extend_from_slice(b"0000");
        info
    }

    #[tokio::test]
    async fn smart_http_follows_redirect_unpacks_tags_and_skips_second_fetch() {
        let server = MockServer::start().await;
        let (commit_oid, tag_oid, pack) = build_tagged_pack();

        Mock::given(method("GET"))
            .and(path("/acme/old.git/info/refs"))
            .and(query_param("service", "git-upload-pack"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                "/acme/new.git/info/refs?service=git-upload-pack",
            ))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/acme/new.git/info/refs"))
            .and(query_param("service", "git-upload-pack"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(info_refs_body(commit_oid, Some(tag_oid))),
            )
            .mount(&server)
            .await;

        let mut upload_body = Vec::new();
        upload_body.extend_from_slice(&pkt(b"NAK\n"));
        let mut band1 = vec![1_u8];
        band1.extend_from_slice(&pack);
        upload_body.extend_from_slice(&pkt(&band1));
        upload_body.extend_from_slice(b"0000");

        Mock::given(method("POST"))
            .and(path("/acme/new.git/git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_body))
            .expect(1)
            .mount(&server)
            .await;

        let dir = temp_workspace();
        let clone_dir = dir.path().join("redirected");
        let remote = format!("{}/acme/old.git", server.uri());
        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();

        let (first, second) = spawn_blocking({
            let clone_dir = clone_dir.clone();
            let remote = remote.clone();
            move || {
                let _ = prepare_checkout(
                    &CheckoutSpec::builder()
                        .target_dir(&clone_dir)
                        .remote_url(&remote)
                        .mode(CheckoutMode::Clone)
                        .build(),
                )
                .expect("prepares clone");
                let first = fetch_remote(
                    &FetchRequest::builder()
                        .repo_dir(&clone_dir)
                        .remote_url(&remote)
                        .allowed_hosts(&allowed)
                        .build(),
                )
                .expect("first fetch follows redirect");
                let second = fetch_remote(
                    &FetchRequest::builder()
                        .repo_dir(&clone_dir)
                        .remote_url(&remote)
                        .allowed_hosts(&allowed)
                        .build(),
                )
                .expect("second fetch skips POST when closure present");
                (first, second)
            }
        })
        .await
        .expect("join");

        assert_eq!(first.objects_written, 4);
        assert_eq!(second.objects_written, 0);
    }

    #[rstest]
    #[case::short_pack(b"PACK".to_vec())]
    #[case::bad_magic(vec![b'X'; 32])]
    #[case::bad_version({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&3_u32.to_be_bytes());
        b.extend_from_slice(&0_u32.to_be_bytes());
        finalize_pack(b)
    })]
    #[case::bad_checksum({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&2_u32.to_be_bytes());
        b.extend_from_slice(&0_u32.to_be_bytes());
        b.extend_from_slice(&[0_u8; 20]);
        b
    })]
    #[case::unknown_type({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&2_u32.to_be_bytes());
        b.extend_from_slice(&1_u32.to_be_bytes());
        push_pack_entry_header(&mut b, 5, 0);
        finalize_pack(b)
    })]
    #[case::missing_ref_delta({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&2_u32.to_be_bytes());
        b.extend_from_slice(&1_u32.to_be_bytes());
        push_pack_entry_header(&mut b, 7, 2);
        b.extend_from_slice(&[0xab_u8; 20]);
        b.extend_from_slice(&zlib_compress(&[0, 0]));
        finalize_pack(b)
    })]
    #[case::bad_delta_opcode({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&2_u32.to_be_bytes());
        b.extend_from_slice(&2_u32.to_be_bytes());
        let base_off = b.len();
        push_pack_entry_header(&mut b, 3, 4);
        b.extend_from_slice(&zlib_compress(b"base"));
        let dist = b.len() - base_off;
        let delta = [4_u8, 4, 0x00];
        push_pack_entry_header(&mut b, 6, delta.len());
        b.push(u8::try_from(dist).expect("small dist"));
        b.extend_from_slice(&zlib_compress(&delta));
        finalize_pack(b)
    })]
    #[case::delta_base_mismatch({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&2_u32.to_be_bytes());
        b.extend_from_slice(&2_u32.to_be_bytes());
        let base_off = b.len();
        push_pack_entry_header(&mut b, 3, 4);
        b.extend_from_slice(&zlib_compress(b"base"));
        let dist = b.len() - base_off;
        let delta = [99_u8, 4, 0x04, b'x', b'y', b'z', b'w'];
        push_pack_entry_header(&mut b, 6, delta.len());
        b.push(u8::try_from(dist).expect("small dist"));
        b.extend_from_slice(&zlib_compress(&delta));
        finalize_pack(b)
    })]
    #[case::truncated_zlib({
        let mut b = b"PACK".to_vec();
        b.extend_from_slice(&2_u32.to_be_bytes());
        b.extend_from_slice(&1_u32.to_be_bytes());
        push_pack_entry_header(&mut b, 3, 10);
        b.extend_from_slice(&[0x78, 0x9c, 0x01]);
        finalize_pack(b)
    })]
    #[tokio::test]
    async fn smart_http_rejects_malformed_packs_and_protocol_errors(#[case] bad_pack: Vec<u8>) {
        let server = MockServer::start().await;
        let fake_oid =
            ObjectId::from_hex(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").expect("oid");

        Mock::given(method("GET"))
            .and(path("/acme/bad.git/info/refs"))
            .and(query_param("service", "git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(info_refs_body(fake_oid, None)))
            .mount(&server)
            .await;

        let mut upload_body = Vec::new();
        upload_body.extend_from_slice(&pkt(b"NAK\n"));
        let mut band1 = vec![1_u8];
        band1.extend_from_slice(&bad_pack);
        upload_body.extend_from_slice(&pkt(&band1));
        upload_body.extend_from_slice(b"0000");

        Mock::given(method("POST"))
            .and(path("/acme/bad.git/git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_body))
            .mount(&server)
            .await;

        let dir = temp_workspace();
        let clone_dir = dir.path().join("bad");
        let remote = format!("{}/acme/bad.git", server.uri());
        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();

        let err = spawn_blocking(move || {
            let _ = prepare_checkout(
                &CheckoutSpec::builder()
                    .target_dir(&clone_dir)
                    .remote_url(&remote)
                    .mode(CheckoutMode::Clone)
                    .build(),
            )
            .expect("prepares clone");
            fetch_remote(
                &FetchRequest::builder()
                    .repo_dir(&clone_dir)
                    .remote_url(&remote)
                    .allowed_hosts(&allowed)
                    .build(),
            )
        })
        .await
        .expect("join")
        .expect_err("malformed pack must fail");
        assert!(
            matches!(
                err,
                GitError::Protocol { message: _ } | GitError::Object { oid: _, reason: _ }
            ),
            "expected protocol/object error, got {err:?}"
        );
    }

    #[rstest]
    #[case::err_pkt(200, {
        let mut b = Vec::new();
        b.extend_from_slice(&pkt(b"ERR repository unavailable\n"));
        b.extend_from_slice(b"0000");
        b
    })]
    #[case::sideband_err(200, {
        let mut b = Vec::new();
        b.extend_from_slice(&pkt(b"NAK\n"));
        b.extend_from_slice(&pkt(b"\x03fatal remote sideband error\n"));
        b.extend_from_slice(b"0000");
        b
    })]
    #[case::empty_pack(200, {
        let mut b = Vec::new();
        b.extend_from_slice(&pkt(b"NAK\n"));
        b.extend_from_slice(b"0000");
        b
    })]
    #[case::http_500(500, b"internal error".to_vec())]
    #[tokio::test]
    async fn smart_http_rejects_upload_pack_errors(
        #[case] status: u16,
        #[case] response_body: Vec<u8>,
    ) {
        let server = MockServer::start().await;
        let fake_oid =
            ObjectId::from_hex(b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").expect("oid");

        Mock::given(method("GET"))
            .and(path("/acme/err.git/info/refs"))
            .and(query_param("service", "git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(info_refs_body(fake_oid, None)))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/acme/err.git/git-upload-pack"))
            .respond_with(ResponseTemplate::new(status).set_body_bytes(response_body))
            .mount(&server)
            .await;

        let dir = temp_workspace();
        let clone_dir = dir.path().join("err");
        let remote = format!("{}/acme/err.git", server.uri());
        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();

        let err = spawn_blocking(move || {
            let _ = prepare_checkout(
                &CheckoutSpec::builder()
                    .target_dir(&clone_dir)
                    .remote_url(&remote)
                    .mode(CheckoutMode::Clone)
                    .build(),
            )
            .expect("prepares clone");
            fetch_remote(
                &FetchRequest::builder()
                    .repo_dir(&clone_dir)
                    .remote_url(&remote)
                    .allowed_hosts(&allowed)
                    .build(),
            )
        })
        .await
        .expect("join")
        .expect_err("error response must fail");
        assert!(
            matches!(
                err,
                GitError::Protocol { message: _ }
                    | GitError::HttpStatus {
                        phase: _,
                        status: _,
                        message: _,
                    }
            ),
            "expected protocol or http status error, got {err:?}"
        );
    }
}
