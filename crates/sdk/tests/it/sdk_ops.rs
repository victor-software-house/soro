//! Tests for lockfile I/O, findings, scheduler, child launcher, tasks, and
//! `forkctl` lag checks.

use std::{collections::BTreeMap, iter::repeat_n};

use ctl_fixture::{fixtures, suite};
use insta::assert_yaml_snapshot;
use rstest::rstest;
use soro_core::{
    CatalogLock, LOCK_SCHEMA_VERSION, LockedReleases, LockedRepo, LockedTags, RepoLockStatus,
    load_catalog,
};
use soro_sdk::{
    CatalogFinding, FindingSeverity, check_catalog_lock_drift, check_pre_push_freshness,
    check_workspace_integrity, lockfile_path, read_lockfile, write_lockfile_atomic,
};

fn sha(ch: char) -> String {
    repeat_n(ch, 40).collect()
}

fn sample_drift_lock() -> CatalogLock {
    CatalogLock {
        schema: LOCK_SCHEMA_VERSION,
        repos: BTreeMap::from([
            (
                "alpha".to_owned(),
                LockedRepo {
                    repo_id: Some(1),
                    upstream: "https://github.com/acme/alpha-old.git".to_owned(),
                    default_branch: Some("main".to_owned()),
                    checkout_rev: Some(sha('a')),
                    branches: BTreeMap::from([("main".to_owned(), sha('a'))]),
                    tags: LockedTags::default(),
                    releases: LockedReleases::default(),
                    provisioned: None,
                    status: RepoLockStatus::Active,
                },
            ),
            (
                "beta".to_owned(),
                LockedRepo {
                    repo_id: Some(2),
                    upstream: "https://github.com/acme/beta.git".to_owned(),
                    default_branch: Some("main".to_owned()),
                    checkout_rev: None,
                    branches: BTreeMap::new(),
                    tags: LockedTags::default(),
                    releases: LockedReleases::default(),
                    provisioned: None,
                    status: RepoLockStatus::UpstreamDeleted,
                },
            ),
            (
                "stale".to_owned(),
                LockedRepo {
                    repo_id: Some(9),
                    upstream: "https://github.com/acme/stale.git".to_owned(),
                    default_branch: None,
                    checkout_rev: None,
                    branches: BTreeMap::new(),
                    tags: LockedTags::default(),
                    releases: LockedReleases::default(),
                    provisioned: None,
                    status: RepoLockStatus::Active,
                },
            ),
        ]),
    }
}

#[rstest]
fn atomic_lockfile_skips_redundant_writes_and_checks_drift() {
    let suite = suite!();
    let root = suite.scenario("lock_drift").seed(fixtures!("workspace"));
    let catalog = load_catalog(&root.path().join("catalog.yaml")).expect("catalog loads");
    let lock_path = lockfile_path(&catalog.root_dir);

    assert!(
        read_lockfile(&lock_path)
            .expect("missing lock ok")
            .is_none(),
        "missing lock returns None"
    );

    let initial_findings = check_workspace_integrity(&catalog, None).expect("checks run");
    assert!(
        initial_findings
            .iter()
            .any(|item| matches!(item, CatalogFinding::MissingLockfile { path: _ })),
        "missing lockfile finding emitted"
    );

    let lock = sample_drift_lock();

    assert!(
        write_lockfile_atomic(&lock_path, &lock).expect("writes lock"),
        "first write writes file"
    );
    assert!(
        !write_lockfile_atomic(&lock_path, &lock).expect("no-op write"),
        "second identical write skips disk write"
    );
    let reloaded = read_lockfile(&lock_path)
        .expect("reloads lock")
        .expect("lock present");
    assert_eq!(reloaded, lock, "lock round-trips cleanly");

    let mut findings = check_catalog_lock_drift(&catalog, &reloaded);
    let live = BTreeMap::from([(
        "alpha".to_owned(),
        BTreeMap::from([("main".to_owned(), sha('b'))]),
    )]);
    findings.extend(check_pre_push_freshness(&catalog, &reloaded, &live));
    assert_yaml_snapshot!("catalog_findings", findings);

    assert_eq!(
        findings.first().map(CatalogFinding::severity),
        Some(FindingSeverity::Error),
        "upstream drift is an error finding"
    );
}

