//! Wire DTOs and query builders for GitHub GraphQL batch probes.

use std::{collections::BTreeMap, fmt::Write as _};

use serde::Deserialize;

use crate::{error::ForgeError, github_probe::GitHubProbeTarget};

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlBatchEnvelope {
    #[serde(rename = "data")]
    pub(super) repos: Option<BTreeMap<String, Option<GraphQlRepoNode>>>,
    #[serde(default)]
    pub(super) errors: Vec<GraphQlErrorEntry>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlErrorEntry {
    #[serde(rename = "type")]
    pub(super) category: Option<String>,
    pub(super) message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlRepoNode {
    pub(super) database_id: Option<u64>,
    pub(super) name_with_owner: String,
    pub(super) default_branch_ref: Option<GraphQlBranchName>,
    pub(super) branches: Option<GraphQlRefConnection>,
    pub(super) tags: Option<GraphQlRefConnection>,
    pub(super) releases: Option<GraphQlReleaseConnection>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlBranchName {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlRefConnection {
    #[serde(default)]
    pub(super) nodes: Vec<Option<GraphQlRefNode>>,
    #[serde(default, rename = "pageInfo")]
    pub(super) cursor_page: Option<GraphQlCursorPage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlCursorPage {
    #[serde(default)]
    pub(super) has_next_page: bool,
    pub(super) end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlRefPageEnvelope {
    #[serde(rename = "data")]
    pub(super) payload: Option<GraphQlRefPagePayload>,
    #[serde(default)]
    pub(super) errors: Vec<GraphQlErrorEntry>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlRefPagePayload {
    pub(super) repository: Option<GraphQlRefPageRepo>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlRefPageRepo {
    pub(super) refs: Option<GraphQlRefConnection>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlRefNode {
    pub(super) name: String,
    pub(super) target: Option<GraphQlTargetOid>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlTargetOid {
    pub(super) oid: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlReleaseConnection {
    #[serde(default)]
    pub(super) nodes: Vec<Option<GraphQlReleaseNode>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlReleaseNode {
    pub(super) tag_name: String,
    pub(super) release_assets: Option<GraphQlAssetConnection>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlAssetConnection {
    #[serde(default)]
    pub(super) nodes: Vec<Option<GraphQlAssetNode>>,
    #[serde(default, rename = "pageInfo")]
    pub(super) cursor_page: Option<GraphQlCursorPage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlAssetPageEnvelope {
    #[serde(rename = "data")]
    pub(super) payload: Option<GraphQlAssetPagePayload>,
    #[serde(default)]
    pub(super) errors: Vec<GraphQlErrorEntry>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlAssetPagePayload {
    pub(super) repository: Option<GraphQlAssetPageRepo>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlAssetPageRepo {
    pub(super) release: Option<GraphQlAssetPageRelease>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlAssetPageRelease {
    pub(super) release_assets: Option<GraphQlAssetConnection>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlAssetNode {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RepoByIdResponse {
    pub(super) full_name: String,
}

pub(super) fn build_batch_query(chunk: &[GitHubProbeTarget]) -> Result<String, ForgeError> {
    let mut query = String::from("query {");
    for (idx, target) in chunk.iter().enumerate() {
        validate_slug_part(&target.owner)?;
        validate_slug_part(&target.repo)?;
        let owner_lit = json_string_literal(&target.owner)?;
        let repo_lit = json_string_literal(&target.repo)?;
        let rel_limit = target.release_limit.min(100);
        let rel_block = if rel_limit > 0 {
            format!(
                r" releases(first: {rel_limit}, orderBy: {{ field: CREATED_AT, direction: DESC }}) {{ nodes {{ tagName releaseAssets(first: 100) {{ nodes {{ name }} pageInfo {{ hasNextPage endCursor }} }} }} }}"
            )
        } else {
            String::new()
        };
        let _ = write!(
            query,
            r#" r{idx}: repository(owner: {owner_lit}, name: {repo_lit}) {{ databaseId nameWithOwner defaultBranchRef {{ name }} branches: refs(refPrefix: "refs/heads/", first: 100) {{ nodes {{ name target {{ oid }} }} pageInfo {{ hasNextPage endCursor }} }} tags: refs(refPrefix: "refs/tags/", first: 100) {{ nodes {{ name target {{ oid }} }} pageInfo {{ hasNextPage endCursor }} }}{rel_block} }}"#
        );
    }
    query.push_str(" }");
    Ok(query)
}

pub(super) fn build_refs_page_query(
    owner: &str,
    repo: &str,
    ref_prefix: &str,
    cursor: &str,
) -> Result<String, ForgeError> {
    validate_slug_part(owner)?;
    validate_slug_part(repo)?;
    let owner_lit = json_string_literal(owner)?;
    let repo_lit = json_string_literal(repo)?;
    let prefix_lit = json_string_literal(ref_prefix)?;
    let cursor_lit = json_string_literal(cursor)?;
    Ok(format!(
        r"query {{ repository(owner: {owner_lit}, name: {repo_lit}) {{ refs(refPrefix: {prefix_lit}, first: 100, after: {cursor_lit}) {{ nodes {{ name target {{ oid }} }} pageInfo {{ hasNextPage endCursor }} }} }} }}"
    ))
}

pub(super) fn build_release_assets_page_query(
    owner: &str,
    repo: &str,
    tag_name: &str,
    cursor: &str,
) -> Result<String, ForgeError> {
    validate_slug_part(owner)?;
    validate_slug_part(repo)?;
    let owner_lit = json_string_literal(owner)?;
    let repo_lit = json_string_literal(repo)?;
    let tag_lit = json_string_literal(tag_name)?;
    let cursor_lit = json_string_literal(cursor)?;
    Ok(format!(
        r"query {{ repository(owner: {owner_lit}, name: {repo_lit}) {{ release(tagName: {tag_lit}) {{ releaseAssets(first: 100, after: {cursor_lit}) {{ nodes {{ name }} pageInfo {{ hasNextPage endCursor }} }} }} }} }}"
    ))
}

fn json_string_literal(value: &str) -> Result<String, ForgeError> {
    serde_json::to_string(value)
        .ok()
        .ok_or_else(|| ForgeError::InvalidSlug {
            slug: value.to_owned(),
        })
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
