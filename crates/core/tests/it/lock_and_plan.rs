//! Deterministic `catalog.lock` and pure sans-IO `plan_repo_sync` tests.

use std::{
    collections::{BTreeMap, BTreeSet},
    iter::repeat_n,
};

use insta::{assert_snapshot, assert_yaml_snapshot};
use rstest::rstest;
use soro_core::{
    ActionsPolicy, CatalogLock, DeletedRefPolicy, DivergedBranchPolicy, LOCK_SCHEMA_VERSION,
    LockedRelease, LockedReleases, LockedRepo, LockedTags, MirrorPolicy, MirrorProbe,
    MovedTagPolicy, PlanInput, ProvisionedMirror, ReconcileMode, RepoLockStatus, SyncAction,
    UpstreamDeletedPolicy, UpstreamProbe, hash_properties, plan_repo_sync,
};

fn sha(tag: char) -> String {
    repeat_n(tag, 40).collect()
}

fn props_hash() -> String {
    hash_properties(&BTreeMap::from([("mirror".to_owned(), "true".to_owned())]))
}

#[rstest]
fn lockfile_round_trips_summary_and_full_modes_deterministically() {
    let tags = BTreeMap::from([
        ("v1.0.0".to_owned(), sha('a')),
        ("v1.1.0".to_owned(), sha('b')),
    ]);
    let releases = BTreeMap::from([(
        "v1.1.0".to_owned(),
        LockedRelease {
            name: Some("Release 1.1.0".to_owned()),
            assets: BTreeMap::from([("demo-linux.tar.gz".to_owned(), "1024".to_owned())]),
        },
    )]);

    let summary_lock = CatalogLock {
        schema: LOCK_SCHEMA_VERSION,
        repos: BTreeMap::from([(
            "demo".to_owned(),
            LockedRepo {
                repo_id: Some(42),
                upstream: "https://github.com/acme/demo.git".to_owned(),
                default_branch: Some("main".to_owned()),
                checkout_rev: Some(sha('b')),
                branches: BTreeMap::from([("main".to_owned(), sha('b'))]),
                tags: LockedTags::summary_from(&tags),
                releases: LockedReleases::summary_from(&releases, Some("v1.1.0".to_owned())),
                provisioned: Some(ProvisionedMirror {
                    mirror_repo: "acme-mirrors/demo".to_owned(),
                    custom_properties_hash: props_hash(),
                    actions_disabled: true,
                }),
                status: RepoLockStatus::Active,
            },
        )]),
    };

    let serialized = summary_lock.to_toml_string().expect("summary lock encodes");
    assert_snapshot!("catalog_lock_summary_toml", serialized);
    let reparsed = CatalogLock::from_toml_str(&serialized).expect("summary lock decodes");
    assert_eq!(reparsed, summary_lock, "summary lock round-trips cleanly");

    let full_lock = CatalogLock {
        schema: LOCK_SCHEMA_VERSION,
        repos: BTreeMap::from([(
            "demo".to_owned(),
            LockedRepo {
                tags: LockedTags::full_from(tags),
                releases: LockedReleases::full_from(releases),
                ..summary_lock.repos["demo"].clone()
            },
        )]),
    };
    let full_toml = full_lock.to_toml_string().expect("full lock encodes");
    assert_snapshot!("catalog_lock_full_toml", full_toml);
    let full_reparsed = CatalogLock::from_toml_str(&full_toml).expect("full lock decodes");
    assert_eq!(full_reparsed, full_lock, "full lock round-trips cleanly");
}

#[rstest]
fn planner_emits_noop_when_mirror_and_provisioning_match() {
    let hash = props_hash();
    let branches = BTreeMap::from([("main".to_owned(), sha('a'))]);
    let locked = LockedRepo {
        repo_id: Some(101),
        upstream: "https://github.com/acme/demo.git".to_owned(),
        default_branch: Some("main".to_owned()),
        checkout_rev: Some(sha('a')),
        branches: branches.clone(),
        tags: LockedTags::default(),
        releases: LockedReleases::default(),
        provisioned: Some(ProvisionedMirror {
            mirror_repo: "acme-mirrors/demo".to_owned(),
            custom_properties_hash: hash.clone(),
            actions_disabled: true,
        }),
        status: RepoLockStatus::Active,
    };
    let upstream = UpstreamProbe::Found {
        repo_id: Some(101),
        canonical_url: "https://github.com/acme/demo.git".to_owned(),
        default_branch: Some("main".to_owned()),
        branches: branches.clone(),
        tags: BTreeMap::new(),
        releases: BTreeMap::new(),
    };
    let mirror = MirrorProbe::Present {
        branches,
        tags: BTreeMap::new(),
        releases: BTreeMap::new(),
        actions_disabled: true,
        custom_properties_hash: hash.clone(),
    };
    let input = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(MirrorPolicy::default())
        .archive_stamp("20261229-000000")
        .locked(&locked)
        .upstream(&upstream)
        .mirror(&mirror)
        .build();

    let plan = plan_repo_sync(&input, |_, _| true);
    assert!(plan.is_noop(), "in-sync repo emits zero actions");
    assert_eq!(plan.next_status, RepoLockStatus::Active, "stays active");
}

