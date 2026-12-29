//! GitHub GraphQL batch probes with repo ID rename and delete checks.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use bok::Builder;
use ctl_forge::github::{GitHubClient, GitHubError};
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use soro_core::{GlobMatcher, UpstreamProbe};

use crate::error::ForgeError;

/// Default count of repos checked in one GraphQL batch call.
pub const DEFAULT_PROBE_CHUNK_SIZE: usize = 20;

/// One repo to check in a GitHub GraphQL batch query.
#[derive(Debug, Clone, Builder)]
pub struct GitHubProbeTarget {
    /// Catalog repo key.
    pub repo_key: String,
    /// Upstream repo owner.
    pub owner: String,
    /// Upstream repo name.
    pub repo: String,
    /// Locked forge numeric ID from `catalog.lock`, if any.
    pub locked_repo_id: Option<u64>,
    /// Branch glob patterns (`$default` and `!` are supported).
    pub branch_patterns: Vec<String>,
    /// Tag glob patterns.
    pub tag_patterns: Vec<String>,
    /// Release asset glob patterns.
    pub asset_patterns: Vec<String>,
    /// Max recent releases to fetch (`0` skips releases).
    #[bok(default = 10_usize)]
    pub release_limit: usize,
}

/// Checks `targets` in GraphQL batches and verifies each repo's numeric ID.
///
/// When a locked `repo_id` is absent at its old slug, checks
/// `GET /repositories/{repo_id}` to follow renames or report deletion.
///
/// # Errors
///
/// Returns [`ForgeError::InvalidSlug`] on bad owner or repo names, or
/// [`ForgeError::GitHub`] on HTTP, GraphQL, or decode errors.
pub async fn probe_github_batch(
    client: &GitHubClient,
    targets: &[GitHubProbeTarget],
    chunk_size: usize,
) -> Result<BTreeMap<String, UpstreamProbe>, ForgeError> {
    let chunk_len = chunk_size.clamp(1, 50);
    let mut results = BTreeMap::new();

    for chunk in targets.chunks(chunk_len) {
        let data = execute_chunk(client, chunk).await?;
        for (idx, target) in chunk.iter().enumerate() {
            let alias = format!("r{idx}");
            let node = data.get(&alias).and_then(Option::as_ref);
            let probe = resolve_target_probe(client, target, node).await?;
            results.insert(target.repo_key.clone(), probe);
        }
    }

    Ok(results)
}

async fn execute_chunk(
    client: &GitHubClient,
    chunk: &[GitHubProbeTarget],
) -> Result<BTreeMap<String, Option<GraphQlRepoNode>>, ForgeError> {
    let query = build_batch_query(chunk)?;
    let payload = serde_json::json!({ "query": query });
    let response = client
        .http_client()
        .post(client.graphql_url())
        .header(CONTENT_TYPE, "application/json")
        .json(&payload)
        .send()
        .await
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation: "probe_github_batch",
                source: source.without_url(),
            })
        })?;
    let bytes = client
        .read_response_bytes("probe_github_batch", response)
        .await?;
    let envelope: GraphQlBatchEnvelope = serde_json::from_slice(&bytes).map_err(|err| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_batch",
            message: err.to_string(),
        })
    })?;

    let fatal_errors: Vec<&GraphQlErrorEntry> = envelope
        .errors
        .iter()
        .filter(|err| err.category.as_deref() != Some("NOT_FOUND"))
        .collect();
    if !fatal_errors.is_empty() {
        let rate_limited = fatal_errors
            .iter()
            .any(|err| err.category.as_deref() == Some("RATE_LIMITED"));
        let joined = fatal_errors
            .iter()
            .filter_map(|err| err.message.as_deref())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ForgeError::GitHub(GitHubError::GraphQl {
            operation: "probe_github_batch",
            rate_limited,
            message: joined,
        }));
    }

    Ok(envelope.repos.unwrap_or_default())
}

