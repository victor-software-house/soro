//! Tests for sync modes and live branch probes.

#![cfg(all(feature = "git", feature = "tasks"))]

use std::collections::{BTreeMap, BTreeSet};

use soro_core::{
    CatalogLock, LOCK_SCHEMA_VERSION, LockedReleases, LockedRepo, LockedTags, RepoLockStatus,
    load_catalog,
};
use soro_sdk::{
    FindingSeverity, RepoFilter, SdkError, SyncRequest, git::head_commit_hex,
    probe_live_branch_tips, sync_catalog,
};

use crate::common::{
    SyncProbeFixture, stage_sync_and_probe_fixture, stage_unreachable_ssh_catalog,
};

fn locked_entry(upstream: String, branch: &str) -> LockedRepo {
    LockedRepo {
        repo_id: None,
        upstream,
        default_branch: Some("main".to_owned()),
        checkout_rev: None,
        branches: BTreeMap::from([(branch.to_owned(), "0".repeat(40))]),
        tags: LockedTags::default(),
        releases: LockedReleases::default(),
        provisioned: None,
        status: RepoLockStatus::Active,
    }
}

fn build_probe_lock(fixture: &SyncProbeFixture) -> CatalogLock {
    CatalogLock {
        schema: LOCK_SCHEMA_VERSION,
        repos: BTreeMap::from([
            (
                "branch_b".to_owned(),
                locked_entry(fixture.up_b.display().to_string(), "dev"),
            ),
            (
                "cached_broken".to_owned(),
                locked_entry(fixture.missing_up.display().to_string(), "dev"),
            ),
            (
                "uncached_broken".to_owned(),
                locked_entry(fixture.missing_up.display().to_string(), "main"),
            ),
        ]),
    }
}

#[tokio::test]
async fn sync_catalog_covers_bare_branch_detached_and_probe_fallbacks() {
    let fixture = stage_sync_and_probe_fixture();
    let catalog = load_catalog(&fixture.catalog_path).expect("loads catalog");

    let first = sync_catalog(&catalog, &SyncRequest::builder().run_hooks().build())
        .await
        .expect("first sync succeeds");
    assert_eq!(first.repos.len(), 3);
    assert!(first.repos.iter().all(|row| row.hooks_run == 1));
    assert!(fixture.ws.join("repos/branch_b/dev.txt").is_file());
    assert_eq!(
        head_commit_hex(&fixture.ws.join("repos/detached_a"))
            .expect("head")
            .as_deref(),
        Some(fixture.rev_a.as_str())
    );

    let second = sync_catalog(&catalog, &SyncRequest::builder().run_hooks().build())
        .await
        .expect("second sync runs post_sync");
    assert!(second.repos.iter().all(|row| row.action == "updated"));

    let probe_catalog = load_catalog(&fixture.probe_path).expect("loads probe catalog");
    let lock = build_probe_lock(&fixture);

    let keys: BTreeSet<String> = probe_catalog.repos.keys().cloned().collect();
    let report = probe_live_branch_tips(&probe_catalog, &lock, &keys).await;
    assert_eq!(
        report
            .live_branches
            .get("branch_b")
            .and_then(|b| b.get("dev"))
            .map(String::as_str),
        Some(fixture.rev_b_dev.as_str())
    );
    assert!(report.cached_keys.contains("cached_broken"));
    let cached_fail = report
        .failures
        .iter()
        .find(|f| f.repo_key == "cached_broken")
        .expect("cached failure recorded");
    assert!(cached_fail.used_cached_tips);
    assert_eq!(cached_fail.severity(), FindingSeverity::Warning);

    let uncached_fail = report
        .failures
        .iter()
        .find(|f| f.repo_key == "uncached_broken")
        .expect("uncached failure recorded");
    assert!(!uncached_fail.used_cached_tips);
    assert_eq!(uncached_fail.severity(), FindingSeverity::Error);

    let dry = sync_catalog(
        &catalog,
        &SyncRequest::builder()
            .filter(RepoFilter::default())
            .dry_run()
            .build(),
    )
    .await
    .expect("dry run succeeds");
    assert!(dry.dry_run);
    drop(fixture.dir);
}

#[tokio::test]
async fn sync_and_probe_exercise_ssh_fallback_paths() {
    let (dir, catalog_path, upstream) = stage_unreachable_ssh_catalog();
    let catalog = load_catalog(&catalog_path).expect("loads ssh catalog");

    let sync_err = sync_catalog(&catalog, &SyncRequest::builder().build())
        .await
        .expect_err("unreachable ssh sync fails");
    assert!(matches!(
        sync_err,
        SdkError::SyncPartialFailure { failures: _ }
    ));

    let lock = CatalogLock {
        schema: LOCK_SCHEMA_VERSION,
        repos: BTreeMap::from([("ssh_repo".to_owned(), locked_entry(upstream, "main"))]),
    };
    let keys = BTreeSet::from(["ssh_repo".to_owned()]);
    let report = probe_live_branch_tips(&catalog, &lock, &keys).await;
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].repo_key, "ssh_repo");
    drop(dir);
}
