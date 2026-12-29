//! Deterministic `catalog.lock` schema, BLAKE3 digests, and TOML codec.

use std::{collections::BTreeMap, fmt::Write as _};

use blake3::Hasher;
use bok::EnumStr;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Current supported `catalog.lock` schema version.
pub const LOCK_SCHEMA_VERSION: u32 = 1;

/// Lifecycle state recorded for one entry in `catalog.lock`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum RepoLockStatus {
    /// Upstream exists and mirrors cleanly.
    #[default]
    Active,
    /// Upstream returned gone/deleted; mirror is preserved.
    UpstreamDeleted,
    /// One or more tracked mirror refs diverged from upstream.
    Diverged,
}

/// Compact summary for tags when `lock_refs` is `summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagSummary {
    /// Total matched tags.
    pub count: usize,
    /// Hex-encoded BLAKE3 digest over sorted `tag=oid\n` lines.
    pub digest: String,
}

/// Locked tag state (`summary` default or `full` tag-to-commit map).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockedTags {
    /// Compact count and BLAKE3 digest.
    Summary(TagSummary),
    /// Full sorted tag-to-hash map.
    Full(BTreeMap<String, String>),
}

impl Default for LockedTags {
    fn default() -> Self {
        Self::summary_from(&BTreeMap::new())
    }
}

impl LockedTags {
    /// Builds a deterministic summary from matched `tag -> oid` entries.
    #[must_use]
    pub fn summary_from(tags: &BTreeMap<String, String>) -> Self {
        Self::Summary(TagSummary {
            count: tags.len(),
            digest: hash_kv_lines(tags.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        })
    }

    /// Builds a full tag map from matched `tag -> oid` entries.
    #[must_use]
    pub fn full_from(tags: BTreeMap<String, String>) -> Self {
        Self::Full(tags)
    }
}

/// Compact summary for releases when `lock_refs` is `summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSummary {
    /// Total matched releases.
    pub count: usize,
    /// Most recent matched release tag, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_tag: Option<String>,
    /// Hex-encoded BLAKE3 digest over sorted release metadata and asset hashes.
    pub digest: String,
}

/// One locked release entry stored in `full` lock mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedRelease {
    /// Release display name, if distinct from tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Asset filenames mapped to size or content digest strings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
}

/// Locked release state (`summary` default or `full` tag-keyed map).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockedReleases {
    /// Compact count, latest tag, and BLAKE3 digest.
    Summary(ReleaseSummary),
    /// Full tag-keyed release map.
    Full(BTreeMap<String, LockedRelease>),
}

impl Default for LockedReleases {
    fn default() -> Self {
        Self::summary_from(&BTreeMap::new(), None)
    }
}

impl LockedReleases {
    /// Builds a deterministic summary from matched releases.
    #[must_use]
    pub fn summary_from(
        releases: &BTreeMap<String, LockedRelease>,
        latest_tag: Option<String>,
    ) -> Self {
        let digest = hash_releases(releases);
        Self::Summary(ReleaseSummary {
            count: releases.len(),
            latest_tag,
            digest,
        })
    }

    /// Builds a full tag-keyed release map.
    #[must_use]
    pub fn full_from(releases: BTreeMap<String, LockedRelease>) -> Self {
        Self::Full(releases)
    }
}

/// Cached mirror provisioning facts so unchanged mirrors skip write API calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisionedMirror {
    /// Full mirror slug (`org/repo`).
    pub mirror_repo: String,
    /// Hex-encoded BLAKE3 digest of sorted `custom_properties`.
    pub custom_properties_hash: String,
    /// Whether GitHub Actions was verified disabled on the mirror.
    pub actions_disabled: bool,
}

/// One deterministic repository record in `catalog.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedRepo {
    /// Immutable numeric forge repository ID (`databaseId`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<u64>,
    /// Canonical upstream clone URL.
    pub upstream: String,
    /// Upstream default branch name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// Pinned 40-hex checkout commit for `clone` and `submodule` modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_rev: Option<String>,
    /// Explicit sorted map of tracked branch names to commit hashes.
    #[serde(default)]
    pub branches: BTreeMap<String, String>,
    /// Locked tag summary or full map.
    #[serde(default)]
    pub tags: LockedTags,
    /// Locked release summary or full map.
    #[serde(default)]
    pub releases: LockedReleases,
    /// Cached mirror provisioning state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioned: Option<ProvisionedMirror>,
    /// Current sync health of this entry.
    #[serde(default)]
    pub status: RepoLockStatus,
}

/// Top-level `catalog.lock` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogLock {
    /// Lockfile schema version (must equal [`LOCK_SCHEMA_VERSION`]).
    pub schema: u32,
    /// Sorted map of repository keys to locked state.
    #[serde(default)]
    pub repos: BTreeMap<String, LockedRepo>,
}

impl Default for CatalogLock {
    fn default() -> Self {
        Self {
            schema: LOCK_SCHEMA_VERSION,
            repos: BTreeMap::new(),
        }
    }
}

impl CatalogLock {
    /// Parses a `catalog.lock` TOML document and checks its schema version.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::InvalidLockfile`] when TOML parsing fails or
    /// `schema != 1`.
    pub fn from_toml_str(raw: &str) -> Result<Self, CoreError> {
        let lock: Self = toml::from_str(raw).map_err(|err| CoreError::InvalidLockfile {
            reason: err.to_string(),
        })?;
        if lock.schema != LOCK_SCHEMA_VERSION {
            return Err(CoreError::InvalidLockfile {
                reason: format!(
                    "unsupported lockfile schema {} (expected {LOCK_SCHEMA_VERSION})",
                    lock.schema
                ),
            });
        }
        Ok(lock)
    }

    /// Serializes this lockfile to deterministic pretty TOML.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::InvalidLockfile`] if TOML serialization fails.
    pub fn to_toml_string(&self) -> Result<String, CoreError> {
        toml::to_string_pretty(self).map_err(|err| CoreError::InvalidLockfile {
            reason: err.to_string(),
        })
    }
}

/// Computes a deterministic hex-encoded BLAKE3 digest for sorted `key=value`
/// properties (such as GitHub custom properties).
#[must_use]
pub fn hash_properties(props: &BTreeMap<String, String>) -> String {
    hash_kv_lines(props.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

fn hash_kv_lines<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut hasher = Hasher::new();
    for (key, value) in entries {
        hasher.update(key.as_bytes());
        hasher.update(b"=");
        hasher.update(value.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

fn hash_releases(releases: &BTreeMap<String, LockedRelease>) -> String {
    let mut buf = String::new();
    for (tag, rel) in releases {
        let name = rel.name.as_deref().unwrap_or("");
        let _ = writeln!(buf, "release:{tag}:{name}");
        for (asset, digest) in &rel.assets {
            let _ = writeln!(buf, "asset:{tag}:{asset}={digest}");
        }
    }
    blake3::hash(buf.as_bytes()).to_hex().to_string()
}
