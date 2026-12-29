//! Integration tests for daemon lock, socket RPC, peer auth, caps, and units.

use std::{io::Error as IoError, path::PathBuf};

use rstest::rstest;
use soro_core::DaemonConfig;
use soro_daemon::{
    DaemonError, PROTOCOL_VERSION, lifecycle_from_config, limits_from_config, protocol,
};

#[rstest]
fn protocol_and_config_conversions_preserve_bounds() {
    assert_eq!(protocol().get(), PROTOCOL_VERSION, "protocol version");
    let cfg = DaemonConfig::default();
    let limits = limits_from_config(&cfg);
    let lifecycle = lifecycle_from_config(&cfg);
    assert_eq!(
        limits.max_frame_bytes, cfg.max_frame_bytes,
        "max frame bytes propagated"
    );
    assert_eq!(
        lifecycle.idle_timeout.as_secs(),
        cfg.idle_secs,
        "idle timeout propagated"
    );
    let zero_idle = lifecycle_from_config(&DaemonConfig {
        idle_secs: 0,
        ..DaemonConfig::default()
    });
    assert_eq!(
        zero_idle.idle_timeout.as_secs(),
        0,
        "zero idle_secs disables idle exit"
    );
    assert_eq!(
        DaemonError::AlreadyRunning {
            lock_path: PathBuf::from("/tmp/daemon.lock")
        }
        .code(),
        "soro.daemon.already_running",
        "already running error code"
    );
    assert_eq!(
        DaemonError::PeerRejected.code(),
        "soro.daemon.peer_rejected",
        "peer rejected error code"
    );
    assert_eq!(
        DaemonError::Unavailable {
            reason: "down".to_owned()
        }
        .code(),
        "soro.daemon.unavailable",
        "unavailable code"
    );
    assert_eq!(
        DaemonError::UnsafePath {
            path: PathBuf::from("/tmp/x")
        }
        .code(),
        "soro.daemon.unsafe_path",
        "unsafe path code"
    );
    assert_eq!(
        DaemonError::FrameTooLarge { limit: 64 }.code(),
        "soro.daemon.frame_too_large",
        "frame too large code"
    );
    assert_eq!(
        DaemonError::Protocol {
            reason: "bad".to_owned()
        }
        .code(),
        "soro.daemon.protocol",
        "protocol code"
    );
    assert_eq!(
        DaemonError::Remote {
            fault_code: "E".to_owned(),
            message: "m".to_owned(),
        }
        .code(),
        "soro.daemon.remote",
        "remote code"
    );
    assert_eq!(
        DaemonError::Cache {
            reason: "c".to_owned()
        }
        .code(),
        "soro.daemon.cache",
        "cache code"
    );
    assert_eq!(
        DaemonError::Service {
            reason: "s".to_owned()
        }
        .code(),
        "soro.daemon.service",
        "service code"
    );
    assert_eq!(
        DaemonError::Io {
            path: PathBuf::from("/tmp/y"),
            source: IoError::other("io"),
        }
        .code(),
        "soro.daemon.io",
        "io code"
    );
}

#[cfg(all(feature = "client", feature = "server"))]
mod live_daemon {
    use std::{collections::BTreeMap, path::PathBuf, time::Duration};

    use insta::assert_snapshot;
    use rstest::rstest;
    use soro_daemon::{
        BoundDaemon, DaemonClient, DaemonServerConfig, Limits, PeerPolicy, PrePushCheckResult,
        ServiceSpec, WarmEntry, render_launchd_plist, render_systemd_units,
    };
    use tokio::task::{self, spawn_blocking};

