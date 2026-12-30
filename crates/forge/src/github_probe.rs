//! GitHub GraphQL batch probes with repo ID rename and delete checks.

mod wire;

use std::{
    collections::{BTreeMap, BTreeSet},
    slice,
};

use bok::Builder;
use ctl_forge::github::{GitHubClient, GitHubError};
use reqwest::header::CONTENT_TYPE;
use soro_core::{GlobMatcher, UpstreamProbe};

use crate::{
    error::ForgeError,
    github_probe::wire::{
        GraphQlErrorEntry, GraphQlErrorEnvelope, RefConnectionFragment,
        ReleaseAssetConnectionFragment, RepoByIdResponse, RepoFragment, decode_assets_page,
        decode_batch_nodes, decode_refs_page, next_batch_slot_len, serialize_batch_operation,
        serialize_refs_page_operation, serialize_release_assets_page_operation,
    },
};

/// Default count of repos checked in one GraphQL batch call.
pub const DEFAULT_PROBE_CHUNK_SIZE: usize = 10;

const MAX_REF_PAGES: usize = 200;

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
/// Paginates all branches and tags when a repo has more than 100 refs.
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
    let max_chunk = chunk_size.clamp(1, 10);
    let mut results = BTreeMap::new();
    let mut offset = 0_usize;

    while offset < targets.len() {
        let remaining = targets.len() - offset;
        let step = next_batch_slot_len(remaining.min(max_chunk));
        let Some(chunk) = targets.get(offset..offset + step) else {
            break;
        };
        offset += step;
        let mut data = execute_chunk(client, chunk).await?;
        for (idx, target) in chunk.iter().enumerate() {
            let alias = format!("r{idx}");
            let Some(node_opt) = data.remove(&alias) else {
                return Err(ForgeError::GitHub(GitHubError::Decode {
                    operation: "probe_github_batch",
                    message: format!("GraphQL response omitted alias `{alias}`"),
                }));
            };
            let probe = resolve_target_probe(client, target, node_opt).await?;
            results.insert(target.repo_key.clone(), probe);
        }
    }

    Ok(results)
}

async fn execute_chunk(
    client: &GitHubClient,
    chunk: &[GitHubProbeTarget],
) -> Result<BTreeMap<String, Option<RepoFragment>>, ForgeError> {
    let payload = serialize_batch_operation(chunk)?;
    let bytes = send_graphql_body(client, "probe_github_batch", payload).await?;
    check_raw_graphql_errors("probe_github_batch", &bytes)?;
    decode_batch_nodes(&bytes)
}

async fn send_graphql_body(
    client: &GitHubClient,
    operation: &'static str,
    payload: Vec<u8>,
) -> Result<Vec<u8>, ForgeError> {
    let response = client
        .http_client()
        .post(client.graphql_url())
        .header(CONTENT_TYPE, "application/json")
        .body(payload)
        .send()
        .await
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation,
                source: source.without_url(),
            })
        })?;
    Ok(client.read_response_bytes(operation, response).await?)
}

fn check_raw_graphql_errors(operation: &'static str, bytes: &[u8]) -> Result<(), ForgeError> {
    let envelope: GraphQlErrorEnvelope = serde_json::from_slice(bytes).map_err(|err| {
        ForgeError::GitHub(GitHubError::Decode {
            operation,
            message: err.to_string(),
        })
    })?;
    check_graphql_errors(operation, &envelope.errors)
}

fn check_graphql_errors(
    operation: &'static str,
    errors: &[GraphQlErrorEntry],
) -> Result<(), ForgeError> {
    let fatal_errors: Vec<&GraphQlErrorEntry> = errors
        .iter()
        .filter(|err| err.category.as_deref() != Some("NOT_FOUND"))
        .collect();
    if fatal_errors.is_empty() {
        return Ok(());
    }
    let rate_limited = fatal_errors
        .iter()
        .any(|err| err.category.as_deref() == Some("RATE_LIMITED"));
    let joined = fatal_errors
        .iter()
        .filter_map(|err| err.message.as_deref())
        .collect::<Vec<_>>()
        .join("; ");
    Err(ForgeError::GitHub(GitHubError::GraphQl {
        operation,
        rate_limited,
        message: joined,
    }))
}

async fn resolve_target_probe(
    client: &GitHubClient,
    target: &GitHubProbeTarget,
    node: Option<RepoFragment>,
) -> Result<UpstreamProbe, ForgeError> {
    let fallback_url = format!(
        "https://{}/{}/{}.git",
        client.host(),
        target.owner,
        target.repo
    );
    match (node, target.locked_repo_id) {
        (Some(mut found), _) => {
            paginate_repo_refs(client, &mut found).await?;
            build_found_probe(client, target, &found)
        }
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
            let mut single = execute_chunk(client, slice::from_ref(&renamed_target)).await?;
            let Some(node_opt) = single.remove("r0") else {
                return Err(ForgeError::GitHub(GitHubError::Decode {
                    operation: "probe_github_batch",
                    message: "GraphQL rename follow-up omitted alias `r0`".to_owned(),
                }));
            };
            match node_opt {
                Some(mut found) => {
                    paginate_repo_refs(client, &mut found).await?;
                    build_found_probe(client, &renamed_target, &found)
                }
                None => Ok(UpstreamProbe::Deleted { url: fallback_url }),
            }
        }
    }
}

