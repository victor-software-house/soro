//! On-disk bounded warm freshness cache backed by `unixd::cache`.

use std::{collections::BTreeSet, path::Path, sync::Mutex, time::Duration};

use unixd::cache::{Cache, Key, KeyBuilder, Limits as CacheLimits, Lookup, Policy};

use crate::{error::DaemonError, protocol::WarmEntry};

const CACHE_SCHEMA_VERSION: u32 = 1;

/// Bounded on-disk warm cache storing recent upstream branch snapshots.
#[derive(Debug)]
pub struct WarmStore {
    cache: Cache,
    policy: Policy,
    known_keys: Mutex<BTreeSet<String>>,
}

impl WarmStore {
    /// Opens or creates a bounded warm cache at `cache_dir`.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::Cache`] if opening or validating `cache_dir`
    /// fails.
    pub fn open(
        cache_dir: &Path,
        fresh_horizon: Duration,
        stale_horizon: Duration,
    ) -> Result<Self, DaemonError> {
        let cache = Cache::open(cache_dir, CACHE_SCHEMA_VERSION, CacheLimits::default()).map_err(
            |err| DaemonError::Cache {
                reason: err.to_string(),
            },
        )?;
        Ok(Self {
            cache,
            policy: Policy::new(fresh_horizon, stale_horizon),
            known_keys: Mutex::new(BTreeSet::new()),
        })
    }

    /// Stores `entry` under `entry.repo_key` with atomic barrier-ordered write.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::Cache`] if locking or writing fails.
    pub fn put(&self, entry: &WarmEntry) -> Result<(), DaemonError> {
        let key = build_key(&entry.repo_key)?;
        let guard = self.cache.lock(&key).map_err(|err| DaemonError::Cache {
            reason: err.to_string(),
        })?;
        guard
            .store(entry, self.policy)
            .map_err(|err| DaemonError::Cache {
                reason: err.to_string(),
            })?;
        if let Ok(mut keys) = self.known_keys.lock() {
            keys.insert(entry.repo_key.clone());
        }
        Ok(())
    }

    /// Looks up a fresh or stale warm entry for `repo_key`.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::Cache`] if reading or decoding fails.
    pub fn get(&self, repo_key: &str) -> Result<Option<WarmEntry>, DaemonError> {
        let key = build_key(repo_key)?;
        match self
            .cache
            .lookup::<WarmEntry>(&key)
            .map_err(|err| DaemonError::Cache {
                reason: err.to_string(),
            })? {
            Lookup::Fresh(cached) | Lookup::Stale(cached) => Ok(Some(cached.value)),
            Lookup::Miss => Ok(None),
        }
    }

    /// Looks up a warm entry for `repo_key` only when it is still within the
    /// fresh horizon.
    ///
    /// # Errors
    ///
    /// Returns [`DaemonError::Cache`] if reading or decoding fails.
    pub fn get_fresh(&self, repo_key: &str) -> Result<Option<WarmEntry>, DaemonError> {
        let key = build_key(repo_key)?;
        match self
            .cache
            .lookup::<WarmEntry>(&key)
            .map_err(|err| DaemonError::Cache {
                reason: err.to_string(),
            })? {
            Lookup::Fresh(cached) => Ok(Some(cached.value)),
            Lookup::Stale(_) | Lookup::Miss => Ok(None),
        }
    }

    /// Returns the number of keys stored during this daemon's lifetime.
    #[must_use]
    pub fn cached_count(&self) -> usize {
        self.known_keys.lock().map_or(0, |keys| keys.len())
    }
}

fn build_key(repo_key: &str) -> Result<Key, DaemonError> {
    Key::builder("repo-state")
        .part("repo", repo_key)
        .map_err(|err| DaemonError::Cache {
            reason: err.to_string(),
        })
        .map(KeyBuilder::build)
}
