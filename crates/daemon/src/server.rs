//! Event-driven `unixd` server with `flock`, private sockets, peer checks, and
//! graceful drain.

use std::{
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    process,
    sync::Arc,
    time::Duration,
};

use bok::Builder;
use soro_core::DaemonConfig;
use tokio::task::spawn_blocking;
use unixd::{
    AsyncRpcHandler, AsyncRpcServer, InstanceLock, Lifecycle, Limits, LockError, PeerPolicy,
    Shutdown,
    os::{
        private::{PathError, ensure_private_dir, remove_if_present},
        socket::{SocketProbe, bind_private_socket, probe_socket},
    },
    service::{ActivationError, DEFAULT_SOCKET_NAME, adopt_named_listeners},
};

use crate::{
    cache::WarmStore,
    error::DaemonError,
    protocol::{
        DaemonRequest, DaemonResponse, DaemonStatus, PrePushCheckResult, lifecycle_from_config,
        limits_from_config,
    },
    service::soro_service,
};

const DEFAULT_FRESH_HORIZON: Duration = Duration::from_secs(300);
const DEFAULT_STALE_HORIZON: Duration = Duration::from_secs(3600);

/// Settings for binding and running a `soro-daemon` instance.
#[derive(Debug, Builder)]
pub struct DaemonServerConfig {
    /// Private `0700` directory storing `daemon.lock` and the Unix socket.
    pub runtime_dir: PathBuf,
    /// Directory storing the bounded warm cache.
    pub cache_dir: PathBuf,
    /// Frame limits and phase deadlines.
    #[bok(default)]
    pub limits: Limits,
    /// Idle exit and shutdown drain deadlines.
    #[bok(default)]
    pub lifecycle: Lifecycle,
    /// Peer credential check policy applied before reading any frame.
    #[bok(default = PeerPolicy::SameUid)]
    pub peer_policy: PeerPolicy,
    /// Freshness horizon for warm cache entries.
    #[bok(default = DEFAULT_FRESH_HORIZON)]
    pub fresh_horizon: Duration,
    /// Stale-if-error horizon for warm cache entries.
    #[bok(default = DEFAULT_STALE_HORIZON)]
    pub stale_horizon: Duration,
}

impl DaemonServerConfig {
    /// Builds server settings from `soro_core::DaemonConfig` and directories.
    #[must_use]
    pub fn from_core(config: &DaemonConfig, runtime_dir: PathBuf, cache_dir: PathBuf) -> Self {
        Self::builder()
            .runtime_dir(runtime_dir)
            .cache_dir(cache_dir)
            .limits(limits_from_config(config))
            .lifecycle(lifecycle_from_config(config))
            .build()
    }
}

/// Bound daemon resources ready to serve until shutdown.
#[derive(Debug)]
pub struct BoundDaemon {
    lock: InstanceLock,
    listener: UnixListener,
    socket_path: PathBuf,
    owns_socket: bool,
    store: Arc<WarmStore>,
    config: DaemonServerConfig,
    shutdown: Arc<Shutdown>,
}

impl BoundDaemon {
    /// Acquires the exclusive `flock` instance lock, opens the warm cache, and
    /// binds a private `0600` Unix socket inside the verified `0700` runtime
    /// directory.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::AlreadyRunning`] if another instance holds the
    /// lock, [`DaemonError::UnsafePath`] if directory or socket ownership is
    /// unsafe, or [`DaemonError::Cache`] / [`DaemonError::Io`] on setup errors.
    pub fn bind(config: DaemonServerConfig) -> Result<Self, DaemonError> {
        ensure_private_dir(&config.runtime_dir)
            .map_err(|err| map_path_error(err, &config.runtime_dir))?;

        let lock_path = config.runtime_dir.join("daemon.lock");
        let lock = InstanceLock::try_acquire(&lock_path).map_err(|err| match err {
            LockError::AlreadyHeld => DaemonError::AlreadyRunning {
                lock_path: lock_path.clone(),
            },
            LockError::UnsafePath => DaemonError::UnsafePath {
                path: lock_path.clone(),
            },
            LockError::Io(source) => DaemonError::Io {
                path: lock_path.clone(),
                source,
            },
            _ => DaemonError::Unavailable {
                reason: err.to_string(),
            },
        })?;

        let (listener, socket_path, owns_socket) = acquire_listener(&config)?;
        let store = Arc::new(WarmStore::open(
            &config.cache_dir,
            config.fresh_horizon,
            config.stale_horizon,
        )?);

        Ok(Self {
            lock,
            listener,
            socket_path,
            owns_socket,
            store,
            config,
            shutdown: Arc::new(Shutdown::new()),
        })
    }

    /// Returns the bound Unix socket path.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the path of the active instance lock.
    #[must_use]
    pub fn lock_path(&self) -> &Path {
        self.lock.path()
    }

    /// Returns a handle that triggers graceful shutdown drain.
    #[must_use]
    pub fn shutdown_handle(&self) -> Arc<Shutdown> {
        Arc::clone(&self.shutdown)
    }

