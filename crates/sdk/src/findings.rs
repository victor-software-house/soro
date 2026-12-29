//! Pure workspace and mirror integrity checks returning typed findings.

use std::collections::{BTreeMap, BTreeSet};

use bok::EnumStr;
use serde::Serialize;
use soro_core::{
    CatalogLock, CheckoutMode, MirrorNameContext, MirrorNameTemplate, RepoLockStatus,
    ResolvedCatalog, ResolvedRepo, hash_properties,
};

use crate::{error::SdkError, lock_io::lockfile_path};

/// Normalizes an `owner/repo` slug or Git URL to a canonical HTTPS clone URL.
#[must_use]
pub fn canonical_upstream(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if !trimmed.contains("://") && !trimmed.contains(':') {
        let mut parts = trimmed.split('/');
        if let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next())
            && !owner.is_empty()
            && !repo.is_empty()
        {
            let repo_clean = repo.strip_suffix(".git").unwrap_or(repo);
            return format!("https://github.com/{owner}/{repo_clean}.git");
        }
    }
    trimmed.to_owned()
}

/// Extracts the branch name from a `pin` value, returning `None` for
/// `"latest"`, commit hashes, and tag/non-branch refs.
#[cfg(feature = "git")]
#[must_use]
pub(crate) fn pin_as_branch(pin: &str) -> Option<&str> {
    let trimmed = pin.trim();
    if trimmed.is_empty() || trimmed == "latest" {
        None
    } else if let Some(branch) = trimmed.strip_prefix("refs/heads/") {
        (!branch.is_empty()).then_some(branch)
    } else if trimmed.starts_with("refs/")
        || ((trimmed.len() == 40 || trimmed.len() == 64)
            && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        None
    } else {
        Some(trimmed)
    }
}

/// Expands `repo.mirror.org` and `repo.mirror.name_pattern` into `org/name`.
#[must_use]
pub(crate) fn resolve_mirror_slug(
    catalog: &ResolvedCatalog,
    repo: &ResolvedRepo,
) -> Option<String> {
    let org = repo.mirror.org.as_deref()?;
    let (owner, upstream_repo) = split_upstream_owner_repo(&repo.entry.upstream, &repo.key);
    let catalog_name = catalog
        .root_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("catalog");
    let ctx = MirrorNameContext::builder()
        .name(&repo.key)
        .repo(upstream_repo)
        .owner(owner)
        .maybe_group(repo.entry.group.as_deref())
        .catalog(catalog_name)
        .build();
    let mirror_name = MirrorNameTemplate::parse(&repo.mirror.name_pattern)
        .and_then(|tpl| tpl.expand(&ctx))
        .unwrap_or_else(|_| repo.key.clone());
    Some(format!("{org}/{mirror_name}"))
}

fn split_upstream_owner_repo<'a>(upstream: &'a str, fallback_key: &'a str) -> (&'a str, &'a str) {
    let trimmed = upstream
        .trim()
        .trim_end_matches('/')
        .trim_end_matches(".git");
    let path_part = trimmed
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/').map(|(_, tail)| tail))
        .or_else(|| trimmed.split_once(':').map(|(_, tail)| tail))
        .unwrap_or(trimmed);
    let mut rev = path_part.rsplit('/');
    let repo_name = rev.next().filter(|s| !s.is_empty()).unwrap_or(fallback_key);
    let owner_name = rev.next().filter(|s| !s.is_empty()).unwrap_or("unknown");
    (owner_name, repo_name)
}

/// Severity level assigned to a [`CatalogFinding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum FindingSeverity {
    /// Blocks clean sync or pre-push checks.
    Error,
    /// Non-fatal drift or advisory finding.
    Warning,
}

