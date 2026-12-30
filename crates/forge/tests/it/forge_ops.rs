//! Tests for GitHub probes, mirrors, rules, and releases.

use std::{io, path::PathBuf};

use rstest::rstest;
use soro_forge::{AuthError, ForgeError, HostError};

#[rstest]
fn forge_error_codes_cover_core_variants() {
    assert_eq!(
        ForgeError::from(AuthError::InvalidHeader).code(),
        "soro.forge.auth",
        "auth code"
    );
    assert_eq!(
        ForgeError::from(HostError::HostNotAllowed {
            host: "evil.test".to_owned()
        })
        .code(),
        "soro.forge.host",
        "host code"
    );
    assert_eq!(
        ForgeError::InvalidSlug {
            slug: "bad".to_owned()
        }
        .code(),
        "soro.forge.invalid_slug",
        "slug code"
    );
    assert_eq!(
        ForgeError::AssetTooLarge {
            asset: "huge.bin".to_owned(),
            size: 100,
            limit: 10,
        }
        .code(),
        "soro.forge.asset_too_large",
        "asset limit code"
    );
    assert_eq!(
        ForgeError::Io {
            path: PathBuf::from("missing"),
            source: io::Error::new(io::ErrorKind::NotFound, "missing"),
        }
        .code(),
        "soro.forge.io",
        "io code"
    );
}

#[cfg(feature = "github")]
mod github_tests {
    use std::{collections::BTreeMap, iter::repeat_n};

