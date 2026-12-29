//! Edge tests for GraphQL pages, errors, and release sync.

#[cfg(feature = "github")]
mod github_edge_cases {
    use std::collections::BTreeMap;

    use serde_json::json;
    use soro_core::{ActionsChange, GlobMatcher, MirrorVisibility, UpstreamProbe};
    use soro_forge::{
        AllowedHosts, DEFAULT_PROBE_CHUNK_SIZE, GitHubClient, GitHubConfig, GitHubProbeTarget,
        MirrorSetupRequest, ReleaseMakeLatest, ReleaseSyncRequest, SourceReleaseAsset,
        TokenResolver, probe_github_batch, provision_mirror, sync_release,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, method, path, query_param},
    };

    #[expect(clippy::expect_used, reason = "integration test helper")]
    fn test_client(server: &MockServer, api_suffix: &str) -> (GitHubClient, AllowedHosts) {
        let allowed = AllowedHosts::new(["github.com", "127.0.0.1"]).allow_insecure_loopback_http();
        let config = GitHubConfig::builder()
            .host("github.com")
            .api_base_url(format!("{}{api_suffix}", server.uri()))
            .graphql_url(format!("{}/graphql", server.uri()))
            .allowed_hosts(allowed.clone())
            .token_resolver(TokenResolver::fixed("ghp_synthetic_token"))
            .build();
        let client = GitHubClient::new_with_env_urls(&config, None, None).expect("builds client");
        (client, allowed)
    }

    #[tokio::test]
    async fn graphql_error_paths_and_release_asset_pagination_are_covered() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server, "");

        let bad_slug = GitHubProbeTarget::builder()
            .repo_key("bad".to_owned())
            .owner("bad/owner".to_owned())
            .repo("demo".to_owned())
            .branch_patterns(vec!["*".to_owned()])
            .tag_patterns(vec!["*".to_owned()])
            .asset_patterns(vec!["*".to_owned()])
            .release_limit(0)
            .build();
        assert_eq!(
            probe_github_batch(&client, &[bad_slug], DEFAULT_PROBE_CHUNK_SIZE)
                .await
                .expect_err("bad slug fails")
                .code(),
            "soro.forge.invalid_slug",
            "invalid slug code"
        );

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("rate-limited"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "errors": [{ "type": "RATE_LIMITED", "message": "API limit hit" }]
            })))
            .mount(&server)
            .await;

        let rl_target = GitHubProbeTarget::builder()
            .repo_key("rl".to_owned())
            .owner("acme".to_owned())
            .repo("rate-limited".to_owned())
            .branch_patterns(vec!["*".to_owned()])
            .tag_patterns(vec!["*".to_owned()])
            .asset_patterns(vec!["*".to_owned()])
            .release_limit(0)
            .build();
        assert_eq!(
            probe_github_batch(&client, &[rl_target], 1)
                .await
                .expect_err("rate limit fails")
                .code(),
            "soro.forge.github",
            "graphql rate limit code"
        );

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("missing-cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 55,
                        "nameWithOwner": "acme/missing-cursor",
                        "defaultBranchRef": { "name": "main" },
                        "branches": {
                            "nodes": [],
                            "pageInfo": { "hasNextPage": true, "endCursor": null }
                        },
                        "tags": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "releases": { "nodes": [] }
                    }
                }
            })))
            .mount(&server)
            .await;

        let bad_cursor = GitHubProbeTarget::builder()
            .repo_key("mc".to_owned())
            .owner("acme".to_owned())
            .repo("missing-cursor".to_owned())
            .branch_patterns(vec!["*".to_owned()])
            .tag_patterns(vec!["*".to_owned()])
            .asset_patterns(vec!["*".to_owned()])
            .build();
        assert_eq!(
            probe_github_batch(&client, &[bad_cursor], 1)
                .await
                .expect_err("missing endCursor must fail")
                .code(),
            "soro.forge.github",
            "missing cursor decode code"
        );
    }

    #[tokio::test]
    async fn graphql_release_asset_pagination_collects_all_pages() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server, "");

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("many-assets"))
            .and(body_string_contains("r0:"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 99,
                        "nameWithOwner": "acme/many-assets",
                        "defaultBranchRef": { "name": "main" },
                        "branches": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "tags": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "releases": {
                            "nodes": [{
                                "tagName": "v2.0.0",
                                "releaseAssets": {
                                    "nodes": [{ "name": "a.tar.gz" }],
                                    "pageInfo": { "hasNextPage": true, "endCursor": "asset-p2" }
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
            .and(body_string_contains("asset-p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "repository": {
                        "release": {
                            "releaseAssets": {
                                "nodes": [{ "name": "b.tar.gz" }],
                                "pageInfo": { "hasNextPage": false, "endCursor": null }
                            }
                        }
                    }
                }
            })))
            .mount(&server)
            .await;

        let asset_target = GitHubProbeTarget::builder()
            .repo_key("assets".to_owned())
            .owner("acme".to_owned())
            .repo("many-assets".to_owned())
            .branch_patterns(vec!["*".to_owned()])
            .tag_patterns(vec!["*".to_owned()])
            .asset_patterns(vec!["*.tar.gz".to_owned()])
            .build();
        let found = probe_github_batch(&client, &[asset_target], 1)
            .await
            .expect("paginates release assets");
        match &found["assets"] {
            UpstreamProbe::Found {
                repo_id: _,
                canonical_url: _,
                default_branch: _,
                branches: _,
                all_branches: _,
                tags: _,
                all_tags: _,
                releases,
            } => {
                assert_eq!(releases["v2.0.0"].len(), 2, "both asset pages collected");
            }
            UpstreamProbe::Deleted { url: _ } => panic!("expected found"),
        }
    }

    #[tokio::test]
    async fn release_sync_handles_ghes_upload_validation_and_error_cases() {
        let server = MockServer::start().await;
        let (client, allowed) = test_client(&server, "/api/v3");
        let matcher = GlobMatcher::compile(["*.bin"], None).expect("matcher");

        let blocked_err = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme")
                .repo("demo")
                .tag("v1.0.0")
                .create_release()
                .uploads_base_url("https://untrusted.example")
                .allowed_hosts(&allowed)
                .assets(&[])
                .asset_matcher(&matcher)
                .build(),
        )
        .await
        .expect_err("unlisted upload host rejected before creating release");
        assert_eq!(blocked_err.code(), "soro.forge.host", "blocked host code");

        let missing_id = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme")
                .repo("demo")
                .tag("v1.0.0")
                .allowed_hosts(&allowed)
                .assets(&[])
                .asset_matcher(&matcher)
                .build(),
        )
        .await
        .expect_err("missing existing release id fails");
        assert_eq!(missing_id.code(), "soro.forge.github", "missing id code");

        Mock::given(method("GET"))
            .and(path("/dl/a.bin"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/uploads/repos/acme/demo/releases/77/assets"))
            .and(query_param("name", "a.bin"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;

        let assets = vec![SourceReleaseAsset {
            name: "a.bin".to_owned(),
            size_bytes: 2,
            download_url: format!("{}/dl/a.bin", server.uri()),
        }];
        let ghes_out = sync_release(
            &client,
            &ReleaseSyncRequest::builder()
                .owner("acme")
                .repo("demo")
                .tag("v1.0.0")
                .existing_release_id(77)
                .make_latest(ReleaseMakeLatest::True)
                .allowed_hosts(&allowed)
                .assets(&assets)
                .asset_matcher(&matcher)
                .build(),
        )
        .await
        .expect("GHES /api/v3 derives /api/uploads cleanly");
        assert_eq!(
            ghes_out.uploaded_assets,
            vec!["a.bin".to_owned()],
            "uploaded"
        );
    }

    #[tokio::test]
    async fn release_sync_reports_redirect_404_and_empty_property_cases() {
        let server = MockServer::start().await;
        let (client, allowed) = test_client(&server, "/api/v3");
        let matcher = GlobMatcher::compile(["*.bin"], None).expect("matcher");

        Mock::given(method("GET"))
            .and(path("/dl/bad-redirect.bin"))
            .respond_with(ResponseTemplate::new(302))
            .mount(&server)
            .await;
        let bad_redir = vec![SourceReleaseAsset {
            name: "bad-redirect.bin".to_owned(),
            size_bytes: 2,
            download_url: format!("{}/dl/bad-redirect.bin", server.uri()),
        }];
        assert_eq!(
            sync_release(
                &client,
                &ReleaseSyncRequest::builder()
                    .owner("acme")
                    .repo("demo")
                    .tag("v1.0.0")
                    .existing_release_id(77)
                    .allowed_hosts(&allowed)
                    .assets(&bad_redir)
                    .asset_matcher(&matcher)
                    .build(),
            )
            .await
            .expect_err("302 without Location fails")
            .code(),
            "soro.forge.github",
            "missing location code"
        );

        Mock::given(method("GET"))
            .and(path("/dl/not-found.bin"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let missing_asset = vec![SourceReleaseAsset {
            name: "not-found.bin".to_owned(),
            size_bytes: 2,
            download_url: format!("{}/dl/not-found.bin", server.uri()),
        }];
        assert_eq!(
            sync_release(
                &client,
                &ReleaseSyncRequest::builder()
                    .owner("acme")
                    .repo("demo")
                    .tag("v1.0.0")
                    .existing_release_id(77)
                    .make_latest(ReleaseMakeLatest::Legacy)
                    .allowed_hosts(&allowed)
                    .assets(&missing_asset)
                    .asset_matcher(&matcher)
                    .build(),
            )
            .await
            .expect_err("404 download fails")
            .code(),
            "soro.forge.github",
            "404 download code"
        );

        Mock::given(method("PUT"))
            .and(path("/api/v3/repos/acme/demo/actions/permissions"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/repos/acme/demo/properties/values"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        let empty_props = BTreeMap::new();
        let prov = provision_mirror(
            &client,
            &MirrorSetupRequest::builder()
                .org("acme")
                .repo("demo")
                .visibility(MirrorVisibility::Internal)
                .actions_change(ActionsChange::Enable)
                .custom_properties(&empty_props)
                .patch_properties()
                .build(),
        )
        .await
        .expect("enable actions with empty properties succeeds");
        assert!(!prov.properties_patched, "empty properties skips PATCH");
    }

    fn simple_target(key: &str, repo: &str) -> GitHubProbeTarget {
        GitHubProbeTarget::builder()
            .repo_key(key.to_owned())
            .owner("acme".to_owned())
            .repo(repo.to_owned())
            .branch_patterns(vec!["*".to_owned()])
            .tag_patterns(vec!["*".to_owned()])
            .asset_patterns(vec!["*".to_owned()])
            .build()
    }

    #[tokio::test]
    async fn graphql_probe_covers_decode_errors_and_deleted_fallbacks() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server, "");

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("bad-json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{not-json"))
            .mount(&server)
            .await;
        assert_eq!(
            probe_github_batch(&client, &[simple_target("j", "bad-json")], 1)
                .await
                .expect_err("bad json fails")
                .code(),
            "soro.forge.github",
            "bad json code"
        );

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("no-data"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        assert_eq!(
            probe_github_batch(&client, &[simple_target("nodata", "no-data")], 1)
                .await
                .expect_err("missing data fails")
                .code(),
            "soro.forge.github",
            "missing data code"
        );

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("gone-untracked"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "data": { "r0": null } })),
            )
            .mount(&server)
            .await;
        let gone_map = probe_github_batch(&client, &[simple_target("g", "gone-untracked")], 1)
            .await
            .expect("missing node without id maps to Deleted");
        assert!(
            matches!(gone_map["g"], UpstreamProbe::Deleted { url: _ }),
            "untracked missing repo is Deleted"
        );

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("bad-slug-node"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": { "r0": { "databaseId": 1, "nameWithOwner": "noslash" } }
            })))
            .mount(&server)
            .await;
        assert_eq!(
            probe_github_batch(&client, &[simple_target("s", "bad-slug-node")], 1)
                .await
                .expect_err("bad nameWithOwner fails")
                .code(),
            "soro.forge.invalid_slug",
            "bad slug code"
        );
    }

    #[tokio::test]
    async fn graphql_probe_covers_tag_pagination_and_rename_follow_edge_cases() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server, "");

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("paged-tags"))
            .and(body_string_contains("r0:"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "r0": {
                        "databaseId": 42,
                        "nameWithOwner": "acme/paged-tags",
                        "defaultBranchRef": { "name": "main" },
                        "branches": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
                        "tags": {
                            "nodes": [{ "name": "v1", "target": { "oid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" } }],
                            "pageInfo": { "hasNextPage": true, "endCursor": "tag-p2" }
                        },
                        "releases": {
                            "nodes": [{
                                "tagName": "v1",
                                "releaseAssets": { "nodes": [], "pageInfo": { "hasNextPage": true, "endCursor": null } }
                            }]
                        }
                    }
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("tag-p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "repository": {
                        "refs": {
                            "nodes": [{ "name": "v2", "target": { "oid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" } }],
                            "pageInfo": { "hasNextPage": false, "endCursor": null }
                        }
                    }
                }
            })))
            .mount(&server)
            .await;

        assert_eq!(
            probe_github_batch(&client, &[simple_target("tags", "paged-tags")], 1)
                .await
                .expect_err("missing asset endCursor fails after tag pagination")
                .code(),
            "soro.forge.github",
            "missing asset cursor code"
        );

        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("vanished-old"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "data": { "r0": null } })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repositories/909"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 909,
                "full_name": "acme/vanished-new"
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/graphql"))
            .and(body_string_contains("vanished-new"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "data": { "r0": null } })),
            )
            .mount(&server)
            .await;
        let mut t_vanished = simple_target("v", "vanished-old");
        t_vanished.locked_repo_id = Some(909);
        let vanished = probe_github_batch(&client, &[t_vanished], 1)
            .await
            .expect("null rename follow-up maps to Deleted");
        assert!(
            matches!(vanished["v"], UpstreamProbe::Deleted { url: _ }),
            "vanished rename yields Deleted"
        );
    }

    #[tokio::test]
    async fn provision_mirror_covers_internal_public_and_api_errors() {
        let server = MockServer::start().await;
        let (client, _) = test_client(&server, "");
        let empty = BTreeMap::new();

        Mock::given(method("POST"))
            .and(path("/orgs/acme/repos"))
            .and(body_string_contains(r#""visibility":"internal""#))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "id": 1 })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/repos/acme/int-mirror/actions/permissions"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .expect(1)
            .mount(&server)
            .await;
        let err = provision_mirror(
            &client,
            &MirrorSetupRequest::builder()
                .org("acme")
                .repo("int-mirror")
                .visibility(MirrorVisibility::Internal)
                .create_repo()
                .actions_change(ActionsChange::Enable)
                .custom_properties(&empty)
                .build(),
        )
        .await
        .expect_err("actions 403 fails");
        assert_eq!(err.code(), "soro.forge.github", "actions error code");

        Mock::given(method("POST"))
            .and(path("/orgs/acme/repos"))
            .and(body_string_contains(r#""visibility":"public""#))
            .respond_with(ResponseTemplate::new(422).set_body_string("taken"))
            .expect(1)
            .mount(&server)
            .await;
        let create_err = provision_mirror(
            &client,
            &MirrorSetupRequest::builder()
                .org("acme")
                .repo("pub-mirror")
                .visibility(MirrorVisibility::Public)
                .create_repo()
                .custom_properties(&empty)
                .build(),
        )
        .await
        .expect_err("create 422 fails");
        assert_eq!(create_err.code(), "soro.forge.github", "create error code");
    }
}