/// One typed integrity finding emitted by catalog checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "finding", rename_all = "kebab-case")]
pub enum CatalogFinding {
    /// `catalog.lock` is missing from the workspace root.
    MissingLockfile {
        /// Expected lockfile path.
        path: String,
    },
    /// Repo declared in the catalog has no entry in `catalog.lock`.
    LockRepoMissing {
        /// Repo key absent from the lockfile.
        repo_key: String,
    },
    /// Repo present in `catalog.lock` is absent from the catalog.
    LockRepoExtra {
        /// Stale repo key in the lockfile.
        repo_key: String,
    },
    /// Manifest upstream URL differs from `catalog.lock`.
    LockUpstreamDrift {
        /// Repo key whose URL drifted.
        repo_key: String,
        /// URL declared in the manifest.
        manifest_url: String,
        /// URL recorded in the lockfile.
        locked_url: String,
    },
    /// Local checkout directory does not exist on disk.
    MissingCheckout {
        /// Repo key missing on disk.
        repo_key: String,
        /// Relative checkout path.
        path: String,
    },
    /// Local working tree has uncommitted edits.
    DirtyCheckout {
        /// Repo key with dirty working tree.
        repo_key: String,
        /// Relative checkout path.
        path: String,
    },
    /// `.gitmodules` differs from the catalog's `submodule` entries.
    SubmoduleDrift {
        /// Submodule relative path.
        path: String,
        /// Short drift detail.
        detail: String,
    },
    /// Mirror settings or custom properties are unprovisioned or out of date.
    MirrorUnprovisioned {
        /// Repo key needing mirror setup.
        repo_key: String,
        /// Expected target mirror slug.
        mirror_repo: String,
    },
    /// Mirror branch lags the live upstream commit (blocks pre-push checks).
    MirrorBehind {
        /// Repo key whose mirror is behind.
        repo_key: String,
        /// Branch name that lags upstream.
        branch: String,
        /// Commit hash on the mirror.
        mirror_oid: String,
        /// Commit hash upstream.
        upstream_oid: String,
    },
    /// Locked repo status is marked upstream-deleted.
    UpstreamDeleted {
        /// Repo key whose upstream went away.
        repo_key: String,
        /// Last known upstream URL.
        url: String,
    },
    /// Linked `forkctl` fork is behind its mirror base.
    ForkLagging {
        /// Repo key owning the fork link.
        repo_key: String,
        /// Downstream fork slug (`owner/repo`).
        fork_repo: String,
        /// Number of commits the fork trails its upstream mirror.
        behind_commits: u64,
    },
}

impl CatalogFinding {
    /// Returns the severity of this finding.
    #[must_use]
    pub const fn severity(&self) -> FindingSeverity {
        match self {
            Self::MissingLockfile { path: _ }
            | Self::LockRepoMissing { repo_key: _ }
            | Self::LockUpstreamDrift {
                repo_key: _,
                manifest_url: _,
                locked_url: _,
            }
            | Self::SubmoduleDrift { path: _, detail: _ }
            | Self::MirrorBehind {
                repo_key: _,
                branch: _,
                mirror_oid: _,
                upstream_oid: _,
            } => FindingSeverity::Error,
            Self::LockRepoExtra { repo_key: _ }
            | Self::MissingCheckout {
                repo_key: _,
                path: _,
            }
            | Self::DirtyCheckout {
                repo_key: _,
                path: _,
            }
            | Self::MirrorUnprovisioned {
                repo_key: _,
                mirror_repo: _,
            }
            | Self::UpstreamDeleted {
                repo_key: _,
                url: _,
            }
            | Self::ForkLagging {
                repo_key: _,
                fork_repo: _,
                behind_commits: _,
            } => FindingSeverity::Warning,
        }
    }
}

