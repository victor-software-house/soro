//! Tests for pure-Rust `fetch_remote`, packfile v2 / delta unpacking,
//! `checkout_worktree_ref`, and remote transport classification.

use std::{fs, path::PathBuf};

use rstest::rstest;
use soro_core::CheckoutMode;
use soro_git::{
    CheckoutSpec, CheckoutTarget, FetchRequest, RemoteTransport, checkout_worktree_ref,
    classify_remote, discover_local_refs, fetch_remote, gix, head_commit_hex, is_worktree_dirty,
    prepare_checkout, ref_exists, remote_host, resolve_remote_default_branch,
};

use crate::common::{create_test_dir, temp_workspace, write_test_file};
#[cfg(unix)]
use crate::common::{make_executable, make_symlink, run_git};

#[rstest]
#[case::https("https://github.com/acme/demo.git", "github.com", RemoteTransport::SmartHttp("https://github.com/acme/demo.git".to_owned()))]
#[case::http_loopback("http://127.0.0.1:8080/acme/demo.git", "127.0.0.1", RemoteTransport::SmartHttp("http://127.0.0.1:8080/acme/demo.git".to_owned()))]
#[case::ipv6_loopback("http://[::1]:8080/acme/demo.git", "[::1]", RemoteTransport::SmartHttp("http://[::1]:8080/acme/demo.git".to_owned()))]
#[case::scp_ssh("git@github.com:acme/demo.git", "github.com", RemoteTransport::Ssh("git@github.com:acme/demo.git".to_owned()))]
#[case::scp_custom("git@git.example.test:team/service.git", "git.example.test", RemoteTransport::Ssh("git@git.example.test:team/service.git".to_owned()))]
#[case::ssh_url("ssh://git@git.example.test:2222/team/service.git", "git.example.test", RemoteTransport::Ssh("ssh://git@git.example.test:2222/team/service.git".to_owned()))]
#[case::file_url(
    "file:///tmp/upstream.git",
    "local",
    RemoteTransport::Local(PathBuf::from("/tmp/upstream.git"))
)]
#[case::local_path(
    "/tmp/upstream.git",
    "local",
    RemoteTransport::Local(PathBuf::from("/tmp/upstream.git"))
)]
fn classifies_remote_transports_and_extracts_hosts(
    #[case] input: &str,
    #[case] expected_host: &str,
    #[case] expected_transport: RemoteTransport,
) {
    assert_eq!(remote_host(input), expected_host, "host extraction");
    assert_eq!(
        classify_remote(input),
        expected_transport,
        "transport classification"
    );
}