async fn resolve_target_probe(
    client: &GitHubClient,
    target: &GitHubProbeTarget,
    node: Option<&GraphQlRepoNode>,
) -> Result<UpstreamProbe, ForgeError> {
    let fallback_url = format!(
        "https://{}/{}/{}.git",
        client.host(),
        target.owner,
        target.repo
    );
    match (node, target.locked_repo_id) {
        (Some(found), _) => build_found_probe(client, target, found),
        (None, None) => Ok(UpstreamProbe::Deleted { url: fallback_url }),
        (None, Some(locked_id)) => {
            follow_id_or_deleted(client, target, locked_id, fallback_url).await
        }
    }
}

async fn follow_id_or_deleted(
    client: &GitHubClient,
    target: &GitHubProbeTarget,
    locked_id: u64,
    fallback_url: String,
) -> Result<UpstreamProbe, ForgeError> {
    match lookup_repo_by_id(client, locked_id).await? {
        None => Ok(UpstreamProbe::Deleted { url: fallback_url }),
        Some((new_owner, new_repo)) => {
            let renamed_target = GitHubProbeTarget {
                owner: new_owner,
                repo: new_repo,
                ..target.clone()
            };
            let single = execute_chunk(client, &[renamed_target.clone()]).await?;
            match single.get("r0").and_then(Option::as_ref) {
                Some(found) => build_found_probe(client, &renamed_target, found),
                None => Ok(UpstreamProbe::Deleted { url: fallback_url }),
            }
        }
    }
}

async fn lookup_repo_by_id(
    client: &GitHubClient,
    repo_id: u64,
) -> Result<Option<(String, String)>, ForgeError> {
    let url = format!("{}/repositories/{repo_id}", client.api_base_url());
    let response = client
        .http_client()
        .get(&url)
        .send()
        .await
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation: "repositories_by_id",
                source: source.without_url(),
            })
        })?;
    let status = response.status().as_u16();
    if status == 404 || status == 410 {
        return Ok(None);
    }
    let bytes = client
        .read_response_bytes("repositories_by_id", response)
        .await?;
    let record: RepoByIdResponse = serde_json::from_slice(&bytes).map_err(|err| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "repositories_by_id",
            message: err.to_string(),
        })
    })?;
    record
        .full_name
        .split_once('/')
        .map(|(owner, repo)| Some((owner.to_owned(), repo.to_owned())))
        .ok_or(ForgeError::InvalidSlug {
            slug: record.full_name,
        })
}

fn build_found_probe(
    client: &GitHubClient,
    target: &GitHubProbeTarget,
    node: &GraphQlRepoNode,
) -> Result<UpstreamProbe, ForgeError> {
    let default_branch = node
        .default_branch_ref
        .as_ref()
        .map(|branch| branch.name.clone());
    let branch_matcher = compile_matcher(&target.branch_patterns, default_branch.as_deref())?;
    let tag_matcher = compile_matcher(&target.tag_patterns, None)?;
    let asset_matcher = compile_matcher(&target.asset_patterns, None)?;

    let mut all_branches = BTreeSet::new();
    let mut branches = BTreeMap::new();
    if let Some(conn) = node.branches.as_ref() {
        for item in conn.nodes.iter().flatten() {
            all_branches.insert(item.name.clone());
            if branch_matcher.is_match(&item.name)
                && let Some(target_ref) = item.target.as_ref()
            {
                branches.insert(item.name.clone(), target_ref.oid.clone());
            }
        }
    }

    let mut all_tags = BTreeSet::new();
    let mut tags = BTreeMap::new();
    if let Some(conn) = node.tags.as_ref() {
        for item in conn.nodes.iter().flatten() {
            all_tags.insert(item.name.clone());
            if tag_matcher.is_match(&item.name)
                && let Some(target_ref) = item.target.as_ref()
            {
                tags.insert(item.name.clone(), target_ref.oid.clone());
            }
        }
    }

    let mut releases = BTreeMap::new();
    if let Some(conn) = node.releases.as_ref() {
        for rel in conn.nodes.iter().flatten() {
            let assets: BTreeSet<String> = rel
                .release_assets
                .as_ref()
                .map(|list| {
                    list.nodes
                        .iter()
                        .flatten()
                        .filter(|asset| asset_matcher.is_match(&asset.name))
                        .map(|asset| asset.name.clone())
                        .collect()
                })
                .unwrap_or_default();
            releases.insert(rel.tag_name.clone(), assets);
        }
    }

    let canonical_url = format!("https://{}/{}.git", client.host(), node.name_with_owner);

    Ok(UpstreamProbe::Found {
        repo_id: node.database_id,
        canonical_url,
        default_branch,
        branches,
        all_branches,
        tags,
        all_tags,
        releases,
    })
}