/// Checks lockfile parity, upstream drift, deleted status, and mirror
/// provisioning state without performing I/O.
#[must_use]
pub fn check_catalog_lock_drift(
    catalog: &ResolvedCatalog,
    lock: &CatalogLock,
) -> Vec<CatalogFinding> {
    let mut findings = Vec::new();
    for (key, repo) in &catalog.repos {
        let Some(locked) = lock.repos.get(key) else {
            findings.push(CatalogFinding::LockRepoMissing {
                repo_key: key.clone(),
            });
            continue;
        };
        if canonical_upstream(&locked.upstream) != canonical_upstream(&repo.entry.upstream) {
            findings.push(CatalogFinding::LockUpstreamDrift {
                repo_key: key.clone(),
                manifest_url: repo.entry.upstream.clone(),
                locked_url: locked.upstream.clone(),
            });
        }
        if locked.status == RepoLockStatus::UpstreamDeleted {
            findings.push(CatalogFinding::UpstreamDeleted {
                repo_key: key.clone(),
                url: locked.upstream.clone(),
            });
        }
        if let Some(mirror_repo) = resolve_mirror_slug(catalog, repo) {
            let props = repo.mirror.effective_custom_properties();
            let want_hash = hash_properties(&props);
            let current = locked.provisioned.as_ref().is_some_and(|prov| {
                prov.custom_properties_hash == want_hash && prov.mirror_repo == mirror_repo
            });
            if !current {
                findings.push(CatalogFinding::MirrorUnprovisioned {
                    repo_key: key.clone(),
                    mirror_repo,
                });
            }
        }
    }
    for key in lock.repos.keys() {
        if !catalog.repos.contains_key(key) {
            findings.push(CatalogFinding::LockRepoExtra {
                repo_key: key.clone(),
            });
        }
    }
    findings
}

/// Compares locked mirror branch tips against live upstream branch tips for
/// pre-push freshness checks.
#[must_use]
pub fn check_pre_push_freshness(
    catalog: &ResolvedCatalog,
    lock: &CatalogLock,
    live_branches: &BTreeMap<String, BTreeMap<String, String>>,
) -> Vec<CatalogFinding> {
    check_pre_push_freshness_with_cached(catalog, lock, live_branches, &BTreeSet::new())
}

/// Compares locked mirror branch tips against live or cached upstream tips.
///
/// Missing branches are reported as deleted only when the repo's tips came
/// from a live probe (not listed in `cached_keys`).
#[must_use]
pub fn check_pre_push_freshness_with_cached(
    catalog: &ResolvedCatalog,
    lock: &CatalogLock,
    live_branches: &BTreeMap<String, BTreeMap<String, String>>,
    cached_keys: &BTreeSet<String>,
) -> Vec<CatalogFinding> {
    let mut findings = Vec::new();
    for key in catalog.repos.keys() {
        let Some(locked) = lock.repos.get(key) else {
            continue;
        };
        let Some(live) = live_branches.get(key) else {
            continue;
        };
        let is_cached = cached_keys.contains(key);
        for (branch, mirror_oid) in &locked.branches {
            match live.get(branch) {
                Some(upstream_oid) if upstream_oid != mirror_oid => {
                    findings.push(CatalogFinding::MirrorBehind {
                        repo_key: key.clone(),
                        branch: branch.clone(),
                        mirror_oid: mirror_oid.clone(),
                        upstream_oid: upstream_oid.clone(),
                    });
                }
                Some(_) => {}
                None if is_cached => {}
                None => {
                    findings.push(CatalogFinding::MirrorBehind {
                        repo_key: key.clone(),
                        branch: branch.clone(),
                        mirror_oid: mirror_oid.clone(),
                        upstream_oid: "<deleted>".to_owned(),
                    });
                }
            }
        }
    }
    findings
}