#[cfg(feature = "tasks")]
mod task_tests {
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use ctl_fixture::{fixtures, suite};
    use soro_core::{ConcurrencyConfig, load_catalog};
    use soro_sdk::{
        ChildSpec, EnvPolicy, HookPhase, RepoFilter, RunOptions, WorkScheduler, exec_command,
        run_child, run_hooks, run_task, select_repos,
    };
    use tokio::{task::JoinSet, time};

    use crate::common::{create_dir, temp_workspace};

    #[tokio::test]
    async fn scheduler_caps_network_per_host_and_local_concurrency() {
        let cfg = ConcurrencyConfig::default()
            .with_network(4)
            .with_per_host(2)
            .with_local(2);
        let sched = Arc::new(WorkScheduler::from_config_with_cores(cfg, 4));
        assert_eq!(sched.limits().network, 4, "network limit");
        assert_eq!(sched.limits().per_host, 2, "per-host limit");
        assert_eq!(sched.limits().local, 2, "local limit");

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut set = JoinSet::new();

        for _ in 0..8 {
            let s = Arc::clone(&sched);
            let cur = Arc::clone(&active);
            let max = Arc::clone(&peak);
            set.spawn(async move {
                s.run_network("github.com", async {
                    let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = max.fetch_max(now, Ordering::SeqCst);
                    time::sleep(Duration::from_millis(15)).await;
                    let _ = cur.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
            });
        }
        while let Some(res) = set.join_next().await {
            res.expect("worker finished");
        }
        assert!(
            peak.load(Ordering::SeqCst) <= 2,
            "per-host cap held concurrent workers <= 2"
        );
    }

    #[tokio::test]
    async fn child_launcher_isolates_env_captures_stderr_and_enforces_timeout() {
        let dir = temp_workspace();
        let env = BTreeMap::from([("SORO_TEST_VAR".to_owned(), "isolated-ok".to_owned())]);
        let args = vec![
            "-c".to_owned(),
            r#"printf '%s' "$SORO_TEST_VAR""#.to_owned(),
        ];

        let out = run_child(
            &ChildSpec::builder()
                .program("sh")
                .args(&args)
                .cwd(dir.path())
                .env(&env)
                .env_policy(EnvPolicy::ClearOnly)
                .timeout_secs(5)
                .build(),
        )
        .await
        .expect("child runs");
        assert_eq!(out.stdout, "isolated-ok", "passed explicit env");

        let fail_args = vec!["-c".to_owned(), "echo boom >&2; exit 7".to_owned()];
        let fail_err = run_child(
            &ChildSpec::builder()
                .program("sh")
                .args(&fail_args)
                .cwd(dir.path())
                .env(&env)
                .build(),
        )
        .await
        .expect_err("non-zero child fails");
        assert_eq!(
            fail_err.code(),
            "soro.sdk.child_failed",
            "child failed code"
        );
        assert!(
            fail_err.to_string().contains("boom"),
            "error includes stderr"
        );

        let sleep_args = vec!["-c".to_owned(), "sleep 10".to_owned()];
        let timeout_err = run_child(
            &ChildSpec::builder()
                .program("sh")
                .args(&sleep_args)
                .cwd(dir.path())
                .env(&env)
                .timeout_secs(1)
                .build(),
        )
        .await
        .expect_err("slow child times out");
        assert_eq!(
            timeout_err.code(),
            "soro.sdk.child_timeout",
            "child timeout code"
        );
    }

    #[tokio::test]
    async fn task_fanout_exec_hooks_and_ignore_missing_work_hermetically() {
        let suite = suite!();
        let root = suite.scenario("tasks").seed(fixtures!("workspace"));
        let catalog = load_catalog(&root.path().join("catalog.yaml")).expect("catalog loads");
        create_dir(&catalog.root_dir.join("repos/alpha"));

        let core_repos = select_repos(&catalog, &RepoFilter::builder().target("core").build())
            .expect("target selects repos");
        let keys: Vec<&str> = core_repos.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["alpha", "remote_only"],
            "target filter excludes archived"
        );

        let reports = run_task(
            &catalog,
            "echo_key",
            &RunOptions::builder()
                .filter(RepoFilter::builder().target("core").build())
                .build(),
        )
        .await
        .expect("parallel task succeeds");
        assert_eq!(reports.len(), 2, "ran across both core repos");
        assert_eq!(reports[0].stdout, "alpha", "alpha received SORO_REPO_KEY");
        assert_eq!(
            reports[1].stdout, "remote_only",
            "remote_only ran from catalog root"
        );

        let skipped = run_task(&catalog, "missing_ok", &RunOptions::default())
            .await
            .expect("ignore_missing skips absent beta");
        assert!(
            skipped
                .iter()
                .any(|item| item.repo_key == "beta" && item.skipped_missing),
            "beta marked skipped_missing"
        );

        let exec_out = exec_command(
            &catalog,
            &[
                "sh".to_owned(),
                "-c".to_owned(),
                "printf exec-ok".to_owned(),
            ],
            &RunOptions::builder()
                .filter(
                    RepoFilter::builder()
                        .only_repos(&["alpha".to_owned()])
                        .build(),
                )
                .build(),
        )
        .await
        .expect("exec succeeds");
        assert_eq!(exec_out[0].stdout, "exec-ok", "exec ran in alpha");

        let hooks = run_hooks(&catalog, HookPhase::PostSync, &catalog.repos["alpha"])
            .await
            .expect("post_sync hook succeeds");
        assert_eq!(hooks[0].stdout, "synced:alpha", "hook received repo key");

        let bad_task = run_task(&catalog, "missing", &RunOptions::default())
            .await
            .expect_err("unknown task errors");
        assert_eq!(
            bad_task.code(),
            "soro.sdk.task_not_found",
            "task not found code"
        );
    }
}

#[cfg(feature = "forkctl")]
mod forkctl_tests {
    use std::fs::{self, Permissions};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    use ctl_fixture::{fixtures, suite};
    use soro_core::load_catalog;
    use soro_sdk::{CatalogFinding, check_fork_lag, parse_forkctl_status_json};