    use serde_json::json;
    use soro_core::{
        ActionsChange, ActionsPolicy, GlobMatcher, LockedReleases, LockedRepo, LockedTags,
        MirrorPolicy, MirrorProbe, MirrorVisibility, PlanInput, RepoLockStatus, SyncAction,
        UpstreamProbe, hash_properties, plan_repo_sync,
    };
    use soro_forge::{
        AllowedHosts, DEFAULT_PROBE_CHUNK_SIZE, GitHubClient, GitHubConfig, GitHubProbeTarget,
        MirrorSetupRequest, ReleaseMakeLatest, ReleaseSyncRequest, SourceReleaseAsset,
        TokenResolver, audit_mirror_rulesets, probe_github_batch, provision_mirror, sync_release,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, header_exists, method, path, query_param},
    };

    fn sha(ch: char) -> String {
        repeat_n(ch, 40).collect()
    }

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn test_client(server: &MockServer) -> (GitHubClient, AllowedHosts) {
        let allowed = AllowedHosts::new(["github.com", "127.0.0.1"]).allow_insecure_loopback_http();
        let config = GitHubConfig::builder()
            .host("github.com")
            .api_base_url(server.uri())
            .graphql_url(format!("{}/graphql", server.uri()))
            .allowed_hosts(allowed.clone())
            .token_resolver(TokenResolver::fixed("ghp_synthetic_token"))
            .build();
        let client = GitHubClient::new_with_env_urls(&config, None, None).expect("builds client");
        (client, allowed)
    }

    async fn mount_batched_probe_mocks(server: &MockServer, main_sha: &str, tag_sha: &str) {
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("old-name"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 101,
                        "nameWithOwner": "acme/demo",
                        "defaultBranchRef": { "name": "main" },
                        "branches": {
                            "nodes": [
                                { "name": "main", "target": { "oid": main_sha } },
                                { "name": "feature/skip", "target": { "oid": main_sha } }
                            ],
                            "pageInfo": { "hasNextPage": true, "endCursor": "cursor-page-2" }
                        },
                        "tags": {
                            "nodes": [
                                { "name": "v1.0.0", "target": { "oid": tag_sha } }
                            ],
                            "pageInfo": { "hasNextPage": false, "endCursor": null }
                        },
                        "releases": {
                            "nodes": [
                                {
                                    "tagName": "v1.0.0",
                                    "releaseAssets": {
                                        "nodes": [
                                            { "name": "demo-linux.tar.gz" },
                                            { "name": "demo.debug.sym" }
                                        ]
                                    }
                                }
                            ]
                        }
                    },
                    "r1": null,
                    "r2": null
                },
                "errors": [
                    { "type": "NOT_FOUND", "message": "Could not resolve old-name" }
                ]
            })))
            .mount(server)
            .await;

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("cursor-page-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "repository": {
                        "refs": {
                            "nodes": [
                                { "name": "release/2.0", "target": { "oid": main_sha } }
                            ],
                            "pageInfo": { "hasNextPage": false, "endCursor": null }
                        }
                    }
                }
            })))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/repositories/777"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 777,
                "full_name": "acme/new-name"
            })))
            .mount(server)
            .await;

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("new-name"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 777,
                        "nameWithOwner": "acme/new-name",
                        "defaultBranchRef": { "name": "main" },
                        "branches": { "nodes": [{ "name": "main", "target": { "oid": main_sha } }] },
                        "tags": { "nodes": [] },
                        "releases": { "nodes": [] }
                    }
                }
            })))
            .mount(server)
            .await;

        Mock::given(method("GET"))
            .and(path("/repositories/888"))
            .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
            .mount(server)
            .await;
    }

    fn sample_probe_targets() -> Vec<GitHubProbeTarget> {
        vec![
            GitHubProbeTarget::builder()
                .repo_key("demo".to_owned())
                .owner("acme".to_owned())
                .repo("demo".to_owned())
                .locked_repo_id(101)
                .branch_patterns(vec!["$default".to_owned()])
                .tag_patterns(vec!["**".to_owned()])
                .asset_patterns(vec!["*.tar.gz".to_owned()])
                .build(),
            GitHubProbeTarget::builder()
                .repo_key("renamed".to_owned())
                .owner("acme".to_owned())
                .repo("old-name".to_owned())
                .locked_repo_id(777)
                .branch_patterns(vec!["$default".to_owned()])
                .tag_patterns(vec!["**".to_owned()])
                .asset_patterns(vec!["*".to_owned()])
                .build(),
            GitHubProbeTarget::builder()
                .repo_key("gone".to_owned())
                .owner("acme".to_owned())
                .repo("deleted-repo".to_owned())
                .locked_repo_id(888)
                .branch_patterns(vec!["$default".to_owned()])
                .tag_patterns(vec!["**".to_owned()])
                .asset_patterns(vec!["*".to_owned()])
                .build(),
        ]
    }

    #[tokio::test]
    async fn batched_probe_handles_found_mismatch_rename_and_delete() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server);
        mount_batched_probe_mocks(&server, &sha('a'), &sha('b')).await;
        let targets = sample_probe_targets();

        let probes = probe_github_batch(&client, &targets, DEFAULT_PROBE_CHUNK_SIZE)
            .await
            .expect("batch probe succeeds");

        match &probes["demo"] {
            UpstreamProbe::Found {
                repo_id,
                branches,
                all_branches,
                releases,
                canonical_url: _,
                default_branch: _,
                tags: _,
                all_tags: _,
            } => {
                assert_eq!(*repo_id, Some(101), "matched demo repo_id");
                assert_eq!(branches.len(), 1, "only $default matched");
                assert_eq!(
                    all_branches.len(),
                    3,
                    "paginated all_branches includes page 2 branch"
                );
                assert!(
                    all_branches.contains("release/2.0"),
                    "second page branch collected"
                );
                assert_eq!(releases["v1.0.0"].len(), 1, "filtered release assets");
            }
            UpstreamProbe::Deleted { url: _ } => panic!("demo should be found"),
        }

        let locked_old = LockedRepo {
            repo_id: Some(777),
            upstream: "https://github.com/acme/old-name.git".to_owned(),
            default_branch: Some("main".to_owned()),
            checkout_rev: None,
            branches: BTreeMap::new(),
            tags: LockedTags::default(),
            releases: LockedReleases::default(),
            provisioned: None,
            status: RepoLockStatus::Active,
        };
        let hash = hash_properties(&BTreeMap::from([("mirror".to_owned(), "true".to_owned())]));
        let rename_plan = plan_repo_sync(
            &PlanInput::builder()
                .repo_key("renamed")
                .mirror_repo("acme-mirrors/renamed")
                .desired_actions(ActionsPolicy::Disabled)
                .desired_properties_hash(&hash)
                .policy(MirrorPolicy::default())
                .archive_stamp("20261229-000000")
                .locked(&locked_old)
                .upstream(&probes["renamed"])
                .mirror(&MirrorProbe::Missing)
                .build(),
            |_, _| true,
        );
        assert!(
            matches!(
                rename_plan.actions.first(),
                Some(SyncAction::FollowRename {
                    repo_id: 777,
                    old_url: _,
                    new_url
                }) if new_url == "https://github.com/acme/new-name.git"
            ),
            "followed rename via /repositories/777"
        );

        assert!(
            matches!(probes["gone"], UpstreamProbe::Deleted { url: _ }),
            "404 on /repositories/888 yields Deleted"
        );
    }

    #[tokio::test]
    async fn provisions_private_mirror_checks_rulesets_and_syncs_filtered_releases() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server);

        Mock::given(method("POST"))
            .and(path("/orgs/acme-mirrors/repos"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": 500,
                "name": "demo",
                "full_name": "acme-mirrors/demo",
                "private": true
            })))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/repos/acme-mirrors/demo/actions/permissions"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/repos/acme-mirrors/demo/properties/values"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "property_name": "mirror", "value": "false" },
                { "property_name": "org_managed_flag", "value": "keep-me" }
            ])))
            .mount(&server)
            .await;

        Mock::given(method("PATCH"))
            .and(path("/repos/acme-mirrors/demo/properties/values"))
            .and(body_string_contains(r#""property_name":"mirror""#))
            .and(body_string_contains(r#""value":"true""#))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/repos/acme-mirrors/demo/rulesets"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                { "id": 1, "name": "protect-main", "enforcement": "active" },
                { "id": 2, "name": "disabled-rule", "enforcement": "disabled" }
            ])))
            .mount(&server)
            .await;

        let props = BTreeMap::from([("mirror".to_owned(), "true".to_owned())]);
        let outcome = provision_mirror(
            &client,
            &MirrorSetupRequest::builder()
                .org("acme-mirrors")
                .repo("demo")
                .visibility(MirrorVisibility::Private)
                .create_repo()
                .actions_change(ActionsChange::Disable)
                .custom_properties(&props)
                .patch_properties()
                .build(),
        )
        .await
        .expect("provision succeeds");
        assert!(outcome.created_repo, "repo created");
        assert_eq!(
            outcome.actions_updated,
            Some(ActionsChange::Disable),
            "actions disabled"
        );
        assert!(outcome.properties_patched, "custom properties patched");

        let rules = audit_mirror_rulesets(&client, "acme-mirrors", "demo")
            .await
            .expect("rulesets fetched");
        assert_eq!(rules.total_rulesets, 2, "two rulesets total");
        assert_eq!(
            rules.active_names,
            vec!["protect-main".to_owned()],
            "one active ruleset"
        );
    }

    #[tokio::test]
    async fn syncs_filtered_releases_and_aborts_streaming_overflow() {
        let server = MockServer::start().await;
        let (client, allowed) = test_client(&server);

        Mock::given(method("POST"))
            .and(path("/repos/acme-mirrors/demo/releases"))
            .and(body_string_contains(r#""prerelease":true"#))
            .and(body_string_contains(r#""make_latest":"false""#))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": 9001,
                "tag_name": "v1.0.0",
                "upload_url": format!("{}/uploads/repos/acme-mirrors/demo/releases/9001/assets{{?name,label}}", server.uri())
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/downloads/demo.tar.gz"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/cdn/demo.tar.gz"))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/cdn/demo.tar.gz"))
            .and(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(500).set_body_string("token leaked"))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/cdn/demo.tar.gz"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"tarball-bytes".to_vec()))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path(
                "/uploads/repos/acme-mirrors/demo/releases/9001/assets",
            ))
            .and(query_param("name", "demo.tar.gz"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": 33,
                "name": "demo.tar.gz"
            })))
            .mount(&server)
            .await;

        let matcher = GlobMatcher::compile(["*.tar.gz"], None).expect("compiles asset matcher");
        let assets = vec![
            SourceReleaseAsset {
                name: "demo.tar.gz".to_owned(),
                size_bytes: 13,
                download_url: format!("{}/downloads/demo.tar.gz", server.uri()),
            },
            SourceReleaseAsset {
                name: "huge.tar.gz".to_owned(),
                size_bytes: 5000,
                download_url: format!("{}/downloads/huge.tar.gz", server.uri()),
            },
            SourceReleaseAsset {
                name: "notes.txt".to_owned(),
                size_bytes: 10,
                download_url: format!("{}/downloads/notes.txt", server.uri()),
            },
        ];

        let rel_outcome = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme-mirrors")
                .repo("demo")
                .tag("v1.0.0")
                .name("Release 1.0.0")
                .prerelease()
                .make_latest(ReleaseMakeLatest::False)
                .create_release()
                .allowed_hosts(&allowed)
                .assets(&assets)
                .asset_matcher(&matcher)
                .max_asset_bytes(1024)
                .max_parallel(2)
                .build(),
        )
        .await
        .expect("release sync succeeds");

        assert_eq!(rel_outcome.release_id, 9001, "release id preserved");
        assert!(rel_outcome.created_release, "release created");
        assert_eq!(
            rel_outcome.uploaded_assets,
            vec!["demo.tar.gz".to_owned()],
            "matched asset uploaded"
        );
        assert_eq!(
            rel_outcome.skipped_oversize,
            vec!["huge.tar.gz".to_owned()],
            "oversize asset skipped"
        );
    }

    #[tokio::test]
    async fn sync_release_aborts_when_stream_exceeds_size_cap() {
        let server = MockServer::start().await;
        let (client, allowed) = test_client(&server);
        let matcher = GlobMatcher::compile(["*.tar.gz"], None).expect("compiles asset matcher");

        Mock::given(method("GET"))
            .and(path("/downloads/stream-overflow.tar.gz"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 2048]))
            .mount(&server)
            .await;

        let spoofed = vec![SourceReleaseAsset {
            name: "stream-overflow.tar.gz".to_owned(),
            size_bytes: 16,
            download_url: format!("{}/downloads/stream-overflow.tar.gz", server.uri()),
        }];
        let overflow_err = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme-mirrors")
                .repo("demo")
                .tag("v1.0.0")
                .existing_release_id(9001)
                .allowed_hosts(&allowed)
                .assets(&spoofed)
                .asset_matcher(&matcher)
                .max_asset_bytes(1024)
                .build(),
        )
        .await
        .expect_err("oversized stream must abort");
        assert_eq!(
            overflow_err.code(),
            "soro.forge.asset_too_large",
            "streaming cap returns asset_too_large"
        );
    }

    #[tokio::test]
    async fn omitted_graphql_alias_returns_decode_error() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server);

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {}
            })))
            .mount(&server)
            .await;

        let target = GitHubProbeTarget::builder()
            .repo_key("missing".to_owned())
            .owner("acme".to_owned())
            .repo("missing".to_owned())
            .branch_patterns(vec!["$default".to_owned()])
            .tag_patterns(vec!["**".to_owned()])
            .asset_patterns(vec!["*".to_owned()])
            .build();
        let err = probe_github_batch(&client, &[target], DEFAULT_PROBE_CHUNK_SIZE)
            .await
            .expect_err("omitted alias must fail");
        assert_eq!(err.code(), "soro.forge.github", "omitted alias code");
    }

    #[tokio::test]
    async fn graphql_errors_and_pagination_decode_failures_surface() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server);

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("rate-limited"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {},
                "errors": [
                    { "type": "NOT_FOUND", "message": "ignored" },
                    { "type": "RATE_LIMITED", "message": "secondary limit" }
                ]
            })))
            .mount(&server)
            .await;

        let target = GitHubProbeTarget::builder()
            .repo_key("rate-limited".to_owned())
            .owner("acme".to_owned())
            .repo("rate-limited".to_owned())
            .branch_patterns(vec!["$default".to_owned()])
            .tag_patterns(vec!["**".to_owned()])
            .asset_patterns(vec!["*".to_owned()])
            .build();
        let rl_err = probe_github_batch(&client, &[target], DEFAULT_PROBE_CHUNK_SIZE)
            .await
            .expect_err("rate limit error must fail");
        assert_eq!(rl_err.code(), "soro.forge.github", "rate limit error code");

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("missing-cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 77,
                        "nameWithOwner": "acme/missing-cursor",
                        "url": "https://github.com/acme/missing-cursor",
                        "isArchived": false,
                        "defaultBranchRef": { "name": "main" },
                        "branches": {
                            "nodes": [],
                            "pageInfo": { "hasNextPage": true, "endCursor": null }
                        }
                    }
                }
            })))
            .mount(&server)
            .await;

        let bad_cursor = GitHubProbeTarget::builder()
            .repo_key("missing-cursor".to_owned())
            .owner("acme".to_owned())
            .repo("missing-cursor".to_owned())
            .branch_patterns(vec!["*".to_owned()])
            .tag_patterns(vec![])
            .asset_patterns(vec![])
            .build();
        let cursor_err = probe_github_batch(&client, &[bad_cursor], DEFAULT_PROBE_CHUNK_SIZE)
            .await
            .expect_err("missing endCursor must fail");
        assert_eq!(cursor_err.code(), "soro.forge.github", "cursor error code");
    }

    #[tokio::test]
    async fn graphql_asset_pagination_omitted_connection_fails() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server);

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("bad-assets"))
            .and(body_string_contains("releases("))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 88,
                        "nameWithOwner": "acme/bad-assets",
                        "url": "https://github.com/acme/bad-assets",
                        "isArchived": false,
                        "defaultBranchRef": { "name": "main" },
                        "branches": { "nodes": [], "pageInfo": { "hasNextPage": false } },
                        "releases": {
                            "nodes": [{
                                "tagName": "v1.0.0",
                                "isDraft": false,
                                "isPrerelease": false,
                                "releaseAssets": {
                                    "nodes": [],
                                    "pageInfo": { "hasNextPage": true, "endCursor": "c1" }
                                }
                            }]
                        }
                    }
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("releaseAssets(first: 100, after:"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": { "repository": { "release": {} } }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let bad_assets = GitHubProbeTarget::builder()
            .repo_key("bad-assets".to_owned())
            .owner("acme".to_owned())
            .repo("bad-assets".to_owned())
            .branch_patterns(vec!["$default".to_owned()])
            .tag_patterns(vec![])
            .asset_patterns(vec!["*".to_owned()])
            .build();
        let assets_err = probe_github_batch(&client, &[bad_assets], DEFAULT_PROBE_CHUNK_SIZE)
            .await
            .expect_err("omitted releaseAssets must fail");
        assert_eq!(assets_err.code(), "soro.forge.github", "assets error code");
    }

    #[tokio::test]
    async fn release_sync_handles_create_and_download_errors() {
        let server = MockServer::start().await;
        let (client, allowed) = test_client(&server);
        let matcher = GlobMatcher::compile(["*.tar.gz"], None).expect("compiles matcher");

        Mock::given(method("POST"))
            .and(path("/repos/acme-mirrors/fail-create/releases"))
            .respond_with(ResponseTemplate::new(422).set_body_string("already exists"))
            .mount(&server)
            .await;

        let create_err = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme-mirrors")
                .repo("fail-create")
                .tag("v1.0.0")
                .create_release()
                .allowed_hosts(&allowed)
                .assets(&[])
                .asset_matcher(&matcher)
                .build(),
        )
        .await
        .expect_err("422 release create fails");
        assert_eq!(create_err.code(), "soro.forge.github", "create error code");

        Mock::given(method("POST"))
            .and(path("/repos/acme-mirrors/no-id/releases"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "tag_name": "v1.0.0"
            })))
            .mount(&server)
            .await;

        let no_id_err = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme-mirrors")
                .repo("no-id")
                .tag("v1.0.0")
                .create_release()
                .allowed_hosts(&allowed)
                .assets(&[])
                .asset_matcher(&matcher)
                .build(),
        )
        .await
        .expect_err("missing release id fails");
        assert_eq!(no_id_err.code(), "soro.forge.github", "missing id code");

        Mock::given(method("GET"))
            .and(path("/downloads/broken.tar.gz"))
            .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
            .mount(&server)
            .await;

        let broken_assets = vec![SourceReleaseAsset {
            name: "broken.tar.gz".to_owned(),
            size_bytes: 12,
            download_url: format!("{}/downloads/broken.tar.gz", server.uri()),
        }];
        let dl_err = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme-mirrors")
                .repo("demo")
                .tag("v1.0.0")
                .existing_release_id(9001)
                .uploads_base_url(server.uri().as_str())
                .allowed_hosts(&allowed)
                .assets(&broken_assets)
                .asset_matcher(&matcher)
                .build(),
        )
        .await
        .expect_err("502 asset download fails");
        assert_eq!(dl_err.code(), "soro.forge.github", "download error code");
    }
}