    /// Runs the event-driven RPC server until signaled, requested via
    /// [`DaemonRequest::Shutdown`], or idle timeout expires.
    ///
    /// Keeps the `InstanceLock` active for the entire lifetime and removes the
    /// socket file after draining.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::Io`] on fatal socket accept errors.
    pub async fn serve(self) -> Result<(), DaemonError> {
        let handler = DaemonHandler {
            store: self.store,
            shutdown: Arc::clone(&self.shutdown),
            max_frame_bytes: self.config.limits.max_frame_bytes,
            socket_path: self.socket_path.display().to_string(),
        };
        let server = AsyncRpcServer::new(handler, crate::protocol(), self.config.limits)
            .with_peer_policy(self.config.peer_policy);
        let result = server
            .serve_std(self.listener, self.config.lifecycle, &self.shutdown)
            .await
            .map_err(|source| DaemonError::Io {
                path: self.socket_path.clone(),
                source,
            });
        if self.owns_socket {
            let _ = remove_if_present(&self.socket_path);
        }
        drop(self.lock);
        result
    }
}

#[derive(Clone)]
struct DaemonHandler {
    store: Arc<WarmStore>,
    shutdown: Arc<Shutdown>,
    max_frame_bytes: usize,
    socket_path: String,
}

impl DaemonHandler {
    fn handle_sync(&self, request: DaemonRequest) -> Result<DaemonResponse, DaemonError> {
        match request {
            DaemonRequest::Ping => Ok(DaemonResponse::Pong {
                protocol: crate::PROTOCOL_VERSION,
            }),
            DaemonRequest::Status => Ok(DaemonResponse::Status(DaemonStatus {
                pid: process::id(),
                protocol: crate::PROTOCOL_VERSION,
                cached_entries: self.store.cached_count(),
                max_frame_bytes: self.max_frame_bytes,
                socket_path: self.socket_path.clone(),
            })),
            DaemonRequest::PutWarmEntry { entry } => {
                let key = entry.repo_key.clone();
                self.store.put(&entry)?;
                Ok(DaemonResponse::Stored { repo_key: key })
            }
            DaemonRequest::GetWarmEntry { repo_key } => {
                let entry = self.store.get(&repo_key)?;
                Ok(DaemonResponse::WarmEntry { entry })
            }
            DaemonRequest::PrePushCheck {
                repo_key,
                branch,
                expected_oid,
            } => {
                let verdict = match self
                    .store
                    .get_fresh(&repo_key)?
                    .and_then(|entry| entry.branches.get(&branch).cloned())
                {
                    None => PrePushCheckResult::Unknown,
                    Some(cached_oid) if cached_oid == expected_oid => {
                        PrePushCheckResult::Fresh { oid: cached_oid }
                    }
                    Some(cached_oid) => PrePushCheckResult::Stale {
                        cached_oid,
                        expected_oid,
                    },
                };
                Ok(DaemonResponse::PrePush(verdict))
            }
            DaemonRequest::Shutdown => {
                self.shutdown.request();
                Ok(DaemonResponse::Stopping)
            }
        }
    }
}

impl AsyncRpcHandler for DaemonHandler {
    type Request = DaemonRequest;
    type Response = DaemonResponse;
    type Error = DaemonError;

    fn handle(
        &self,
        request: Self::Request,
    ) -> impl Future<Output = Result<Self::Response, Self::Error>> + Send {
        let handler = self.clone();
        async move {
            spawn_blocking(move || handler.handle_sync(request))
                .await
                .map_err(|err| DaemonError::Protocol {
                    reason: format!("daemon handler task failed: {err}"),
                })?
        }
    }
}

fn acquire_listener(
    config: &DaemonServerConfig,
) -> Result<(UnixListener, PathBuf, bool), DaemonError> {
    match adopt_named_listeners(&[DEFAULT_SOCKET_NAME]) {
        Ok(sockets) => {
            if let Some(activated) = sockets.into_iter().next() {
                let path = soro_service().socket_path().unwrap_or_else(|_| {
                    config
                        .runtime_dir
                        .join(format!("soro-{}.sock", crate::protocol()))
                });
                return Ok((activated.listener, path, false));
            }
        }
        Err(ActivationError::NotActivated | ActivationError::SocketNotFound(_)) => {}
        Err(ActivationError::UnsafePath) => {
            return Err(DaemonError::UnsafePath {
                path: config.runtime_dir.clone(),
            });
        }
        Err(err) => {
            return Err(DaemonError::Service {
                reason: err.to_string(),
            });
        }
    }

    let socket_path = config
        .runtime_dir
        .join(format!("soro-{}.sock", crate::protocol()));
    match probe_socket(&socket_path).map_err(|err| map_path_error(err, &socket_path))? {
        SocketProbe::Absent => {}
        SocketProbe::Stale => {
            remove_if_present(&socket_path).map_err(|source| DaemonError::Io {
                path: socket_path.clone(),
                source,
            })?;
        }
        SocketProbe::Live => {
            return Err(DaemonError::AlreadyRunning {
                lock_path: socket_path,
            });
        }
    }
    let listener =
        bind_private_socket(&socket_path).map_err(|err| map_path_error(err, &socket_path))?;
    Ok((listener, socket_path, true))
}

fn map_path_error(err: PathError, path: &Path) -> DaemonError {
    match err {
        PathError::Io(source) => DaemonError::Io {
            path: path.to_path_buf(),
            source,
        },
        PathError::UnsafePath | _ => DaemonError::UnsafePath {
            path: path.to_path_buf(),
        },
    }
}