#[cfg(unix)]
#[rstest]
fn local_fetch_prunes_stale_branches_and_checkout_materializes_clean_tree() {
    let dir = temp_workspace();
    let upstream = dir.path().join("upstream");
    create_test_dir(&upstream);
    run_git(&upstream, &["init", "-b", "main"]);
    write_test_file(&upstream.join("README.md"), "hello v1\n");
    write_test_file(&upstream.join("nested/old.txt"), "remove me later\n");
    write_test_file(&upstream.join("bin/tool.sh"), "echo ok\n");
    make_executable(&upstream.join("bin/tool.sh"));
    make_symlink("README.md", &upstream.join("README.link"));
    run_git(&upstream, &["add", "."]);
    run_git(&upstream, &["commit", "-m", "initial"]);
    run_git(&upstream, &["tag", "-a", "v1.0.0", "-m", "release v1"]);
    run_git(&upstream, &["checkout", "-b", "ephemeral"]);
    write_test_file(&upstream.join("temp.txt"), "temp\n");
    run_git(&upstream, &["add", "temp.txt"]);
    run_git(&upstream, &["commit", "-m", "ephemeral branch"]);
    run_git(&upstream, &["checkout", "main"]);

    let v1_head = head_commit_hex(&upstream)
        .expect("reads upstream head")
        .expect("upstream has head");

    let clone_dir = dir.path().join("clone");
    let remote_str = upstream.display().to_string();
    let _ = prepare_checkout(
        &CheckoutSpec::builder()
            .target_dir(&clone_dir)
            .remote_url(&remote_str)
            .mode(CheckoutMode::Clone)
            .build(),
    )
    .expect("prepares clone");

    let fetched = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("local fetch succeeds");
    assert_eq!(fetched.snapshot.default_branch.as_deref(), Some("main"));
    assert!(fetched.snapshot.branches.contains_key("ephemeral"));
    assert!(fetched.snapshot.tags.contains_key("v1.0.0"));
    assert!(fetched.objects_written > 0);
    assert_eq!(
        resolve_remote_default_branch(&clone_dir, "origin").expect("reads default branch"),
        Some("main".to_owned())
    );
    assert!(ref_exists(&clone_dir, "refs/remotes/origin/ephemeral").expect("ref exists"));

    let checked = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::DefaultBranch)
        .expect("default branch checkout succeeds");
    assert_eq!(checked.head_oid, v1_head);
    assert_eq!(checked.branch.as_deref(), Some("main"));
    assert_eq!(
        fs::read_to_string(clone_dir.join("README.md")).expect("reads README"),
        "hello v1\n"
    );
    assert!(clone_dir.join("nested/old.txt").is_file());
    assert!(
        fs::symlink_metadata(clone_dir.join("README.link"))
            .expect("reads symlink")
            .file_type()
            .is_symlink()
    );
    assert!(
        !is_worktree_dirty(&clone_dir).expect("dirty check"),
        "freshly materialized checkout is clean"
    );

    // Advance upstream, delete nested/old.txt, drop ephemeral branch.
    fs::remove_file(upstream.join("nested/old.txt")).expect("removes old file");
    write_test_file(&upstream.join("README.md"), "hello v2\n");
    write_test_file(&upstream.join("added.txt"), "brand new\n");
    run_git(&upstream, &["add", "-A"]);
    run_git(&upstream, &["commit", "-m", "second commit"]);
    run_git(&upstream, &["branch", "-D", "ephemeral"]);
    let v2_head = head_commit_hex(&upstream)
        .expect("reads v2 head")
        .expect("has v2 head");

    let refetched = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("re-fetch succeeds");
    assert!(!refetched.snapshot.branches.contains_key("ephemeral"));
    assert!(
        !ref_exists(&clone_dir, "refs/remotes/origin/ephemeral").expect("stale ref pruned"),
        "stale remote tracking branch was pruned"
    );

    let ff = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::DefaultBranch)
        .expect("fast-forward checkout succeeds");
    assert_eq!(ff.head_oid, v2_head);
    assert_eq!(
        fs::read_to_string(clone_dir.join("README.md")).expect("reads updated README"),
        "hello v2\n"
    );
    assert_eq!(
        fs::read_to_string(clone_dir.join("added.txt")).expect("reads added file"),
        "brand new\n"
    );
    assert!(
        !clone_dir.join("nested/old.txt").exists(),
        "stale file removed on checkout"
    );
    assert!(
        !clone_dir.join("nested").exists(),
        "empty parent directory pruned"
    );
    assert!(
        !is_worktree_dirty(&clone_dir).expect("dirty check after ff"),
        "fast-forwarded worktree is clean"
    );

    // Detached tag checkout works too.
    let detached = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Detached("v1.0.0"))
        .expect("detached tag checkout succeeds");
    assert_eq!(detached.head_oid, v1_head);
    assert!(detached.branch.is_none());
    assert_eq!(
        fs::read_to_string(clone_dir.join("README.md")).expect("reads v1 README"),
        "hello v1\n"
    );
    assert!(!is_worktree_dirty(&clone_dir).expect("clean detached worktree"));

    let local_snap = discover_local_refs(&upstream).expect("discovers local refs");
    assert_eq!(local_snap.default_branch.as_deref(), Some("main"));
    assert_eq!(local_snap.branches.get("main"), Some(&v2_head));
}

