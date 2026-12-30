//! Live probe helpers for mirrors and lockfiles.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Error as IoError,
    path::PathBuf,
    time::Duration,
};

use soro_core::{
    ActionsPolicy, CatalogLock, GlobMatcher, MirrorProbe, ReconcileMode, ResolvedCatalog,
    ResolvedRepo, UpstreamProbe, hash_properties,
};
use soro_forge::{
    DEFAULT_PROBE_CHUNK_SIZE, ForgeError, GitHubClient, GitHubProbeTarget, inspect_mirror_settings,
    probe_github_batch,
};
use soro_git::{
    GitError, ProbeRequest, RemoteTransport, allowed_hosts_for_url, classify_remote,
    discover_local_refs, discover_upload_refs, remote_host,
};
use tokio::task::spawn_blocking;

use super::parse_github_slug;
use crate::{error::SdkError, findings::canonical_upstream, ops::sync::resolve_https_auth};

pub(super) async fn probe_all_upstreams(
    catalog: &ResolvedCatalog,
    client: &GitHubClient,
    repos: &[(&ResolvedRepo, String)],
    existing: Option<&CatalogLock>,
) -> Result<BTreeMap<String, UpstreamProbe>, SdkError> {
    let mut gh_targets = Vec::new();
    let mut non_gh: Vec<&ResolvedRepo> = Vec::new();
    for (repo, _) in repos {
        let canonical = canonical_upstream(&repo.entry.upstream);
        if let Some((owner, name)) = parse_github_slug(&canonical) {
            let locked_id = existing
                .and_then(|lock| lock.repos.get(&repo.key))
                .and_then(|entry| entry.repo_id);
            let rel_limit = release_probe_limit(repo);
            gh_targets.push(
                GitHubProbeTarget::builder()
                    .repo_key(repo.key.clone())
                    .owner(owner)
                    .repo(name)
                    .maybe_locked_repo_id(locked_id)
                    .branch_patterns(repo.mirror.branches.clone())
                    .tag_patterns(repo.mirror.tags.clone())
                    .asset_patterns(repo.mirror.releases.assets.clone())
                    .release_limit(rel_limit)
                    .build(),
            );
        } else {
            non_gh.push(repo);
        }
    }

    let mut results = if gh_targets.is_empty() {
        BTreeMap::new()
    } else {
        probe_github_batch(client, &gh_targets, DEFAULT_PROBE_CHUNK_SIZE).await?
    };

    let timeout = Duration::from_secs(catalog.manifest.catalog.timeouts.http);
    for repo in non_gh {
        let probe = probe_git_upstream(repo, timeout).await?;
        results.insert(repo.key.clone(), probe);
    }

    Ok(results)
}

const fn release_probe_limit(repo: &ResolvedRepo) -> usize {
    if !repo.mirror.releases.enabled {
        0
    } else if repo.mirror.releases.limit == 0 {
        100
    } else {
        repo.mirror.releases.limit
    }
}

async fn probe_git_upstream(
    repo: &ResolvedRepo,
    timeout: Duration,
) -> Result<UpstreamProbe, SdkError> {
    let canonical = canonical_upstream(&repo.entry.upstream);
    let auth = resolve_https_auth(remote_host(&canonical));
    let canonical_owned = canonical.clone();
    let snapshot = spawn_blocking(move || match classify_remote(&canonical_owned) {
        RemoteTransport::Local(path) => discover_local_refs(&path),
        RemoteTransport::SmartHttp(url) => {
            let hosts = allowed_hosts_for_url(&url);
            discover_upload_refs(
                &ProbeRequest::builder()
                    .remote_url(&url)
                    .allowed_hosts(&hosts)
                    .maybe_auth(auth.as_ref())
                    .timeout(timeout)
                    .build(),
            )
        }
        RemoteTransport::Ssh(url) => Err(GitError::Protocol {
            message: format!("SSH upstream `{url}` is not supported for mirror probing yet"),
        }),
    })
    .await
    .map_err(|err| SdkError::Io {
        path: PathBuf::from(&repo.key),
        source: IoError::other(format!("upstream probe worker failed: {err}")),
    })??;

    let branch_matcher = GlobMatcher::compile(
        repo.mirror.branches.iter().map(String::as_str),
        snapshot.default_branch.as_deref(),
    )?;
    let tag_matcher = GlobMatcher::compile(repo.mirror.tags.iter().map(String::as_str), None)?;
    let all_branches: BTreeSet<String> = snapshot.branches.keys().cloned().collect();
    let branches: BTreeMap<String, String> = snapshot
        .branches
        .into_iter()
        .filter(|(name, _)| branch_matcher.is_match(name))
        .collect();
    let all_tags: BTreeSet<String> = snapshot.tags.keys().cloned().collect();
    let tags: BTreeMap<String, String> = snapshot
        .tags
        .into_iter()
        .filter(|(name, _)| tag_matcher.is_match(name))
        .collect();

    Ok(UpstreamProbe::Found {
        repo_id: None,
        canonical_url: canonical,
        default_branch: snapshot.default_branch,
        branches,
        all_branches,
        tags,
        all_tags,
        releases: BTreeMap::new(),
    })
}