/// Runs local workspace checks against disk: lockfile drift, missing
/// checkouts, and (when `git` is on) dirty trees and `.gitmodules` parity.
///
/// # Errors
///
/// Returns [`SdkError::Git`] when `.gitmodules` parsing or Git status fails.
pub fn check_workspace_integrity(
    catalog: &ResolvedCatalog,
    lock: Option<&CatalogLock>,
) -> Result<Vec<CatalogFinding>, SdkError> {
    let mut findings = lock.map_or_else(
        || {
            vec![CatalogFinding::MissingLockfile {
                path: lockfile_path(&catalog.root_dir).display().to_string(),
            }]
        },
        |locked| check_catalog_lock_drift(catalog, locked),
    );

    for repo in catalog.repos.values() {
        if repo.checkout == CheckoutMode::Remote {
            continue;
        }
        let abs = catalog.root_dir.join(&repo.rel_path);
        let needs_worktree = matches!(repo.checkout, CheckoutMode::Clone | CheckoutMode::Submodule);
        if !abs.exists() || (needs_worktree && !abs.join(".git").exists()) {
            findings.push(CatalogFinding::MissingCheckout {
                repo_key: repo.key.clone(),
                path: repo.rel_path.display().to_string(),
            });
            continue;
        }
        #[cfg(feature = "git")]
        if needs_worktree && soro_git::is_worktree_dirty(&abs)? {
            findings.push(CatalogFinding::DirtyCheckout {
                repo_key: repo.key.clone(),
                path: repo.rel_path.display().to_string(),
            });
        }
    }

    #[cfg(feature = "git")]
    check_submodules_on_disk(catalog, &mut findings)?;

    Ok(findings)
}

/// Builds the canonical `.gitmodules` map expected for every `submodule`
/// repository declared in `catalog`.
#[cfg(feature = "git")]
#[must_use]
pub(crate) fn expected_submodule_entries(
    catalog: &ResolvedCatalog,
) -> BTreeMap<String, soro_git::GitmodulesEntry> {
    catalog
        .repos
        .values()
        .filter(|repo| repo.checkout == CheckoutMode::Submodule)
        .map(|repo| {
            let path = repo.rel_path.display().to_string();
            (
                path.clone(),
                soro_git::GitmodulesEntry {
                    name: repo.key.clone(),
                    path,
                    url: canonical_upstream(&repo.entry.upstream),
                    branch: pin_as_branch(&repo.entry.pin).map(str::to_owned),
                    extra: BTreeMap::new(),
                },
            )
        })
        .collect()
}

#[cfg(feature = "git")]
fn check_submodules_on_disk(
    catalog: &ResolvedCatalog,
    findings: &mut Vec<CatalogFinding>,
) -> Result<(), SdkError> {
    use std::{fs, io::ErrorKind};

    use soro_git::{SubmoduleDrift, check_gitmodules_parity, parse_gitmodules};

    let expected = expected_submodule_entries(catalog);
    if expected.is_empty() {
        return Ok(());
    }
    let gm_path = catalog.root_dir.join(".gitmodules");
    let actual = match fs::read_to_string(&gm_path) {
        Ok(text) => parse_gitmodules(&gm_path, &text)?,
        Err(err) if err.kind() == ErrorKind::NotFound => BTreeMap::new(),
        Err(source) => {
            return Err(SdkError::Io {
                path: gm_path,
                source,
            });
        }
    };
    for drift in check_gitmodules_parity(&expected, &actual) {
        let (path, detail) = match drift {
            SubmoduleDrift::MissingEntry { path, expected_url } => (
                path,
                format!("missing from .gitmodules (expected {expected_url})"),
            ),
            SubmoduleDrift::ExtraEntry { path, actual_url } => {
                (path, format!("extra .gitmodules entry ({actual_url})"))
            }
            SubmoduleDrift::UrlMismatch {
                path,
                expected_url,
                actual_url,
            } => (
                path,
                format!("url mismatch: expected {expected_url}, found {actual_url}"),
            ),
            SubmoduleDrift::BranchMismatch {
                path,
                expected_branch,
                actual_branch,
            } => (
                path,
                format!("branch mismatch: expected {expected_branch:?}, found {actual_branch:?}"),
            ),
        };
        findings.push(CatalogFinding::SubmoduleDrift { path, detail });
    }
    Ok(())
}