#[cfg(unix)]
#[rstest]
fn checkout_rejects_non_fast_forward_branch_and_bare_repo() {
    let dir = temp_workspace();
    let upstream = dir.path().join("upstream");
    create_test_dir(&upstream);
    run_git(&upstream, &["init", "-b", "main"]);
    write_test_file(&upstream.join("a.txt"), "base\n");
    run_git(&upstream, &["add", "."]);
    run_git(&upstream, &["commit", "-m", "base"]);

    let clone_dir = dir.path().join("clone");
    let remote_str = upstream.display().to_string();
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
    .expect("fetches base");
    let _ = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::DefaultBranch)
        .expect("checks out base");

    // Create a local commit on clone so main diverges from upstream.
    write_test_file(&clone_dir.join("local.txt"), "local\n");
    run_git(&clone_dir, &["add", "local.txt"]);
    run_git(&clone_dir, &["commit", "-m", "local diverged"]);

    // Create a different commit on upstream main.
    write_test_file(&upstream.join("upstream.txt"), "upstream\n");
    run_git(&upstream, &["add", "upstream.txt"]);
    run_git(&upstream, &["commit", "-m", "upstream diverged"]);

    let _ = fetch_remote(
        &FetchRequest::builder()
            .repo_dir(&clone_dir)
            .remote_url(&remote_str)
            .build(),
    )
    .expect("fetches diverged upstream");
    let err = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Branch("main"))
        .expect_err("non-ff branch update rejected");
    assert_eq!(err.code(), "soro.git.protocol", "non-ff error code");

    let bare_dir = dir.path().join("bare.git");
    let _ = gix::init_bare(&bare_dir).expect("init bare");
    let bare_err = checkout_worktree_ref(&bare_dir, "origin", CheckoutTarget::DefaultBranch)
        .expect_err("bare repo cannot checkout worktree");
    assert_eq!(bare_err.code(), "soro.git.protocol", "bare checkout error");

    // Dirty working tree must be rejected before modifying any file.
    write_test_file(&clone_dir.join("a.txt"), "uncommitted local edit\n");
    let dirty_err = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::Detached("HEAD"))
        .expect_err("dirty checkout must fail without overwriting edits");
    assert_eq!(
        dirty_err.code(),
        "soro.git.dirty_worktree",
        "dirty checkout error code"
    );
    assert_eq!(
        fs::read_to_string(clone_dir.join("a.txt")).expect("reads preserved local edit"),
        "uncommitted local edit\n",
        "dirty edit left intact"
    );
}

#[cfg(feature = "push")]
mod smart_http_fetch {
    use std::{fs, io::Write as _};