pub(super) async fn probe_all_mirrors(
    client: &GitHubClient,
    mirrored: &[(&ResolvedRepo, String)],
    existing: Option<&CatalogLock>,
    reconcile: ReconcileMode,
) -> Result<BTreeMap<String, MirrorProbe>, SdkError> {
    let mut targets = Vec::with_capacity(mirrored.len());
    let mut slugs: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (repo, slug) in mirrored {
        let Some((org, name)) = slug.split_once('/') else {
            return Err(SdkError::Forge(ForgeError::InvalidSlug {
                slug: slug.clone(),
            }));
        };
        slugs.insert(repo.key.clone(), (org.to_owned(), name.to_owned()));
        targets.push(
            GitHubProbeTarget::builder()
                .repo_key(repo.key.clone())
                .owner(org.to_owned())
                .repo(name.to_owned())
                .branch_patterns(vec!["*".to_owned()])
                .tag_patterns(vec!["*".to_owned()])
                .asset_patterns(vec!["*".to_owned()])
                .release_limit(release_probe_limit(repo))
                .build(),
        );
    }

    let mut raw = probe_github_batch(client, &targets, DEFAULT_PROBE_CHUNK_SIZE).await?;
    let mut out = BTreeMap::new();
    for (repo, slug) in mirrored {
        let probe = resolve_mirror_probe(
            client,
            repo,
            slug,
            slugs.get(&repo.key),
            raw.remove(&repo.key),
            existing,
            reconcile,
        )
        .await?;
        out.insert(repo.key.clone(), probe);
    }
    Ok(out)
}

type MirrorRefs = (
    BTreeMap<String, String>,
    BTreeMap<String, String>,
    BTreeMap<String, BTreeSet<String>>,
);

fn extract_mirror_refs(live_probe: Option<UpstreamProbe>) -> Option<MirrorRefs> {
    match live_probe {
        Some(UpstreamProbe::Found {
            repo_id: _,
            canonical_url: _,
            default_branch: _,
            branches,
            all_branches: _,
            tags,
            all_tags: _,
            releases,
        }) => Some((branches, tags, releases)),
        Some(UpstreamProbe::Deleted { url: _ }) | None => None,
    }
}

async fn resolve_mirror_probe(
    client: &GitHubClient,
    repo: &ResolvedRepo,
    slug: &str,
    owner_repo: Option<&(String, String)>,
    live_probe: Option<UpstreamProbe>,
    existing: Option<&CatalogLock>,
    reconcile: ReconcileMode,
) -> Result<MirrorProbe, SdkError> {
    let Some((branches, tags, releases)) = extract_mirror_refs(live_probe) else {
        return Ok(MirrorProbe::Missing);
    };

    let desired_props = repo.mirror.effective_custom_properties();
    let desired_hash = hash_properties(&desired_props);
    let locked_prov = existing
        .and_then(|l| l.repos.get(&repo.key))
        .and_then(|entry| entry.provisioned.as_ref());
    let trust_cached = reconcile == ReconcileMode::SkipProvisioned
        && locked_prov.is_some_and(|prov| {
            let actions_ok = match repo.mirror.actions {
                ActionsPolicy::Disabled => prov.actions_disabled,
                ActionsPolicy::Enabled => !prov.actions_disabled,
                ActionsPolicy::Inherit => true,
            };
            prov.mirror_repo == slug && prov.custom_properties_hash == desired_hash && actions_ok
        });

    let (actions_disabled, custom_properties_hash) = if trust_cached {
        locked_prov.map_or((false, String::new()), |p| {
            (p.actions_disabled, p.custom_properties_hash.clone())
        })
    } else if let Some((org, name)) = owner_repo {
        let settings = inspect_mirror_settings(client, org, name, &desired_props).await?;
        (settings.actions_disabled, settings.custom_properties_hash)
    } else {
        (false, String::new())
    };

    Ok(MirrorProbe::Present {
        branches,
        tags,
        releases,
        actions_disabled,
        custom_properties_hash,
    })
}
