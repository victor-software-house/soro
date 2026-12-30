//! Batch `cynic` GraphQL queries for 1, 2, 3, 5, and 10 repos.

use std::collections::BTreeMap;

use ctl_forge::github::GitHubError;
use cynic::QueryBuilder as _;

use super::{GraphQlDataEnvelope, RepoArgs, RepoFragment, validate_slug_part};
use crate::{error::ForgeError, github_probe::GitHubProbeTarget};

macro_rules! define_batch_probe {
    (
        $query_name:ident,
        $vars_name:ident,
        $build_fn:ident,
        [ $( ($slot:ident, $owner:ident, $repo:ident, $idx:literal) ),+ $(,)? ]
    ) => {
        #[derive(Debug, cynic::QueryVariables)]
        struct $vars_name {
            rel_limit: i32,
            $(
                $owner: String,
                $repo: String,
            )+
        }

        #[derive(Debug, cynic::QueryFragment)]
        #[cynic(
            schema_path = "graphql/github-probe.graphql",
            schema_module = "ctl_forge::github::graphql::schema",
            graphql_type = "Query",
            variables = stringify!($vars_name)
        )]
        #[expect(
            dead_code,
            reason = "cynic QueryFragment builds the operation string while alias presence is decoded as a map"
        )]
        struct $query_name {
            $(
                #[cynic(rename = "repository", alias)]
                #[arguments(owner: $$owner, name: $$repo)]
                $slot: Option<RepoFragment>,
            )+
        }

        fn $build_fn(chunk: &[GitHubProbeTarget], rel_limit: i32) -> Result<Vec<u8>, ForgeError> {
            let vars = $vars_name {
                rel_limit,
                $(
                    $owner: target_at(chunk, $idx)?.owner.clone(),
                    $repo: target_at(chunk, $idx)?.repo.clone(),
                )+
            };
            let op = $query_name::build(vars);
            serde_json::to_vec(&op).map_err(|err| {
                ForgeError::GitHub(GitHubError::Decode {
                    operation: "probe_github_batch",
                    message: err.to_string(),
                })
            })
        }
    };
}

fn target_at(chunk: &[GitHubProbeTarget], idx: usize) -> Result<&GitHubProbeTarget, ForgeError> {
    chunk.get(idx).ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_batch",
            message: format!(
                "batch slot {idx} out of bounds for chunk len {}",
                chunk.len()
            ),
        })
    })
}

define_batch_probe!(
    BatchProbe1,
    BatchVars1,
    serialize_batch_1,
    [(r0, owner0, repo0, 0),]
);

define_batch_probe!(
    BatchProbe2,
    BatchVars2,
    serialize_batch_2,
    [(r0, owner0, repo0, 0), (r1, owner1, repo1, 1),]
);

define_batch_probe!(
    BatchProbe3,
    BatchVars3,
    serialize_batch_3,
    [
        (r0, owner0, repo0, 0),
        (r1, owner1, repo1, 1),
        (r2, owner2, repo2, 2),
    ]
);

define_batch_probe!(
    BatchProbe5,
    BatchVars5,
    serialize_batch_5,
    [
        (r0, owner0, repo0, 0),
        (r1, owner1, repo1, 1),
        (r2, owner2, repo2, 2),
        (r3, owner3, repo3, 3),
        (r4, owner4, repo4, 4),
    ]
);

define_batch_probe!(
    BatchProbe10,
    BatchVars10,
    serialize_batch_10,
    [
        (r0, owner0, repo0, 0),
        (r1, owner1, repo1, 1),
        (r2, owner2, repo2, 2),
        (r3, owner3, repo3, 3),
        (r4, owner4, repo4, 4),
        (r5, owner5, repo5, 5),
        (r6, owner6, repo6, 6),
        (r7, owner7, repo7, 7),
        (r8, owner8, repo8, 8),
        (r9, owner9, repo9, 9),
    ]
);

pub(super) const fn next_batch_slot_len(remaining: usize) -> usize {
    match remaining {
        10.. => 10,
        5.. => 5,
        3.. => 3,
        2 => 2,
        _ => 1,
    }
}

pub(super) fn serialize_batch_operation(
    chunk: &[GitHubProbeTarget],
) -> Result<Vec<u8>, ForgeError> {
    for target in chunk {
        validate_slug_part(&target.owner)?;
        validate_slug_part(&target.repo)?;
    }
    let rel_limit = chunk
        .iter()
        .map(|target| target.release_limit)
        .max()
        .unwrap_or(0)
        .min(100);
    let rel_limit_i32 = i32::try_from(rel_limit).unwrap_or(100);
    let _ = RepoArgs {
        rel_limit: rel_limit_i32,
    };
    match chunk.len() {
        1 => serialize_batch_1(chunk, rel_limit_i32),
        2 => serialize_batch_2(chunk, rel_limit_i32),
        3 => serialize_batch_3(chunk, rel_limit_i32),
        5 => serialize_batch_5(chunk, rel_limit_i32),
        10 => serialize_batch_10(chunk, rel_limit_i32),
        other => Err(ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_batch",
            message: format!("unsupported batch chunk size {other}"),
        })),
    }
}

pub(super) fn decode_batch_nodes(
    bytes: &[u8],
) -> Result<BTreeMap<String, Option<RepoFragment>>, ForgeError> {
    let envelope: GraphQlDataEnvelope<BTreeMap<String, Option<RepoFragment>>> =
        serde_json::from_slice(bytes).map_err(|err| {
            ForgeError::GitHub(GitHubError::Decode {
                operation: "probe_github_batch",
                message: err.to_string(),
            })
        })?;
    envelope.payload.ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "probe_github_batch",
            message: "GraphQL response omitted `data`".to_owned(),
        })
    })
}