    use crate::common::create_dir;

    #[tokio::test]
    async fn forkctl_integration_parses_json_and_emits_lag_finding() {
        let suite = suite!();
        let root = suite.scenario("forkctl").seed(fixtures!("workspace"));
        let catalog = load_catalog(&root.path().join("catalog.yaml")).expect("catalog loads");
        create_dir(&catalog.root_dir.join("repos/alpha"));

        let fake_bin = root.path().join("fake-forkctl.sh");
        #[cfg(unix)]
        fs::set_permissions(&fake_bin, Permissions::from_mode(0o755))
            .expect("marks stub executable");

        let (reports, findings) = check_fork_lag(&catalog, fake_bin.to_str().expect("utf8 path"))
            .await
            .expect("forkctl lag check succeeds");
        assert_eq!(reports.len(), 1, "one fork linked");
        assert_eq!(reports[0].behind_commits, 3, "behind count parsed");
        assert_eq!(
            findings,
            vec![CatalogFinding::ForkLagging {
                repo_key: "alpha".to_owned(),
                fork_repo: "acme-forks/alpha".to_owned(),
                behind_commits: 3,
            }],
            "emits ForkLagging finding"
        );

        let bad = parse_forkctl_status_json("alpha", "acme-forks/alpha", "not-json")
            .expect_err("bad json fails");
        assert_eq!(bad.code(), "soro.sdk.forkctl_parse", "parse error code");

        let empty_obj = parse_forkctl_status_json("alpha", "acme-forks/alpha", "{}")
            .expect_err("empty object rejected");
        assert_eq!(
            empty_obj.code(),
            "soro.sdk.forkctl_parse",
            "empty json object rejected"
        );

        let wrapped = parse_forkctl_status_json(
            "alpha",
            "acme-forks/alpha",
            r#"{"data":{"behind":2,"ahead":1}}"#,
        )
        .expect("data envelope parsed");
        assert_eq!(wrapped.behind_commits, 2, "wrapped behind count");
        assert_eq!(wrapped.ahead_commits, 1, "wrapped ahead count");
    }
}

#[rstest]
fn canonical_upstream_and_lock_coercion_reject_summary_expansion() {
    use std::collections::BTreeMap;

    use ctl_fixture::{fixtures, suite};
    use soro_core::{
        CatalogLock, LockRefsMode, LockedRelease, LockedReleases, LockedRepo, LockedTags,
        RepoLockStatus, load_catalog,
    };
    use soro_sdk::{
        LockWriteMode, canonical_upstream, lock_catalog, lockfile_path, write_lockfile_atomic,
    };

    assert_eq!(
        canonical_upstream("acme/demo"),
        "https://github.com/acme/demo.git",
        "owner/repo expands to canonical github https url"
    );
    assert_eq!(
        canonical_upstream("acme/demo.git"),
        "https://github.com/acme/demo.git",
        "owner/repo.git does not double suffix"
    );
    assert_eq!(
        canonical_upstream("https://example.com/a/b.git/"),
        "https://example.com/a/b.git",
        "trailing slash trimmed"
    );

    let suite = suite!();
    let root = suite.scenario("coerce").seed(fixtures!("workspace"));
    let catalog = load_catalog(&root.path().join("catalog.yaml")).expect("catalog loads");
    let mut lock = CatalogLock::default();
    let mut tags = BTreeMap::new();
    tags.insert(
        "v1.0.0".to_owned(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
    );
    let mut releases = BTreeMap::new();
    releases.insert(
        "v1.0.0".to_owned(),
        LockedRelease {
            name: None,
            assets: BTreeMap::new(),
        },
    );
    let mut entry = LockedRepo {
        repo_id: None,
        upstream: catalog.repos["alpha"].entry.upstream.clone(),
        default_branch: None,
        checkout_rev: None,
        branches: BTreeMap::new(),
        tags: LockedTags::summary_from(&tags),
        releases: LockedReleases::summary_from(&releases, Some("v1.0.0".to_owned())),
        provisioned: None,
        status: RepoLockStatus::Active,
    };
    lock.repos.insert("alpha".to_owned(), entry.clone());
    write_lockfile_atomic(&lockfile_path(&catalog.root_dir), &lock).expect("writes summary lock");

    let tag_err = lock_catalog(&catalog, Some(LockRefsMode::Full), LockWriteMode::CheckOnly)
        .expect_err("non-empty tag summary rejects expansion to full");
    assert_eq!(tag_err.code(), "soro.sdk.io", "tag expansion error code");

    entry.tags = LockedTags::default();
    lock.repos.insert("alpha".to_owned(), entry);
    write_lockfile_atomic(&lockfile_path(&catalog.root_dir), &lock)
        .expect("writes release summary lock");
    let rel_err = lock_catalog(&catalog, Some(LockRefsMode::Full), LockWriteMode::CheckOnly)
        .expect_err("non-empty release summary rejects expansion to full");
    assert_eq!(
        rel_err.code(),
        "soro.sdk.io",
        "release expansion error code"
    );
}

#[cfg(all(feature = "git", feature = "tasks"))]
mod phase6_hardening_tests {
    use std::collections::{BTreeMap, BTreeSet};

    use soro_core::{
        CatalogLock, LockedReleases, LockedRepo, LockedTags, RepoLockStatus, load_catalog,
    };
    use soro_sdk::{
        CatalogFinding, ChildSpec, EnvPolicy, FindingSeverity, RepoFilter, SdkError, SyncRequest,
        check_pre_push_freshness, check_pre_push_freshness_with_cached, lockfile_path,
        probe_live_branch_tips, read_lockfile, run_child_bounded, sync_catalog,
        write_lockfile_atomic,
    };

    use crate::common::{
        read_text, stage_conflicting_submodule_swap_workspace,
        stage_mixed_sync_and_probe_workspace, stage_swapped_submodule_failure_workspace,
        temp_workspace,
    };

    #[tokio::test]
    async fn mixed_sync_aggregates_failures_and_persists_successful_repos() {
        let (dir, _) = stage_mixed_sync_and_probe_workspace();
        let catalog = load_catalog(&dir.path().join("catalog.yaml")).expect("loads mixed catalog");

        let mut seed_lock = CatalogLock::default();
        seed_lock.repos.insert(
            "bad_a".to_owned(),
            LockedRepo {
                repo_id: None,
                upstream: catalog.repos["bad_a"].entry.upstream.clone(),
                default_branch: None,
                checkout_rev: Some("1111111111111111111111111111111111111111".to_owned()),
                branches: BTreeMap::new(),
                tags: LockedTags::default(),
                releases: LockedReleases::default(),
                provisioned: None,
                status: RepoLockStatus::Active,
            },
        );
        let lock_path = lockfile_path(&catalog.root_dir);
        write_lockfile_atomic(&lock_path, &seed_lock).expect("writes seed lock");

        let err = sync_catalog(
            &catalog,
            &SyncRequest {
                filter: RepoFilter::default(),
                dry_run: false,
                locked: false,
                run_hooks: false,
            },
        )
        .await
        .expect_err("mixed sync returns aggregated error");
        assert_eq!(
            err.code(),
            "soro.sdk.sync_partial_failure",
            "partial failure code"
        );
        let msg = err.to_string();
        let first_pos = msg.find("bad_a:").expect("reports bad_a");
        let second_pos = msg.find("bad_b:").expect("reports bad_b");
        assert!(first_pos < second_pos, "errors keep catalog order");

        let persisted = read_lockfile(&lock_path)
            .expect("reads persisted lock")
            .expect("lock written");
        assert!(
            persisted.repos["good"].checkout_rev.is_some(),
            "successful repo head persisted"
        );
        assert_eq!(
            persisted.repos["bad_a"].checkout_rev.as_deref(),
            Some("1111111111111111111111111111111111111111"),
            "failed repo keeps previous lock rev"
        );
    }

    fn build_probe_lock(catalog: &soro_core::ResolvedCatalog) -> CatalogLock {
        let mut lock = CatalogLock::default();
        for key in ["good", "bad_a"] {
            lock.repos.insert(
                key.to_owned(),
                LockedRepo {
                    repo_id: None,
                    upstream: catalog.repos[key].entry.upstream.clone(),
                    default_branch: None,
                    checkout_rev: None,
                    branches: BTreeMap::from([
                        (
                            "main".to_owned(),
                            "0000000000000000000000000000000000000000".to_owned(),
                        ),
                        (
                            "deleted-branch".to_owned(),
                            "2222222222222222222222222222222222222222".to_owned(),
                        ),
                    ]),
                    tags: LockedTags::default(),
                    releases: LockedReleases::default(),
                    provisioned: None,
                    status: RepoLockStatus::Active,
                },
            );
        }
        lock
    }

    #[tokio::test]
    async fn live_probe_uses_exact_ref_patterns_and_surfaces_probe_failures() {
        let (dir, _) = stage_mixed_sync_and_probe_workspace();
        let mut catalog =
            load_catalog(&dir.path().join("catalog.yaml")).expect("loads probe catalog");
        let _ = sync_catalog(
            &catalog,
            &SyncRequest {
                filter: RepoFilter::builder()
                    .only_repos(&["good".to_owned()])
                    .build(),
                dry_run: false,
                locked: false,
                run_hooks: false,
            },
        )
        .await
        .expect("syncs good repo");

        let mut lock = build_probe_lock(&catalog);
        let selected: BTreeSet<String> = ["good".to_owned(), "bad_a".to_owned()].into();
        let report = probe_live_branch_tips(&catalog, &lock, &selected).await;

        assert_eq!(
            report.live_branches["good"]
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["main".to_owned()],
            "exact pattern excludes feature/main"
        );
        assert!(
            report.failures.iter().any(|f| {
                f.repo_key == "bad_a"
                    && !f.used_cached_tips
                    && f.severity() == FindingSeverity::Error
            }),
            "unreachable repo without checkout emits error failure"
        );

        let freshness = check_pre_push_freshness(&catalog, &lock, &report.live_branches);
        assert!(
            freshness.iter().any(|f| matches!(
                f,
                CatalogFinding::MirrorBehind {
                    repo_key,
                    branch,
                    mirror_oid: _,
                    upstream_oid,
                } if repo_key == "good" && branch == "deleted-branch" && upstream_oid == "<deleted>"
            )),
            "deleted upstream branch is surfaced"
        );

        catalog.repos.get_mut("good").expect("good").entry.upstream =
            dir.path().join("gone.git").display().to_string();
        let cached_report =
            probe_live_branch_tips(&catalog, &lock, &BTreeSet::from(["good".to_owned()])).await;
        assert!(
            cached_report.cached_keys.contains("good"),
            "cached_keys tracks fallback repo"
        );
        assert!(
            cached_report.failures.iter().any(|f| {
                f.repo_key == "good"
                    && f.used_cached_tips
                    && f.severity() == FindingSeverity::Warning
            }),
            "unreachable repo with local checkout warns and uses cached tips"
        );

        let cached_freshness = check_pre_push_freshness_with_cached(
            &catalog,
            &lock,
            &cached_report.live_branches,
            &cached_report.cached_keys,
        );
        assert!(
            !cached_freshness.iter().any(|f| matches!(
                f,
                CatalogFinding::MirrorBehind {
                    repo_key: _,
                    branch: _,
                    mirror_oid: _,
                    upstream_oid,
                } if upstream_oid == "<deleted>"
            )),
            "cached fallback does not fabricate deleted branch errors"
        );

        lock.repos.get_mut("bad_a").expect("bad_a").status = RepoLockStatus::UpstreamDeleted;
        let deleted_report =
            probe_live_branch_tips(&catalog, &lock, &BTreeSet::from(["bad_a".to_owned()])).await;
        assert!(
            deleted_report.failures.is_empty(),
            "known UpstreamDeleted repo is skipped by live probe"
        );
    }

    #[tokio::test]
    async fn run_child_sets_truncated_flag_when_output_exceeds_cap() {
        let dir = temp_workspace();
        let empty_env = BTreeMap::new();
        let trunc = run_child_bounded(
            &ChildSpec::builder()
                .program("sh")
                .args(&["-c".to_owned(), "printf '0123456789'".to_owned()])
                .cwd(dir.path())
                .env(&empty_env)
                .env_policy(EnvPolicy::InheritOverlay)
                .max_output_bytes(4)
                .build(),
        )
        .await
        .expect("bounded child runs");
        assert!(
            trunc.truncated,
            "truncated flag set when output exceeds cap"
        );
    }

    #[tokio::test]
    async fn swapped_failed_submodules_preserve_prior_gitmodules_by_name() {
        let dir = stage_swapped_submodule_failure_workspace();
        let catalog =
            load_catalog(&dir.path().join("catalog.yaml")).expect("loads swapped catalog");

        let err = sync_catalog(
            &catalog,
            &SyncRequest {
                filter: RepoFilter::default(),
                dry_run: false,
                locked: false,
                run_hooks: false,
            },
        )
        .await
        .expect_err("both swapped submodules fail to sync");
        assert_eq!(
            err.code(),
            "soro.sdk.sync_partial_failure",
            "returns partial failure error"
        );

        let gm_text = read_text(&dir.path().join(".gitmodules"));
        let parsed = soro_git::parse_gitmodules(&dir.path().join(".gitmodules"), &gm_text)
            .expect("parses preserved gitmodules");
        assert_eq!(
            parsed.len(),
            4,
            "persists good submodule, both swapped entries, and legacy path entry"
        );
        assert_eq!(parsed["repos/good"].name, "good");
        assert_eq!(parsed["repos/slot-a"].name, "bad_a");
        assert_eq!(
            parsed["repos/slot-a"].url,
            "https://github.com/acme/old-bad-a.git"
        );
        assert_eq!(parsed["repos/slot-b"].name, "bad_b");
        assert_eq!(
            parsed["repos/slot-b"].url,
            "https://github.com/acme/old-bad-b.git"
        );
        assert_eq!(parsed["repos/legacy_mod"].name, "legacy-name");
        assert_eq!(
            parsed["repos/legacy_mod"].url,
            "https://github.com/acme/legacy-mod.git"
        );
    }

    #[tokio::test]
    async fn conflicting_submodule_swap_reports_error_and_keeps_gitmodules_intact() {
        let dir = stage_conflicting_submodule_swap_workspace();
        let gm_path = dir.path().join(".gitmodules");
        let before = read_text(&gm_path);
        let catalog =
            load_catalog(&dir.path().join("catalog.yaml")).expect("loads conflict catalog");

        let err = sync_catalog(
            &catalog,
            &SyncRequest {
                filter: RepoFilter::default(),
                dry_run: false,
                locked: false,
                run_hooks: false,
            },
        )
        .await
        .expect_err("failed submodule colliding with succeeded path errors");
        assert_eq!(
            err.code(),
            "soro.sdk.sync_partial_failure",
            "returns partial failure error"
        );
        let failures = if let SdkError::SyncPartialFailure { failures } = err {
            failures
        } else {
            Vec::from([err.to_string()])
        };
        assert_eq!(
            failures.last().map(String::as_str),
            Some(
                format!(
                    ".gitmodules: io error at {}: cannot preserve failed submodule `bad_a` at `repos/slot-a`: path is occupied by `good`",
                    gm_path.display()
                )
                .as_str()
            ),
            "surfaces path conflict instead of silently dropping prior entry"
        );
        assert_eq!(
            read_text(&gm_path),
            before,
            "leaves .gitmodules untouched on path conflict"
        );
    }
}
