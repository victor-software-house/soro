//! Typed `cynic` queries for GitHub probes and ref pages.

mod batch;
mod pages;

use ctl_forge::github::graphql::schema;
use cynic::impl_scalar;
use serde::{Deserialize, Serialize};

pub(super) use self::{
    batch::{decode_batch_nodes, next_batch_slot_len, serialize_batch_operation},
    pages::{
        decode_assets_page, decode_refs_page, serialize_refs_page_operation,
        serialize_release_assets_page_operation,
    },
};
use crate::error::ForgeError;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct GitObjectID(pub(super) String);
impl_scalar!(GitObjectID, schema::GitObjectID);

#[derive(Debug, Clone, Copy, cynic::Enum)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "OrderDirection"
)]
pub(super) enum OrderDirection {
    Desc,
}

#[derive(Debug, Clone, Copy, cynic::Enum)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "ReleaseOrderField"
)]
pub(super) enum ReleaseOrderField {
    CreatedAt,
}

#[derive(Debug, Clone, cynic::InputObject)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "ReleaseOrder"
)]
pub(super) struct ReleaseOrder {
    pub(super) direction: OrderDirection,
    pub(super) field: ReleaseOrderField,
}

#[derive(Debug, Default, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "PageInfo"
)]
pub(super) struct PageInfoFragment {
    #[cynic(default)]
    pub(super) has_next_page: bool,
    #[cynic(default)]
    pub(super) end_cursor: Option<String>,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "GitObject"
)]
pub(super) struct GitObjectFragment {
    pub(super) oid: GitObjectID,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Ref"
)]
pub(super) struct RefFragment {
    pub(super) name: String,
    #[cynic(default)]
    pub(super) target: Option<GitObjectFragment>,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Ref"
)]
pub(super) struct BranchNameFragment {
    pub(super) name: String,
}

#[derive(Debug, Default, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "RefConnection"
)]
pub(super) struct RefConnectionFragment {
    #[cynic(default)]
    pub(super) nodes: Option<Vec<Option<RefFragment>>>,
    #[cynic(rename = "pageInfo", default)]
    pub(super) cursor_page: PageInfoFragment,
}

impl RefConnectionFragment {
    pub(super) fn append(&mut self, next: Self) {
        let incoming = next.nodes.unwrap_or_default();
        self.nodes.get_or_insert_with(Vec::new).extend(incoming);
        self.cursor_page = next.cursor_page;
    }
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "ReleaseAsset"
)]
pub(super) struct ReleaseAssetFragment {
    pub(super) name: String,
}

#[derive(Debug, Default, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "ReleaseAssetConnection"
)]
pub(super) struct ReleaseAssetConnectionFragment {
    #[cynic(default)]
    pub(super) nodes: Option<Vec<Option<ReleaseAssetFragment>>>,
    #[cynic(rename = "pageInfo", default)]
    pub(super) cursor_page: PageInfoFragment,
}

impl ReleaseAssetConnectionFragment {
    pub(super) fn append(&mut self, next: Self) {
        let incoming = next.nodes.unwrap_or_default();
        self.nodes.get_or_insert_with(Vec::new).extend(incoming);
        self.cursor_page = next.cursor_page;
    }
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Release"
)]
pub(super) struct ReleaseFragment {
    pub(super) tag_name: String,
    #[arguments(first: 100)]
    #[cynic(default)]
    pub(super) release_assets: ReleaseAssetConnectionFragment,
}

#[derive(Debug, Default, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "ReleaseConnection"
)]
pub(super) struct ReleaseConnectionFragment {
    #[cynic(default)]
    pub(super) nodes: Option<Vec<Option<ReleaseFragment>>>,
}

#[derive(Debug, cynic::QueryVariables)]
pub(super) struct RepoArgs {
    pub(super) rel_limit: i32,
}

#[derive(Debug, cynic::QueryFragment)]
#[cynic(
    schema_path = "graphql/github-probe.graphql",
    schema_module = "ctl_forge::github::graphql::schema",
    graphql_type = "Repository",
    variables = "RepoArgs"
)]
pub(super) struct RepoFragment {
    #[cynic(default)]
    pub(super) database_id: Option<i32>,
    pub(super) name_with_owner: String,
    #[cynic(default)]
    pub(super) default_branch_ref: Option<BranchNameFragment>,
    #[cynic(rename = "refs", alias, default)]
    #[arguments(refPrefix: "refs/heads/", first: 100)]
    pub(super) branches: Option<RefConnectionFragment>,
    #[cynic(rename = "refs", alias, default)]
    #[arguments(refPrefix: "refs/tags/", first: 100)]
    pub(super) tags: Option<RefConnectionFragment>,
    #[arguments(first: $rel_limit, orderBy: { direction: DESC, field: CREATED_AT })]
    #[cynic(default)]
    pub(super) releases: ReleaseConnectionFragment,
}

impl RepoFragment {
    pub(super) fn repo_id(&self) -> Option<u64> {
        self.database_id.and_then(|id| u64::try_from(id).ok())
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlErrorEnvelope {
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
pub(super) struct GraphQlDataEnvelope<T> {
    #[serde(rename = "data")]
    pub(super) payload: Option<T>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RepoByIdResponse {
    pub(super) full_name: String,
}

pub(super) fn validate_slug_part(raw: &str) -> Result<(), ForgeError> {
    let valid = !raw.is_empty()
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(ForgeError::InvalidSlug {
            slug: raw.to_owned(),
        })
    }
}
