//! End-to-end wiremock tests for `sync_mirrors` and `lock_catalog_live`.

#![cfg(all(feature = "git", feature = "forge", feature = "tasks"))]

use std::{collections::BTreeMap, io::Write as _};

use flate2::{Compression, write::ZlibEncoder};
use serde_json::json;
use soro_core::{
    CatalogLock, LOCK_SCHEMA_VERSION, LockRefsMode, LockedReleases, LockedRepo, LockedTags,
    ReconcileMode, RepoLockStatus, load_catalog,
};
use soro_sdk::{
    LockWriteMode, MirrorSyncOptions, SdkError,
    forge::{AllowedHosts, GitHubClient, GitHubConfig, Token},
    git::{
        HttpAuth,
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
    },
    lock_catalog_live, lockfile_path, read_lockfile, sync_mirrors, write_lockfile_atomic,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path, query_param},
};

use crate::common::{stage_mirror_catalog, temp_workspace};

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
fn build_single_commit_pack(file_content: &[u8], msg: &str) -> (ObjectId, Vec<u8>) {
    let tmp = temp_workspace();
    let repo = gix::init_bare(tmp.path()).expect("init bare");
    let blob_oid = repo
        .write_object(Blob {
            data: file_content.to_vec(),
        })
        .expect("blob")
        .detach();
    let tree = Tree {
        entries: vec![Entry {
            mode: EntryKind::Blob.into(),
            filename: "README.md".into(),
            oid: blob_oid,
        }],
    };
    let mut tree_bytes = Vec::new();
    tree.write_to(&mut tree_bytes).expect("tree bytes");
    let tree_oid = repo.write_object(&tree).expect("tree").detach();

    let sig = Signature {
        name: "Tester".into(),
        email: "tester@example.test".into(),
        time: Time::new(1_700_000_000, 0),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: Vec::new().into(),
        author: sig.clone(),
        committer: sig,
        encoding: None,
        message: msg.into(),
        extra_headers: Vec::new(),
    };
    let mut commit_bytes = Vec::new();
    commit.write_to(&mut commit_bytes).expect("commit bytes");
    let commit_oid = repo.write_object(&commit).expect("commit").detach();

    let mut pack = Vec::new();
    pack.extend_from_slice(b"PACK");
    pack.extend_from_slice(&2_u32.to_be_bytes());
    pack.extend_from_slice(&3_u32.to_be_bytes());
    push_pack_entry_header(&mut pack, 3, file_content.len());
    pack.extend_from_slice(&zlib_compress(file_content));
    push_pack_entry_header(&mut pack, 2, tree_bytes.len());
    pack.extend_from_slice(&zlib_compress(&tree_bytes));
    push_pack_entry_header(&mut pack, 1, commit_bytes.len());
    pack.extend_from_slice(&zlib_compress(&commit_bytes));
    let mut hasher = hash::hasher(HashKind::Sha1);
    hasher.update(&pack);
    let digest = hasher.try_finalize().expect("hash");
    pack.extend_from_slice(digest.as_bytes());
    (commit_oid, pack)
}

fn upload_info_body(commit_oid: ObjectId) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(&pkt(b"# service=git-upload-pack\n"));
    info.extend_from_slice(b"0000");
    info.extend_from_slice(&pkt(format!(
        "{commit_oid} HEAD\0symref=HEAD:refs/heads/main side-band-64k ofs-delta\n"
    )
    .as_bytes()));
    info.extend_from_slice(&pkt(format!("{commit_oid} refs/heads/main\n").as_bytes()));
    info.extend_from_slice(b"0000");
    info
}

fn upload_pack_body(pack: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&pkt(b"NAK\n"));
    let mut band1 = vec![1_u8];
    band1.extend_from_slice(pack);
    body.extend_from_slice(&pkt(&band1));
    body.extend_from_slice(b"0000");
    body
}

fn receive_info_body(existing_main: Option<ObjectId>) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(&pkt(b"# service=git-receive-pack\n"));
    info.extend_from_slice(b"0000");
    if let Some(oid) = existing_main {
        info.extend_from_slice(&pkt(
            format!("{oid} refs/heads/main\0report-status\n").as_bytes()
        ));
    } else {
        let zero = "0".repeat(40);
        info.extend_from_slice(&pkt(
            format!("{zero} capabilities^{{}}\0report-status\n").as_bytes()
        ));
    }
    info.extend_from_slice(b"0000");
    info
}