#[rstest]
fn planner_archives_divergence_once_and_skips_already_archived() {
    let hash = props_hash();
    let upstream = UpstreamProbe::Found {
        repo_id: Some(101),
        canonical_url: "https://github.com/acme/demo.git".to_owned(),
        default_branch: Some("main".to_owned()),
        branches: BTreeMap::from([("main".to_owned(), sha('b'))]),
        tags: BTreeMap::new(),
        releases: BTreeMap::new(),
    };
    let mirror_first = MirrorProbe::Present {
        branches: BTreeMap::from([("main".to_owned(), sha('a'))]),
        tags: BTreeMap::new(),
        releases: BTreeMap::new(),
        actions_disabled: true,
        custom_properties_hash: hash.clone(),
    };
    let input_first = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(MirrorPolicy::default())
        .archive_stamp("20261229-010203")
        .upstream(&upstream)
        .mirror(&mirror_first)
        .build();

    let first_plan = plan_repo_sync(&input_first, |_, _| false);
    assert_yaml_snapshot!("plan_archive_diverged", first_plan);
    assert_eq!(first_plan.next_status, RepoLockStatus::Diverged, "diverged");
    assert_eq!(
        first_plan.actions,
        vec![SyncAction::ArchiveDiverged {
            ref_name: "refs/heads/main".to_owned(),
            archive_ref: "refs/heads/diverged/main/20261229-010203".to_owned(),
            upstream_oid: sha('b'),
            mirror_oid: sha('a'),
        }],
        "emits one archive action"
    );

    let mirror_second = MirrorProbe::Present {
        branches: BTreeMap::from([
            ("main".to_owned(), sha('a')),
            ("diverged/main/20261229-010203".to_owned(), sha('b')),
        ]),
        tags: BTreeMap::new(),
        releases: BTreeMap::new(),
        actions_disabled: true,
        custom_properties_hash: hash.clone(),
    };
    let input_second = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(MirrorPolicy::default())
        .archive_stamp("20261229-020000")
        .upstream(&upstream)
        .mirror(&mirror_second)
        .build();

    let second_plan = plan_repo_sync(&input_second, |_, _| false);
    assert!(
        second_plan.is_noop(),
        "already archived divergence is skipped"
    );
    assert_eq!(
        second_plan.next_status,
        RepoLockStatus::Diverged,
        "status stays diverged"
    );
}

