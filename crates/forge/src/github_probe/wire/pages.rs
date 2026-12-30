//! Compile-time `cynic` GraphQL pagination queries for Git refs and release
//! assets.

use ctl_forge::github::GitHubError;
use cynic::QueryBuilder as _;

use super::{
    GraphQlDataEnvelope, RefConnectionFragment, ReleaseAssetConnectionFragment, validate_slug_part,
};
use crate::error::ForgeError;

#[derive(Debug, cynic::QueryVariables)]
struct RefsPageVars {
    owner: String,
    repo: String,
    ref_prefix: String,
    cursor: String,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Repository",
    variables = "RefsPageVars"
)]
struct RefsPageRepo {
    #[arguments(refPrefix: $ref_prefix, first: 100, after: $cursor)]
    refs: Option<RefConnectionFragment>,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Query",
    variables = "RefsPageVars"
)]
struct RefsPageQuery {
    #[arguments(owner: $owner, name: $repo)]
    repository: Option<RefsPageRepo>,
}

#[derive(Debug, cynic::QueryVariables)]
struct ReleaseAssetsPageVars {
    owner: String,
    repo: String,
    tag_name: String,
    cursor: String,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Release",
    variables = "ReleaseAssetsPageVars"
)]
struct ReleaseAssetsPageRelease {
    #[arguments(first: 100, after: $cursor)]
    release_assets: ReleaseAssetConnectionFragment,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Repository",
    variables = "ReleaseAssetsPageVars"
)]
struct ReleaseAssetsPageRepo {
    #[arguments(tagName: $tag_name)]
    release: Option<ReleaseAssetsPageRelease>,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Query",
    variables = "ReleaseAssetsPageVars"
)]
struct ReleaseAssetsPageQuery {
    #[arguments(owner: $owner, name: $repo)]
    repository: Option<ReleaseAssetsPageRepo>,
}

pub(super) fn serialize_refs_page_operation(
    owner: &str,
    repo: &str,
    ref_prefix: &str,
    cursor: &str,
) -> Result<Vec<u8>, ForgeError> {
    validate_slug_part(owner)?;
    validate_slug_part(repo)?;
    let op = RefsPageQuery::build(RefsPageVars {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        ref_prefix: ref_prefix.to_owned(),
        cursor: cursor.to_owned(),
    });
    serde_json::to_vec(&op).map_err(|err| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_refs_page",
            message: err.to_string(),
        })
    })
}

pub(super) fn decode_refs_page(bytes: &[u8]) -> Result<Option<RefConnectionFragment>, ForgeError> {
    let envelope: GraphQlDataEnvelope<RefsPageQuery> =
        serde_json::from_slice(bytes).map_err(|err| {
            ForgeError::GitHub(GitHubError::Decode {
                operation: "probe_github_refs_page",
                message: err.to_string(),
            })
        })?;
    Ok(envelope
        .payload
        .and_then(|root| root.repository)
        .and_then(|repo| repo.refs))
}

pub(super) fn serialize_release_assets_page_operation(
    owner: &str,
    repo: &str,
    tag_name: &str,
    cursor: &str,
) -> Result<Vec<u8>, ForgeError> {
    validate_slug_part(owner)?;
    validate_slug_part(repo)?;
    let op = ReleaseAssetsPageQuery::build(ReleaseAssetsPageVars {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        tag_name: tag_name.to_owned(),
        cursor: cursor.to_owned(),
    });
    serde_json::to_vec(&op).map_err(|err| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_release_assets_page",
            message: err.to_string(),
        })
    })
}

pub(super) fn decode_assets_page(
    bytes: &[u8],
) -> Result<Option<ReleaseAssetConnectionFragment>, ForgeError> {
    let envelope: GraphQlDataEnvelope<ReleaseAssetsPageQuery> = serde_json::from_slice(bytes)
        .map_err(|err| {
            ForgeError::GitHub(GitHubError::Decode {
                operation: "probe_github_release_assets_page",
                message: err.to_string(),
            })
        })?;
    Ok(envelope
        .payload
        .and_then(|root| root.repository)
        .and_then(|repo| repo.release)
        .map(|release| release.release_assets))
}
