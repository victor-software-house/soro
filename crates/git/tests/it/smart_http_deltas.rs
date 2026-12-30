//! Smart HTTP delta pack and object closure tests.

use std::{fs, io::Write as _};

use flate2::{Compression, write::ZlibEncoder};
use soro_core::CheckoutMode;
use soro_git::{
    AllowedHosts, CheckoutSpec, CheckoutTarget, FetchRequest, GitError, checkout_worktree_ref,
    fetch_remote,
    gix::{
        self, ObjectId,
        actor::Signature,
        date::Time,
        hash::{self, Kind as HashKind},
        objs::{
            Blob, Commit, Tree, WriteTo as _,
            tree::{Entry, EntryKind},
        },
    },
    prepare_checkout, ref_exists,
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

fn info_refs_body(commit_oid: ObjectId, caps: &str) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(&pkt(b"# service=git-upload-pack\n"));
    info.extend_from_slice(b"0000");
    info.extend_from_slice(&pkt(format!(
        "{commit_oid} HEAD\0symref=HEAD:refs/heads/main {caps}\n"
    )
    .as_bytes()));
    info.extend_from_slice(&pkt(format!("{commit_oid} refs/heads/main\n").as_bytes()));
    info.extend_from_slice(b"0000");
    info
}

fn test_sig() -> Signature {
    Signature {
        name: "Tester".into(),
        email: "tester@example.test".into(),
        time: Time::new(1_700_000_000, 0),
    }
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn encode_commit(
    repo: &gix::Repository,
    tree: ObjectId,
    parents: Vec<ObjectId>,
    msg: &str,
) -> (ObjectId, Vec<u8>) {
    let sig = test_sig();
    let commit = Commit {
        tree,
        parents: parents.into(),
        author: sig.clone(),
        committer: sig,
        encoding: None,
        message: msg.into(),
        extra_headers: Vec::new(),
    };
    let mut bytes = Vec::new();
    commit.write_to(&mut bytes).expect("encodes commit");
    let oid = repo.write_object(&commit).expect("writes commit").detach();
    (oid, bytes)
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn build_delta_pack_and_followup() -> (ObjectId, Vec<u8>, ObjectId, Vec<u8>) {
    let tmp = temp_workspace();
    let repo = gix::init_bare(tmp.path()).expect("init bare");

    let base_bytes = b"hello base world\n";
    let base_oid = repo
        .write_object(Blob {
            data: base_bytes.to_vec(),
        })
        .expect("writes base")
        .detach();
    let ofs_oid = repo
        .write_object(Blob {
            data: b"hello delta world!\n".to_vec(),
        })
        .expect("writes ofs expected")
        .detach();
    let ref_oid = repo
        .write_object(Blob {
            data: b"ref delta: hello base world\n".to_vec(),
        })
        .expect("writes ref expected")
        .detach();

    let tree = Tree {
        entries: vec![
            Entry {
                mode: EntryKind::Blob.into(),
                filename: "ofs.txt".into(),
                oid: ofs_oid,
            },
            Entry {
                mode: EntryKind::Blob.into(),
                filename: "ref.txt".into(),
                oid: ref_oid,
            },
        ],
    };
    let mut tree_bytes = Vec::new();
    tree.write_to(&mut tree_bytes).expect("encodes tree");
    let tree_oid = repo.write_object(&tree).expect("writes tree").detach();

    let (c1_oid, c1_bytes) = encode_commit(&repo, tree_oid, Vec::new(), "delta commit 1\n");
    let (c2_oid, c2_bytes) = encode_commit(&repo, tree_oid, vec![c1_oid], "delta commit 2\n");

    let mut ofs_delta = vec![17_u8, 19, 0x90, 6, 6];
    ofs_delta.extend_from_slice(b"delta ");
    ofs_delta.extend_from_slice(&[0x91, 11, 5, 2, b'!', b'\n']);

    let mut ref_delta = vec![17_u8, 28, 11];
    ref_delta.extend_from_slice(b"ref delta: ");
    ref_delta.extend_from_slice(&[0x90, 17]);

    let mut pack1 = b"PACK".to_vec();
    pack1.extend_from_slice(&2_u32.to_be_bytes());
    pack1.extend_from_slice(&5_u32.to_be_bytes());
    let base_offset = pack1.len();
    push_pack_entry_header(&mut pack1, 3, base_bytes.len());
    pack1.extend_from_slice(&zlib_compress(base_bytes));
    let dist = pack1.len() - base_offset;
    push_pack_entry_header(&mut pack1, 6, ofs_delta.len());
    pack1.push(u8::try_from(dist).expect("small offset"));
    pack1.extend_from_slice(&zlib_compress(&ofs_delta));
    push_pack_entry_header(&mut pack1, 7, ref_delta.len());
    pack1.extend_from_slice(base_oid.as_bytes());
    pack1.extend_from_slice(&zlib_compress(&ref_delta));
    push_pack_entry_header(&mut pack1, 2, tree_bytes.len());
    pack1.extend_from_slice(&zlib_compress(&tree_bytes));
    push_pack_entry_header(&mut pack1, 1, c1_bytes.len());
    pack1.extend_from_slice(&zlib_compress(&c1_bytes));

    let mut pack2 = b"PACK".to_vec();
    pack2.extend_from_slice(&2_u32.to_be_bytes());
    pack2.extend_from_slice(&1_u32.to_be_bytes());
    push_pack_entry_header(&mut pack2, 1, c2_bytes.len());
    pack2.extend_from_slice(&zlib_compress(&c2_bytes));

    (c1_oid, finalize_pack(pack1), c2_oid, finalize_pack(pack2))
}

#[tokio::test]
async fn smart_http_unpacks_ofs_delta_ref_delta_and_sends_haves() {
    let server = MockServer::start().await;
    let (c1_oid, pack1, c2_oid, pack2) = build_delta_pack_and_followup();

    let mut upload1 = pkt(b"NAK\n");
    upload1.extend_from_slice(&pkt(b"\x02counting objects: 5\n"));
    let mut band1 = vec![1_u8];
    band1.extend_from_slice(&pack1);
    upload1.extend_from_slice(&pkt(&band1));
    upload1.extend_from_slice(b"0000");

    Mock::given(method("GET"))
        .and(path("/acme/delta.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(info_refs_body(c1_oid, "side-band ofs-delta")),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme/delta.git/git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload1))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/acme/delta.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(info_refs_body(c2_oid, "side-band-64k ofs-delta")),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme/delta.git/git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(pack2))
        .mount(&server)
        .await;

    let dir = temp_workspace();
    let clone_dir = dir.path().join("delta");
    let remote = format!("{}/acme/delta.git", server.uri());
    let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();

    let (first, second) = spawn_blocking({
        let clone_dir = clone_dir.clone();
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
            .expect("first fetch unpacks ofs and ref deltas");
            let _ = checkout_worktree_ref(&clone_dir, "origin", CheckoutTarget::DefaultBranch)
                .expect("materializes delta files");
            let second = fetch_remote(
                &FetchRequest::builder()
                    .repo_dir(&clone_dir)
                    .remote_url(&remote)
                    .allowed_hosts(&allowed)
                    .build(),
            )
            .expect("second fetch sends haves and parses raw pack");
            (first, second)
        }
    })
    .await
    .expect("join");

    assert_eq!(first.objects_written, 5);
    assert_eq!(second.objects_written, 1);
    assert_eq!(
        fs::read_to_string(clone_dir.join("ofs.txt")).expect("ofs"),
        "hello delta world!\n"
    );
    assert_eq!(
        fs::read_to_string(clone_dir.join("ref.txt")).expect("ref"),
        "ref delta: hello base world\n"
    );
}

#[tokio::test]
async fn smart_http_rejects_incomplete_object_closure_before_updating_refs() {
    let server = MockServer::start().await;
    let tmp = temp_workspace();
    let repo = gix::init_bare(tmp.path()).expect("init bare");
    let missing_tree =
        ObjectId::from_hex(b"cccccccccccccccccccccccccccccccccccccccc").expect("oid");
    let (commit_oid, commit_bytes) =
        encode_commit(&repo, missing_tree, Vec::new(), "dangling commit\n");

    let mut pack = b"PACK".to_vec();
    pack.extend_from_slice(&2_u32.to_be_bytes());
    pack.extend_from_slice(&1_u32.to_be_bytes());
    push_pack_entry_header(&mut pack, 1, commit_bytes.len());
    pack.extend_from_slice(&zlib_compress(&commit_bytes));
    let pack = finalize_pack(pack);

    Mock::given(method("GET"))
        .and(path("/acme/partial.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(info_refs_body(commit_oid, "side-band-64k ofs-delta")),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme/partial.git/git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(pack))
        .mount(&server)
        .await;

    let dir = temp_workspace();
    let clone_dir = dir.path().join("partial");
    let remote = format!("{}/acme/partial.git", server.uri());
    let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();

    let (err, ref_present) = spawn_blocking(move || {
        let _ = prepare_checkout(
            &CheckoutSpec::builder()
                .target_dir(&clone_dir)
                .remote_url(&remote)
                .mode(CheckoutMode::Clone)
                .build(),
        )
        .expect("prepares clone");
        let err = fetch_remote(
            &FetchRequest::builder()
                .repo_dir(&clone_dir)
                .remote_url(&remote)
                .allowed_hosts(&allowed)
                .build(),
        )
        .expect_err("incomplete closure must fail");
        let present = ref_exists(&clone_dir, "refs/remotes/origin/main").expect("ref_exists");
        (err, present)
    })
    .await
    .expect("join");

    assert!(matches!(err, GitError::Object { oid: _, reason: _ }));
    assert!(!ref_present, "refs must not update when closure is missing");
}