    use flate2::{Compression, write::ZlibEncoder};
    use soro_core::CheckoutMode;
    use soro_git::{
        AllowedHosts, CheckoutSpec, CheckoutTarget, FetchRequest, checkout_worktree_ref,
        fetch_remote,
        gix::{
            self, ObjectId,
            actor::Signature,
            date::Time,
            hash::{self, Kind as HashKind},
            objs::{Commit, Tree, WriteTo as _, tree},
        },
        is_worktree_dirty, prepare_checkout,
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
    fn zlib_compress(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).expect("compresses");
        enc.finish().expect("finishes zlib")
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn push_pack_entry_header(out: &mut Vec<u8>, obj_type: u8, mut size: usize) {
        let mut first = (obj_type << 4) | u8::try_from(size & 0x0f).expect("4 bits");
        size >>= 4;
        if size > 0 {
            first |= 0x80;
        }
        out.push(first);
        while size > 0 {
            let mut byte = u8::try_from(size & 0x7f).expect("7 bits");
            size >>= 7;
            if size > 0 {
                byte |= 0x80;
            }
            out.push(byte);
        }
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn push_delta_varint(out: &mut Vec<u8>, mut val: usize) {
        loop {
            let mut byte = u8::try_from(val & 0x7f).expect("7 bits");
            val >>= 7;
            if val > 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn build_copy_and_append_delta(base: &[u8], suffix: &[u8]) -> Vec<u8> {
        let mut delta = Vec::new();
        push_delta_varint(&mut delta, base.len());
        push_delta_varint(&mut delta, base.len() + suffix.len());
        // Copy full base from offset 0 (size byte in bit 4).
        delta.push(0x80 | 0x10);
        delta.push(u8::try_from(base.len()).expect("small test base"));
        // Literal insert suffix.
        delta.push(u8::try_from(suffix.len()).expect("small test suffix"));
        delta.extend_from_slice(suffix);
        delta
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn encode_ofs_distance(mut dist: usize) -> Vec<u8> {
        let mut bytes = vec![u8::try_from(dist & 0x7f).expect("7 bits")];
        dist >>= 7;
        while dist > 0 {
            dist -= 1;
            bytes.push(0x80 | u8::try_from(dist & 0x7f).expect("7 bits"));
            dist >>= 7;
        }
        bytes.reverse();
        bytes
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn build_sample_pack_with_deltas() -> (ObjectId, Vec<u8>) {
        let scratch = temp_workspace();
        let tmp_repo = gix::init_bare(scratch.path().join("builder.git")).expect("init builder");

        let base_bytes = b"hello pure rust git ";
        let ofs_suffix = b"plus ofs-delta\n";
        let ref_suffix = b"plus ref-delta\n";
        let mut ofs_full = base_bytes.to_vec();
        ofs_full.extend_from_slice(ofs_suffix);
        let mut ref_full = base_bytes.to_vec();
        ref_full.extend_from_slice(ref_suffix);

        let base_oid = tmp_repo.write_blob(base_bytes).expect("base blob").detach();
        let ofs_oid = tmp_repo.write_blob(&ofs_full).expect("ofs blob").detach();
        let ref_oid = tmp_repo.write_blob(&ref_full).expect("ref blob").detach();

        let tree_obj = Tree {
            entries: vec![
                tree::Entry {
                    mode: tree::EntryKind::Blob.into(),
                    filename: "base.txt".into(),
                    oid: base_oid,
                },
                tree::Entry {
                    mode: tree::EntryKind::Blob.into(),
                    filename: "ofs.txt".into(),
                    oid: ofs_oid,
                },
                tree::Entry {
                    mode: tree::EntryKind::Blob.into(),
                    filename: "ref.txt".into(),
                    oid: ref_oid,
                },
            ],
        };
        let mut tree_bytes = Vec::new();
        tree_obj.write_to(&mut tree_bytes).expect("serializes tree");
        let tree_oid = tmp_repo
            .write_object(&tree_obj)
            .expect("writes tree")
            .detach();

        let sig = Signature {
            name: "Alice".into(),
            email: "alice@acme.test".into(),
            time: Time::new(1_700_000_000, 0),
        };
        let commit_obj = Commit {
            tree: tree_oid,
            parents: Vec::new().into(),
            author: sig.clone(),
            committer: sig,
            encoding: None,
            message: "delta pack commit".into(),
            extra_headers: Vec::new(),
        };
        let mut commit_bytes = Vec::new();
        commit_obj
            .write_to(&mut commit_bytes)
            .expect("serializes commit");
        let commit_oid = tmp_repo
            .write_object(&commit_obj)
            .expect("writes commit")
            .detach();

        let mut pack = Vec::new();
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2_u32.to_be_bytes());
        pack.extend_from_slice(&5_u32.to_be_bytes());

        // 1. Base blob
        let base_offset = pack.len();
        push_pack_entry_header(&mut pack, 3, base_bytes.len());
        pack.extend_from_slice(&zlib_compress(base_bytes));

        // 2. OFS_DELTA blob referencing base_offset
        let ofs_entry_offset = pack.len();
        let ofs_delta = build_copy_and_append_delta(base_bytes, ofs_suffix);
        push_pack_entry_header(&mut pack, 6, ofs_delta.len());
        pack.extend_from_slice(&encode_ofs_distance(ofs_entry_offset - base_offset));
        pack.extend_from_slice(&zlib_compress(&ofs_delta));

        // 3. REF_DELTA blob referencing base_oid
        let ref_delta = build_copy_and_append_delta(base_bytes, ref_suffix);
        push_pack_entry_header(&mut pack, 7, ref_delta.len());
        pack.extend_from_slice(base_oid.as_bytes());
        pack.extend_from_slice(&zlib_compress(&ref_delta));

        // 4. Tree
        push_pack_entry_header(&mut pack, 2, tree_bytes.len());
        pack.extend_from_slice(&zlib_compress(&tree_bytes));

        // 5. Commit
        push_pack_entry_header(&mut pack, 1, commit_bytes.len());
        pack.extend_from_slice(&zlib_compress(&commit_bytes));

        let mut hasher = hash::hasher(HashKind::Sha1);
        hasher.update(&pack);
        let digest = hasher.try_finalize().expect("hashes pack");
        pack.extend_from_slice(digest.as_bytes());

        (commit_oid, pack)
    }

    #[tokio::test]
    async fn smart_http_fetch_unpacks_deltas_and_materializes_worktree() {
        let server = MockServer::start().await;
        let (commit_oid, pack) = build_sample_pack_with_deltas();

        let mut info_body = Vec::new();
        info_body.extend_from_slice(&pkt(b"# service=git-upload-pack\n"));
        info_body.extend_from_slice(b"0000");
        info_body.extend_from_slice(&pkt(format!(
            "{commit_oid} HEAD\0symref=HEAD:refs/heads/main side-band-64k ofs-delta\n"
        )
        .as_bytes()));
        info_body.extend_from_slice(&pkt(format!("{commit_oid} refs/heads/main\n").as_bytes()));
        info_body.extend_from_slice(b"0000");

        let mut upload_body = Vec::new();
        upload_body.extend_from_slice(&pkt(b"NAK\n"));
        let mut progress = vec![2_u8];
        progress.extend_from_slice(b"Counting objects: 5, done.\n");
        upload_body.extend_from_slice(&pkt(&progress));
        let mut band1 = vec![1_u8];
        band1.extend_from_slice(&pack);
        upload_body.extend_from_slice(&pkt(&band1));
        upload_body.extend_from_slice(b"0000");

        Mock::given(method("GET"))
            .and(path("/acme/delta.git/info/refs"))
            .and(query_param("service", "git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(info_body))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/acme/delta.git/git-upload-pack"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_body))
            .mount(&server)
            .await;

        let dir = temp_workspace();
        let clone_dir = dir.path().join("delta-clone");
        let remote = format!("{}/acme/delta.git", server.uri());
        let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();

        let (fetched, checked) = spawn_blocking({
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
                let fetched = fetch_remote(
                    &FetchRequest::builder()
                        .repo_dir(&clone_dir)
                        .remote_url(&remote)
                        .allowed_hosts(&allowed)
                        .build(),
                )
                .expect("smart http fetch succeeds");
                let checked =
                    checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::DefaultBranch)
                        .expect("checkout after smart http fetch succeeds");
                (fetched, checked)
            }
        })
        .await
        .expect("blocking join");

        assert_eq!(fetched.objects_written, 5, "all 5 pack objects unpacked");
        assert_eq!(checked.head_oid, commit_oid.to_string());
        assert_eq!(
            fs::read_to_string(clone_dir.join("base.txt")).expect("reads base.txt"),
            "hello pure rust git "
        );
        assert_eq!(
            fs::read_to_string(clone_dir.join("ofs.txt")).expect("reads ofs.txt"),
            "hello pure rust git plus ofs-delta\n"
        );
        assert_eq!(
            fs::read_to_string(clone_dir.join("ref.txt")).expect("reads ref.txt"),
            "hello pure rust git plus ref-delta\n"
        );
        assert!(
            !is_worktree_dirty(&clone_dir).expect("dirty check"),
            "smart http checkout is clean"
        );
    }
}