async fn paginate_repo_refs(
    client: &GitHubClient,
    node: &mut RepoFragment,
) -> Result<(), ForgeError> {
    let Some((owner, repo)) = node.name_with_owner.split_once('/') else {
        return Err(ForgeError::InvalidSlug {
            slug: node.name_with_owner.clone(),
        });
    };
    let owner = owner.to_owned();
    let repo = repo.to_owned();
    if let Some(conn) = node.branches.as_mut() {
        paginate_connection(client, &owner, &repo, "refs/heads/", conn).await?;
    }
    if let Some(conn) = node.tags.as_mut() {
        paginate_connection(client, &owner, &repo, "refs/tags/", conn).await?;
    }
    if let Some(releases) = node.releases.nodes.as_mut() {
        for rel in releases.iter_mut().flatten() {
            paginate_release_assets(
                client,
                &owner,
                &repo,
                &rel.tag_name,
                &mut rel.release_assets,
            )
            .await?;
        }
    }
    Ok(())
}

async fn paginate_connection(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    ref_prefix: &str,
    conn: &mut RefConnectionFragment,
) -> Result<(), ForgeError> {
    let mut pages = 0_usize;
    while conn.cursor_page.has_next_page {
        let Some(cursor) = conn.cursor_page.end_cursor.as_deref() else {
            return Err(ForgeError::GitHub(GitHubError::Decode {
                operation: "probe_github_refs_page",
                message: format!(
                    "ref pagination for `{owner}/{repo}` `{ref_prefix}` omitted `endCursor`"
                ),
            }));
        };
        pages += 1;
        let next_conn = fetch_next_ref_page(client, owner, repo, ref_prefix, cursor, pages).await?;
        conn.append(next_conn);
    }
    Ok(())
}

async fn paginate_release_assets(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    tag_name: &str,
    conn: &mut ReleaseAssetConnectionFragment,
) -> Result<(), ForgeError> {
    let mut pages = 0_usize;
    while conn.cursor_page.has_next_page {
        let Some(cursor) = conn.cursor_page.end_cursor.as_deref() else {
            return Err(ForgeError::GitHub(GitHubError::Decode {
                operation: "probe_github_release_assets_page",
                message: format!(
                    "asset pagination for `{owner}/{repo}` `{tag_name}` omitted `endCursor`"
                ),
            }));
        };
        pages += 1;
        let next_conn =
            fetch_next_assets_page(client, owner, repo, tag_name, cursor, pages).await?;
        conn.append(next_conn);
    }
    Ok(())
}

async fn fetch_next_assets_page(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    tag_name: &str,
    cursor: &str,
    page_number: usize,
) -> Result<ReleaseAssetConnectionFragment, ForgeError> {
    if page_number > MAX_REF_PAGES {
        return Err(ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_release_assets_page",
            message: format!(
                "asset pagination for `{owner}/{repo}` `{tag_name}` exceeded {MAX_REF_PAGES} pages"
            ),
        }));
    }
    let payload = serialize_release_assets_page_operation(owner, repo, tag_name, cursor)?;
    let bytes = send_graphql_body(client, "probe_github_release_assets_page", payload).await?;
    check_raw_graphql_errors("probe_github_release_assets_page", &bytes)?;
    decode_assets_page(&bytes)?.ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_release_assets_page",
            message: format!(
                "asset pagination for `{owner}/{repo}` `{tag_name}` omitted `releaseAssets`"
            ),
        })
    })
}

async fn fetch_next_ref_page(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    ref_prefix: &str,
    cursor: &str,
    page_number: usize,
) -> Result<RefConnectionFragment, ForgeError> {
    if page_number > MAX_REF_PAGES {
        return Err(ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_refs_page",
            message: format!(
                "ref pagination for `{owner}/{repo}` `{ref_prefix}` exceeded {MAX_REF_PAGES} pages"
            ),
        }));
    }
    let payload = serialize_refs_page_operation(owner, repo, ref_prefix, cursor)?;
    let bytes = send_graphql_body(client, "probe_github_refs_page", payload).await?;
    check_raw_graphql_errors("probe_github_refs_page", &bytes)?;
    decode_refs_page(&bytes)?.ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_refs_page",
            message: format!("ref pagination for `{owner}/{repo}` omitted `refs`"),
        })
    })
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
    node: &RepoFragment,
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
    if let Some(conn) = node.branches.as_ref()
        && let Some(nodes) = conn.nodes.as_ref()
    {
        for item in nodes.iter().flatten() {
            all_branches.insert(item.name.clone());
            if branch_matcher.is_match(&item.name)
                && let Some(target_ref) = item.target.as_ref()
            {
                branches.insert(item.name.clone(), target_ref.oid.0.clone());
            }
        }
    }

    let mut all_tags = BTreeSet::new();
    let mut tags = BTreeMap::new();
    if let Some(conn) = node.tags.as_ref()
        && let Some(nodes) = conn.nodes.as_ref()
    {
        for item in nodes.iter().flatten() {
            all_tags.insert(item.name.clone());
            if tag_matcher.is_match(&item.name)
                && let Some(target_ref) = item.target.as_ref()
            {
                tags.insert(item.name.clone(), target_ref.oid.0.clone());
            }
        }
    }

    let mut releases = BTreeMap::new();
    if target.release_limit > 0
        && let Some(nodes) = node.releases.nodes.as_ref()
    {
        for rel in nodes.iter().flatten().take(target.release_limit) {
            let assets: BTreeSet<String> =
                rel.release_assets.nodes.as_ref().map_or_default(|list| {
                    list.iter()
                        .flatten()
                        .filter(|asset| asset_matcher.is_match(&asset.name))
                        .map(|asset| asset.name.clone())
                        .collect()
                });
            releases.insert(rel.tag_name.clone(), assets);
        }
    }

    let canonical_url = format!("https://{}/{}.git", client.host(), node.name_with_owner);

    Ok(UpstreamProbe::Found {
        repo_id: node.repo_id(),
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