#[rstest]
fn planner_blocks_repo_id_mismatch_and_follows_rename() {
    let hash = props_hash();
    let locked = LockedRepo {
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
    let mirror = MirrorProbe::Missing;

    let hijacked = UpstreamProbe::Found {
        repo_id: Some(999),
        canonical_url: "https://github.com/acme/old-name.git".to_owned(),
        default_branch: Some("main".to_owned()),
        branches: BTreeMap::from([("main".to_owned(), sha('c'))]),
        tags: BTreeMap::new(),
        releases: BTreeMap::new(),
    };
    let hijack_input = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(MirrorPolicy::default())
        .archive_stamp("20261229-000000")
        .locked(&locked)
        .upstream(&hijacked)
        .mirror(&mirror)
        .build();
    let hijack_plan = plan_repo_sync(&hijack_input, |_, _| true);
    assert_eq!(
        hijack_plan.actions,
        vec![SyncAction::IdentityMismatch {
            expected_repo_id: 777,
            actual_repo_id: 999,
            url: "https://github.com/acme/old-name.git".to_owned(),
        }],
        "repo_id mismatch aborts sync before any write"
    );

    let renamed = UpstreamProbe::Found {
        repo_id: Some(777),
        canonical_url: "https://github.com/acme/new-name.git".to_owned(),
        default_branch: Some("main".to_owned()),
        branches: BTreeMap::from([("main".to_owned(), sha('a'))]),
        tags: BTreeMap::from([("v1.0.0".to_owned(), sha('a'))]),
        releases: BTreeMap::from([(
            "v1.0.0".to_owned(),
            BTreeSet::from(["demo.tar.gz".to_owned()]),
        )]),
    };
    let rename_input = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(MirrorPolicy::default())
        .sync_releases()
        .reconcile(ReconcileMode::ForceReconcile)
        .archive_stamp("20261229-000000")
        .locked(&locked)
        .upstream(&renamed)
        .mirror(&mirror)
        .build();
    let rename_plan = plan_repo_sync(&rename_input, |_, _| true);
    assert_yaml_snapshot!("plan_rename_and_provision", rename_plan);
    assert_eq!(
        rename_plan.actions,
        vec![
            SyncAction::FollowRename {
                repo_id: 777,
                old_url: "https://github.com/acme/old-name.git".to_owned(),
                new_url: "https://github.com/acme/new-name.git".to_owned(),
            },
            SyncAction::ProvisionMirror {
                mirror_repo: "acme-mirrors/demo".to_owned(),
                create_repo: true,
                disable_actions: true,
                patch_properties: true,
            },
            SyncAction::CreateRef {
                ref_name: "refs/heads/main".to_owned(),
                new_oid: sha('a'),
            },
            SyncAction::CreateRef {
                ref_name: "refs/tags/v1.0.0".to_owned(),
                new_oid: sha('a'),
            },
            SyncAction::SyncRelease {
                tag: "v1.0.0".to_owned(),
                create_release: true,
                missing_assets: vec!["demo.tar.gz".to_owned()],
            },
        ],
        "rename followed, mirror provisioned, refs and release queued"
    );
}

#[rstest]
fn planner_covers_policies_for_deleted_refs_moved_tags_and_gone_upstream() {
    let hash = props_hash();
    let policy = MirrorPolicy::default()
        .with_on_diverged_branch(DivergedBranchPolicy::Force)
        .with_on_deleted_ref(DeletedRefPolicy::Prune)
        .with_on_moved_tag(MovedTagPolicy::Force)
        .with_on_upstream_deleted(UpstreamDeletedPolicy::Pause);

    let upstream = UpstreamProbe::Found {
        repo_id: None,
        canonical_url: "https://github.com/acme/demo.git".to_owned(),
        default_branch: Some("main".to_owned()),
        branches: BTreeMap::from([("main".to_owned(), sha('b'))]),
        tags: BTreeMap::from([("v1".to_owned(), sha('d'))]),
        releases: BTreeMap::new(),
    };
    let mirror = MirrorProbe::Present {
        branches: BTreeMap::from([
            ("main".to_owned(), sha('a')),
            ("stale".to_owned(), sha('e')),
        ]),
        tags: BTreeMap::from([("v1".to_owned(), sha('c'))]),
        releases: BTreeMap::new(),
        actions_disabled: true,
        custom_properties_hash: hash.clone(),
    };
    let input = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(policy)
        .archive_stamp("20261229-000000")
        .upstream(&upstream)
        .mirror(&mirror)
        .build();
    let plan = plan_repo_sync(&input, |_, _| false);
    assert_yaml_snapshot!("plan_force_and_prune", plan);
    assert_eq!(
        plan.actions,
        vec![
            SyncAction::ForceUpdate {
                ref_name: "refs/heads/main".to_owned(),
                old_oid: sha('a'),
                new_oid: sha('b'),
            },
            SyncAction::PruneRef {
                ref_name: "refs/heads/stale".to_owned(),
                old_oid: sha('e'),
            },
            SyncAction::ForceUpdate {
                ref_name: "refs/tags/v1".to_owned(),
                old_oid: sha('c'),
                new_oid: sha('d'),
            },
        ],
        "force/prune policies emit expected actions"
    );

    let gone = UpstreamProbe::Deleted {
        url: "https://github.com/acme/demo.git".to_owned(),
    };
    let gone_input = PlanInput::builder()
        .repo_key("demo")
        .mirror_repo("acme-mirrors/demo")
        .desired_actions(ActionsPolicy::Disabled)
        .desired_properties_hash(&hash)
        .policy(policy)
        .archive_stamp("20261229-000000")
        .upstream(&gone)
        .mirror(&mirror)
        .build();
    let gone_plan = plan_repo_sync(&gone_input, |_, _| true);
    assert_yaml_snapshot!("plan_deleted_upstream_pause", gone_plan);
    assert_eq!(
        gone_plan.next_status,
        RepoLockStatus::UpstreamDeleted,
        "deleted upstream sets status"
    );
    assert_eq!(
        gone_plan.actions,
        vec![SyncAction::PauseDeletedUpstream {
            repo_id: None,
            url: "https://github.com/acme/demo.git".to_owned(),
        }],
        "pause policy preserves mirror"
    );
}
