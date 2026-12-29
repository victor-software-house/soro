//! Two-pool async scheduler for network, per-host, and local Git work.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    thread::available_parallelism,
};

use soro_core::ConcurrencyConfig;
use tokio::sync::Semaphore;

/// Bounded scheduler separating network, per-host, and local work.
#[derive(Debug)]
pub struct WorkScheduler {
    limits: ConcurrencyConfig,
    network: Arc<Semaphore>,
    local: Arc<Semaphore>,
    per_host: Mutex<BTreeMap<String, Arc<Semaphore>>>,
}

impl WorkScheduler {
    /// Builds a scheduler using this host's CPU count for `0` limits.
    #[must_use]
    pub fn from_config(config: ConcurrencyConfig) -> Self {
        let cores = available_parallelism().map_or(2, usize::from);
        Self::from_config_with_cores(config, cores)
    }

    /// Builds a scheduler with a fixed CPU count for tests.
    #[must_use]
    pub fn from_config_with_cores(config: ConcurrencyConfig, cores: usize) -> Self {
        let limits = config.resolved(cores);
        Self {
            limits,
            network: Arc::new(Semaphore::new(limits.network.max(1))),
            local: Arc::new(Semaphore::new(limits.local.max(1))),
            per_host: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns the active pool limits.
    #[must_use]
    pub const fn limits(&self) -> ConcurrencyConfig {
        self.limits
    }

    /// Runs a network task under the network and per-host caps.
    pub async fn run_network<F, T>(&self, host: &str, fut: F) -> T
    where
        F: Future<Output = T>,
    {
        let host_sem = self.host_semaphore(host);
        let _net_permit = self.network.acquire().await;
        let _host_permit = match host_sem.as_ref() {
            Some(sem) => Some(sem.acquire().await),
            None => None,
        };
        fut.await
    }

    /// Runs a local Git or task future under the local cap.
    pub async fn run_local<F, T>(&self, fut: F) -> T
    where
        F: Future<Output = T>,
    {
        let _permit = self.local.acquire().await;
        fut.await
    }

    fn host_semaphore(&self, host: &str) -> Option<Arc<Semaphore>> {
        if self.limits.per_host == 0 {
            return None;
        }
        let key = host.to_ascii_lowercase();
        let sem = Arc::clone(
            self.per_host
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(key)
                .or_insert_with(|| Arc::new(Semaphore::new(self.limits.per_host))),
        );
        Some(sem)
    }
}