fn receive_ok_body(ref_name: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&pkt(b"unpack ok\n"));
    body.extend_from_slice(&pkt(format!("ok {ref_name}\n").as_bytes()));
    body.extend_from_slice(b"0000");
    body
}

#[expect(clippy::expect_used, reason = "integration test helper")]
fn test_client(server: &MockServer) -> (GitHubClient, AllowedHosts, HttpAuth) {
    let allowed = AllowedHosts::new(["127.0.0.1"]).allow_insecure_loopback_http();
    let cfg = GitHubConfig::enterprise(
        "127.0.0.1",
        server.uri(),
        format!("{}/graphql", server.uri()),
        Token::new("ghp_test_mirror_token"),
    )
    .with_allowed_hosts(allowed.clone());
    let client = GitHubClient::new(cfg).expect("builds client");
    let auth = HttpAuth::basic("x-access-token", "ghp_test_mirror_token");
    (client, allowed, auth)
}

#[tokio::test]
async fn mirror_sync_provisions_pushes_copies_release_and_skips_unchanged_until_reconcile() {
    let server = MockServer::start().await;
    let (client, allowed, auth) = test_client(&server);
    let (commit_oid, pack) = build_single_commit_pack(b"hello mirror\n", "init\n");
    let sha = commit_oid.to_string();

    let (_dir, catalog_path) = stage_mirror_catalog(&[
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: remote",
        "mirror:",
        "  org: acme-mirrors",
        "  name_pattern: 'm-{name}'",
        "  visibility: private",
        "  actions: disabled",
        "  branches: ['*']",
        "  tags: ['*']",
        "  releases:",
        "    enabled: true",
        "    assets: ['*.tar.gz']",
        "repos:",
        "  demo:",
        "    upstream: https://github.com/acme/demo.git",
    ]);
    let catalog = load_catalog(&catalog_path).expect("loads catalog");

    // 1. Upstream GraphQL probe
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("acme"))
        .and(body_string_contains("demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "r0": {
                    "databaseId": 4242,
                    "nameWithOwner": "acme/demo",
                    "defaultBranchRef": { "name": "main" },
                    "branches": {
                        "nodes": [{ "name": "main", "target": { "oid": sha } }],
                        "pageInfo": { "hasNextPage": false, "endCursor": null }
                    },
                    "tags": {
                        "nodes": [],
                        "pageInfo": { "hasNextPage": false, "endCursor": null }
                    },
                    "releases": {
                        "nodes": [{
                            "tagName": "v1.0.0",
                            "releaseAssets": {
                                "nodes": [
                                    { "name": "demo.tar.gz" },
                                    { "name": "demo.sig" }
                                ],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            }
                        }]
                    }
                }
            }
        })))
        .mount(&server)
        .await;

    // 2. Mirror GraphQL probe (missing on first run)
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("acme-mirrors"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "r0": null },
            "errors": [{ "type": "NOT_FOUND", "message": "not found" }]
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // 3. Provisioning mocks: create repo -> disable Actions -> patch managed
    //    custom property -> audit rulesets
    Mock::given(method("POST"))
        .and(path("/orgs/acme-mirrors/repos"))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({ "id": 9001, "name": "m-demo" })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/repos/acme-mirrors/m-demo/actions/permissions"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-mirrors/m-demo/properties/values"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "property_name": "mirror", "value": "false" },
            { "property_name": "org_keep", "value": "retained" }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/repos/acme-mirrors/m-demo/properties/values"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-mirrors/m-demo/rulesets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "name": "protect-main", "enforcement": "active" }
        ])))
        .mount(&server)
        .await;

    // 4. Smart HTTP upstream fetch + mirror push
    Mock::given(method("GET"))
        .and(path("/acme/demo.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_info_body(commit_oid)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme/demo.git/git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_pack_body(&pack)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/acme-mirrors/m-demo.git/info/refs"))
        .and(query_param("service", "git-receive-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(receive_info_body(None)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme-mirrors/m-demo.git/git-receive-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(receive_ok_body("refs/heads/main")))
        .expect(1)
        .mount(&server)
        .await;

    // 5. Release copy mocks
    let asset_url = format!("{}/downloads/demo.tar.gz", server.uri());
    Mock::given(method("GET"))
        .and(path("/repos/acme/demo/releases/tags/v1.0.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 77,
            "tag_name": "v1.0.0",
            "name": "Release 1.0",
            "body": "notes",
            "prerelease": false,
            "assets": [
                { "name": "demo.tar.gz", "size": 10, "browser_download_url": asset_url },
                { "name": "demo.sig", "size": 4, "browser_download_url": format!("{}/downloads/demo.sig", server.uri()) }
            ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/downloads/demo.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"tar-bytes!"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme-mirrors/m-demo/releases"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 88,
            "upload_url": format!("{}/repos/acme-mirrors/m-demo/releases/88/assets{{?name,label}}", server.uri())
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/repos/acme-mirrors/m-demo/releases/88/assets"))
        .and(query_param("name", "demo.tar.gz"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 1 })))
        .expect(1)
        .mount(&server)
        .await;

    let opts = MirrorSyncOptions::builder()
        .github_client(&client)
        .git_auth(&auth)
        .git_base_url(server.uri().as_str())
        .uploads_base_url(server.uri().as_str())
        .allowed_hosts(&allowed)
        .archive_stamp("20261230-120000")
        .build();
    let report = sync_mirrors(&catalog, &opts)
        .await
        .expect("first mirror sync");
    assert!(report.lock_updated);
    assert_eq!(report.repos.len(), 1);
    assert!(report.repos[0].provisioned);
    assert_eq!(report.repos[0].refs_pushed, 1);
    assert_eq!(report.repos[0].releases_synced, 1);
    assert_eq!(
        report.repos[0].active_rulesets,
        vec!["protect-main".to_owned()]
    );

    let locked = read_lockfile(&lockfile_path(&catalog.root_dir))
        .expect("reads lock")
        .expect("lock written");
    let demo_lock = &locked.repos["demo"];
    assert_eq!(demo_lock.repo_id, Some(4242));
    assert_eq!(
        demo_lock.branches.get("main").map(String::as_str),
        Some(sha.as_str())
    );
    assert!(
        demo_lock
            .provisioned
            .as_ref()
            .is_some_and(|p| p.actions_disabled)
    );

    // Second run: mirror is now present and matches upstream with zero writes.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("acme-mirrors"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "r0": {
                    "databaseId": 9001,
                    "nameWithOwner": "acme-mirrors/m-demo",
                    "defaultBranchRef": { "name": "main" },
                    "branches": {
                        "nodes": [{ "name": "main", "target": { "oid": sha } }],
                        "pageInfo": { "hasNextPage": false, "endCursor": null }
                    },
                    "tags": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                    "releases": {
                        "nodes": [{
                            "tagName": "v1.0.0",
                            "releaseAssets": {
                                "nodes": [{ "name": "demo.tar.gz" }],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            }
                        }]
                    }
                }
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/acme-mirrors/m-demo.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_info_body(commit_oid)))
        .mount(&server)
        .await;

    let second = sync_mirrors(&catalog, &opts)
        .await
        .expect("second no-op sync");
    assert!(!second.repos[0].provisioned);
    assert_eq!(second.repos[0].refs_pushed, 0);

    // Third run with --reconcile inspects Actions & rulesets even when already
    // provisioned.
    Mock::given(method("GET"))
        .and(path("/repos/acme-mirrors/m-demo/actions/permissions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "enabled": false })))
        .expect(1)
        .mount(&server)
        .await;
    let reconcile_opts = MirrorSyncOptions::builder()
        .reconcile(ReconcileMode::ForceReconcile)
        .github_client(&client)
        .git_auth(&auth)
        .git_base_url(server.uri().as_str())
        .uploads_base_url(server.uri().as_str())
        .allowed_hosts(&allowed)
        .build();
    let reconciled = sync_mirrors(&catalog, &reconcile_opts)
        .await
        .expect("reconcile sync");
    assert_eq!(
        reconciled.repos[0].active_rulesets,
        vec!["protect-main".to_owned()]
    );

    // Live lockfile update in full mode succeeds cleanly.
    let live_lock = lock_catalog_live(
        &catalog,
        Some(LockRefsMode::Full),
        LockWriteMode::Write,
        &opts,
    )
    .await
    .expect("live lock");
    assert_eq!(live_lock.repo_count, 1);
    assert_eq!(live_lock.refs_mode, LockRefsMode::Full);
}

#[tokio::test]
async fn mirror_sync_archives_divergence_and_pauses_deleted_upstream() {
    let server = MockServer::start().await;
    let (client, allowed, auth) = test_client(&server);
    let (up_oid, up_pack) = build_single_commit_pack(b"upstream\n", "upstream commit\n");
    let (mir_oid, mir_pack) = build_single_commit_pack(b"mirror\n", "mirror commit\n");
    let up_sha = up_oid.to_string();
    let mir_sha = mir_oid.to_string();

    let (_dir, catalog_path) = stage_mirror_catalog(&[
        "schema: 1",
        "catalog:",
        "  dir: repos",
        "  checkout: remote",
        "mirror:",
        "  org: acme-mirrors",
        "  name_pattern: 'm-{name}'",
        "  branches: ['*']",
        "repos:",
        "  diverged:",
        "    upstream: https://github.com/acme/diverged.git",
        "  gone:",
        "    upstream: https://github.com/acme/gone.git",
    ]);
    let catalog = load_catalog(&catalog_path).expect("loads catalog");
    let initial_lock = CatalogLock {
        schema: LOCK_SCHEMA_VERSION,
        repos: BTreeMap::from([(
            "gone".to_owned(),
            LockedRepo {
                repo_id: Some(99),
                upstream: "https://github.com/acme/gone.git".to_owned(),
                default_branch: Some("main".to_owned()),
                checkout_rev: None,
                branches: BTreeMap::new(),
                tags: LockedTags::default(),
                releases: LockedReleases::default(),
                provisioned: None,
                status: RepoLockStatus::Active,
            },
        )]),
    };
    let _ = write_lockfile_atomic(&lockfile_path(&catalog.root_dir), &initial_lock)
        .expect("seeds lock");

    // Batch probe for both upstreams: `diverged` found, `gone` null -> 404 by
    // ID.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("diverged"))
        .and(body_string_contains("gone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "r0": {
                    "databaseId": 500,
                    "nameWithOwner": "acme/diverged",
                    "defaultBranchRef": { "name": "main" },
                    "branches": {
                        "nodes": [{ "name": "main", "target": { "oid": up_sha } }],
                        "pageInfo": { "hasNextPage": false, "endCursor": null }
                    },
                    "tags": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                    "releases": { "nodes": [] }
                },
                "r1": null
            },
            "errors": [{ "type": "NOT_FOUND", "message": "gone" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repositories/99"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    // Batch probe for both mirrors: `m-diverged` has unrelated `mir_sha`.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("acme-mirrors"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "r0": {
                    "databaseId": 501,
                    "nameWithOwner": "acme-mirrors/m-diverged",
                    "defaultBranchRef": { "name": "main" },
                    "branches": {
                        "nodes": [{ "name": "main", "target": { "oid": mir_sha } }],
                        "pageInfo": { "hasNextPage": false, "endCursor": null }
                    },
                    "tags": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                    "releases": { "nodes": [] }
                },
                "r1": null
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-mirrors/m-diverged/actions/permissions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "enabled": false })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-mirrors/m-diverged/properties/values"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "property_name": "mirror", "value": "true" }
        ])))
        .mount(&server)
        .await;

    // Smart HTTP upstream & mirror fetches + archive push
    Mock::given(method("GET"))
        .and(path("/acme/diverged.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_info_body(up_oid)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme/diverged.git/git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_pack_body(&up_pack)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/acme-mirrors/m-diverged.git/info/refs"))
        .and(query_param("service", "git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_info_body(mir_oid)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme-mirrors/m-diverged.git/git-upload-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(upload_pack_body(&mir_pack)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/acme-mirrors/m-diverged.git/info/refs"))
        .and(query_param("service", "git-receive-pack"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(receive_info_body(Some(mir_oid))))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/acme-mirrors/m-diverged.git/git-receive-pack"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(receive_ok_body("refs/heads/diverged/main/20261230-120000")),
        )
        .expect(1)
        .mount(&server)
        .await;

    let opts = MirrorSyncOptions::builder()
        .github_client(&client)
        .git_auth(&auth)
        .git_base_url(server.uri().as_str())
        .allowed_hosts(&allowed)
        .archive_stamp("20261230-120000")
        .build();
    let err = sync_mirrors(&catalog, &opts)
        .await
        .expect_err("divergence must fail non-zero after archiving");
    assert!(
        matches!(err, SdkError::SyncPartialFailure { failures: _ }),
        "expected SyncPartialFailure, got {err:?}"
    );

    let updated = read_lockfile(&lockfile_path(&catalog.root_dir))
        .expect("reads lock")
        .expect("lock persisted");
    assert_eq!(updated.repos["diverged"].status, RepoLockStatus::Diverged);
    assert_eq!(
        updated.repos["gone"].status,
        RepoLockStatus::UpstreamDeleted
    );
}