fn compile_matcher(
    patterns: &[String],
    default_branch: Option<&str>,
) -> Result<GlobMatcher, ForgeError> {
    GlobMatcher::compile(patterns.iter().map(String::as_str), default_branch).map_err(|err| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "compile_probe_glob",
            message: err.to_string(),
        })
    })
}

fn build_batch_query(chunk: &[GitHubProbeTarget]) -> Result<String, ForgeError> {
    let mut query = String::from("query {");
    for (idx, target) in chunk.iter().enumerate() {
        validate_slug_part(&target.owner)?;
        validate_slug_part(&target.repo)?;
        let owner_lit =
            serde_json::to_string(&target.owner)
                .ok()
                .ok_or_else(|| ForgeError::InvalidSlug {
                    slug: target.owner.clone(),
                })?;
        let repo_lit =
            serde_json::to_string(&target.repo)
                .ok()
                .ok_or_else(|| ForgeError::InvalidSlug {
                    slug: target.repo.clone(),
                })?;
        let rel_limit = target.release_limit.min(100);
        let rel_block = if rel_limit > 0 {
            format!(
                r" releases(first: {rel_limit}, orderBy: {{ field: CREATED_AT, direction: DESC }}) {{ nodes {{ tagName releaseAssets(first: 100) {{ nodes {{ name }} }} }} }}"
            )
        } else {
            String::new()
        };
        let _ = write!(
            query,
            r#" r{idx}: repository(owner: {owner_lit}, name: {repo_lit}) {{ databaseId nameWithOwner defaultBranchRef {{ name }} branches: refs(refPrefix: "refs/heads/", first: 100) {{ nodes {{ name target {{ oid }} }} }} tags: refs(refPrefix: "refs/tags/", first: 100) {{ nodes {{ name target {{ oid }} }} }}{rel_block} }}"#
        );
    }
    query.push_str(" }");
    Ok(query)
}

fn validate_slug_part(part: &str) -> Result<(), ForgeError> {
    let ok = !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !ok {
        return Err(ForgeError::InvalidSlug {
            slug: part.to_owned(),
        });
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct GraphQlBatchEnvelope {
    #[serde(rename = "data")]
    repos: Option<BTreeMap<String, Option<GraphQlRepoNode>>>,
    #[serde(default)]
    errors: Vec<GraphQlErrorEntry>,
}

#[derive(Debug, Deserialize)]
struct GraphQlErrorEntry {
    #[serde(rename = "type")]
    category: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlRepoNode {
    database_id: Option<u64>,
    name_with_owner: String,
    default_branch_ref: Option<GraphQlBranchName>,
    branches: Option<GraphQlRefConnection>,
    tags: Option<GraphQlRefConnection>,
    releases: Option<GraphQlReleaseConnection>,
}

#[derive(Debug, Deserialize)]
struct GraphQlBranchName {
    name: String,
}

#[derive(Debug, Deserialize)]
struct GraphQlRefConnection {
    #[serde(default)]
    nodes: Vec<Option<GraphQlRefNode>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlRefNode {
    name: String,
    target: Option<GraphQlTargetOid>,
}

#[derive(Debug, Deserialize)]
struct GraphQlTargetOid {
    oid: String,
}

#[derive(Debug, Deserialize)]
struct GraphQlReleaseConnection {
    #[serde(default)]
    nodes: Vec<Option<GraphQlReleaseNode>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlReleaseNode {
    tag_name: String,
    release_assets: Option<GraphQlAssetConnection>,
}

#[derive(Debug, Deserialize)]
struct GraphQlAssetConnection {
    #[serde(default)]
    nodes: Vec<Option<GraphQlAssetNode>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlAssetNode {
    name: String,
}

#[derive(Debug, Deserialize)]
struct RepoByIdResponse {
    full_name: String,
}