    use crate::common::temp_runtime;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_enforces_flock_serves_rpc_warm_cache_and_drains_cleanly() {
        let dir = temp_runtime();
        let runtime_dir = dir.path().join("run");
        let cache_dir = dir.path().join("cache");

        let bound = BoundDaemon::bind(
            DaemonServerConfig::builder()
                .runtime_dir(runtime_dir.clone())
                .cache_dir(cache_dir.clone())
                .build(),
        )
        .expect("binds daemon");
        let socket_path = bound.socket_path().to_path_buf();

        let dup_err = BoundDaemon::bind(
            DaemonServerConfig::builder()
                .runtime_dir(runtime_dir.clone())
                .cache_dir(cache_dir.clone())
                .build(),
        )
        .expect_err("second instance rejected by flock");
        assert_eq!(
            dup_err.code(),
            "soro.daemon.already_running",
            "duplicate daemon code"
        );

        let server_task = task::spawn(async move { bound.serve().await });

        let socket_for_rpc = socket_path.clone();
        let (pong, status, stored, fetched, fresh, stale, unknown) = spawn_blocking(move || {
            let client = DaemonClient::new(&socket_for_rpc);
            let pong = client.ping().expect("ping succeeds");
            let stored = client
                .put_warm_entry(WarmEntry {
                    repo_key: "alpha".to_owned(),
                    default_branch: Some("main".to_owned()),
                    branches: BTreeMap::from([(
                        "main".to_owned(),
                        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                    )]),
                    updated_at_epoch_secs: 1_798_500_000,
                })
                .expect("stores warm entry");
            let status = client.status().expect("status succeeds");
            let fetched = client
                .get_warm_entry("alpha")
                .expect("gets warm entry")
                .expect("entry present");
            let fresh = client
                .pre_push_check("alpha", "main", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                .expect("fresh check succeeds");
            let stale = client
                .pre_push_check("alpha", "main", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
                .expect("stale check succeeds");
            let unknown = client
                .pre_push_check(
                    "missing",
                    "main",
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                )
                .expect("unknown check succeeds");
            client.shutdown().expect("shutdown RPC succeeds");
            (pong, status, stored, fetched, fresh, stale, unknown)
        })
        .await
        .expect("blocking RPC thread joined");

        assert_eq!(pong, 1, "pong protocol version");
        assert_eq!(stored, "alpha", "stored repo key");
        assert_eq!(status.cached_entries, 1, "status reports cached count");
        assert_eq!(
            fetched.default_branch.as_deref(),
            Some("main"),
            "warm entry round-tripped"
        );
        assert!(
            matches!(fresh, PrePushCheckResult::Fresh { oid: _ }),
            "matching OID is fresh"
        );
        assert!(
            matches!(
                stale,
                PrePushCheckResult::Stale {
                    cached_oid: _,
                    expected_oid: _
                }
            ),
            "mismatched OID is stale"
        );
        assert_eq!(unknown, PrePushCheckResult::Unknown, "missing key unknown");

        server_task
            .await
            .expect("server task joined")
            .expect("daemon drained cleanly");
        assert!(!socket_path.exists(), "socket removed after clean shutdown");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_rejects_oversized_frame_and_mismatched_peer_uid() {
        let dir = temp_runtime();
        let runtime_dir = dir.path().join("run");
        let cache_dir = dir.path().join("cache");

        let tiny_limits = Limits {
            max_frame_bytes: 64,
            ..Limits::default()
        };

        let bound = BoundDaemon::bind(
            DaemonServerConfig::builder()
                .runtime_dir(runtime_dir)
                .cache_dir(cache_dir)
                .limits(tiny_limits)
                .peer_policy(PeerPolicy::Uid(u32::MAX - 1))
                .build(),
        )
        .expect("binds daemon");
        let socket_path = bound.socket_path().to_path_buf();
        let shutdown = bound.shutdown_handle();
        let server_task = task::spawn(async move { bound.serve().await });

        let socket_for_test = socket_path.clone();
        let (oversize_code, peer_err) = spawn_blocking(move || {
            let tiny_client = DaemonClient::new(&socket_for_test)
                .with_limits(tiny_limits)
                .with_deadline(Duration::from_secs(2));
            let oversize = tiny_client
                .put_warm_entry(WarmEntry {
                    repo_key: "oversized-repo-key-exceeding-64-byte-frame-limit".to_owned(),
                    default_branch: Some("main".to_owned()),
                    branches: BTreeMap::new(),
                    updated_at_epoch_secs: 1,
                })
                .expect_err("oversized frame rejected");

            let normal_client =
                DaemonClient::new(&socket_for_test).with_deadline(Duration::from_secs(2));
            let peer_err = normal_client
                .ping()
                .expect_err("mismatched peer UID rejected");

            (oversize.code(), peer_err)
        })
        .await
        .expect("blocking join");

        assert_eq!(
            oversize_code, "soro.daemon.frame_too_large",
            "frame cap enforced"
        );
        assert!(
            matches!(
                peer_err.code(),
                "soro.daemon.protocol" | "soro.daemon.peer_rejected" | "soro.daemon.unavailable"
            ),
            "peer rejection drops connection cleanly"
        );

        shutdown.request();
        server_task
            .await
            .expect("server joined")
            .expect("daemon exited cleanly");
    }

    #[rstest]
    fn renders_systemd_units_and_launchd_plist_snapshots() {
        let spec = ServiceSpec::builder()
            .program(PathBuf::from("/usr/local/bin/soro"))
            .socket_path(PathBuf::from("/run/user/1000/soro/soro-v1.sock"))
            .stdout_log(PathBuf::from("/var/log/soro/soro-daemon.out.log"))
            .stderr_log(PathBuf::from("/var/log/soro/soro-daemon.err.log"))
            .working_dir(PathBuf::from("/workspace"))
            .env(BTreeMap::from([("SORO_LOG".to_owned(), "info".to_owned())]))
            .build();

        let systemd = render_systemd_units(&spec).expect("renders systemd units");
        assert_snapshot!("systemd_socket_unit", systemd.socket_unit);
        assert_snapshot!("systemd_service_unit", systemd.service_unit);

        let plist = render_launchd_plist(&spec).expect("renders launchd plist");
        assert_snapshot!("launchd_plist", plist);
    }
}
