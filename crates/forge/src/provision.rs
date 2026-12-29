//! Mirror repo setup, Actions rules, properties, and ruleset checks.

use std::collections::BTreeMap;

use bok::Builder;
use ctl_forge::github::{
    GitHubClient,
    generated::{
        client::{
            ActionsSetGithubActionsPermissionsRepositoryParams, ReposCreateInOrgParams,
            ReposCustomPropertiesForReposCreateOrUpdateRepositoryValuesParams,
            ReposCustomPropertiesForReposGetRepositoryValuesParams, ReposGetRepoRulesetsParams,
        },
        types::{
            ActionsSetGithubActionsPermissionsRepositoryBody,
            CustomPropertyBatchItemPayloadDefaultValue, CustomPropertyValue, ReposCreateInOrgBody,
            ReposCreateInOrgBodyVisibility,
            ReposCustomPropertiesForReposCreateOrUpdateRepositoryValuesBody,
        },
    },
};
use serde::Serialize;
use serde_json::Value;
use soro_core::{ActionsChange, MirrorVisibility};

use crate::error::ForgeError;

/// Inputs to create or update a mirror repo on GitHub.
#[derive(Debug, Clone, Builder)]
pub struct MirrorSetupRequest<'a> {
    /// Target GitHub org that owns the mirror.
    pub org: &'a str,
    /// Target mirror repo name.
    pub repo: &'a str,
    /// Repo visibility when creating the mirror.
    #[bok(default)]
    pub visibility: MirrorVisibility,
    /// Create the mirror repo if absent.
    #[bok(default)]
    pub create_repo: bool,
    /// GitHub Actions update applied before any push.
    pub actions_change: Option<ActionsChange>,
    /// Custom properties written when `patch_properties` is set.
    pub custom_properties: &'a BTreeMap<String, String>,
    /// Write `custom_properties` to the mirror repo.
    #[bok(default)]
    pub patch_properties: bool,
}

/// Writes made by [`provision_mirror`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvisionOutcome {
    /// True when the mirror repo was created.
    pub created_repo: bool,
    /// Actions change applied, if any.
    pub actions_updated: Option<ActionsChange>,
    /// True when custom properties were written.
    pub properties_patched: bool,
}

/// Active rulesets read by [`audit_mirror_rulesets`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RulesetAudit {
    /// Total rulesets found on the mirror.
    pub total_rulesets: usize,
    /// Active ruleset names found on the mirror.
    pub active_names: Vec<String>,
}

/// Creates or updates a mirror repo on GitHub in safe order.
///
/// First creates the repo, then sets Actions before any push, then writes
/// custom properties.
///
/// # Errors
///
/// Returns [`ForgeError::GitHub`] if any GitHub REST call fails.
pub async fn provision_mirror(
    client: &GitHubClient,
    request: &MirrorSetupRequest<'_>,
) -> Result<ProvisionOutcome, ForgeError> {
    let mut outcome = ProvisionOutcome {
        created_repo: false,
        actions_updated: None,
        properties_patched: false,
    };
    if request.create_repo {
        create_org_mirror(client, request).await?;
        outcome.created_repo = true;
    }
    if let Some(change) = request.actions_change {
        set_repo_actions(client, request.org, request.repo, change).await?;
        outcome.actions_updated = Some(change);
    }
    if request.patch_properties {
        outcome.properties_patched =
            patch_custom_properties(client, request.org, request.repo, request.custom_properties)
                .await?;
    }
    Ok(outcome)
}

/// Lists active rulesets on `org/repo` to spot rules that block mirror pushes.
///
/// # Errors
///
/// Returns [`ForgeError::GitHub`] if listing rulesets fails.
pub async fn audit_mirror_rulesets(
    client: &GitHubClient,
    org: &str,
    repo: &str,
) -> Result<RulesetAudit, ForgeError> {
    let params = ReposGetRepoRulesetsParams {
        includes_parents: Some(true),
        owner: org.to_owned(),
        page: Some(1),
        per_page: Some(100),
        repo: repo.to_owned(),
        targets: None,
    };
    let rulesets = match client.rest().repos_get_repo_rulesets(params).send().await {
        Ok(resp) => resp.into_value(),
        Err(err) => {
            return Err(ForgeError::GitHub(
                client.map_rest_error("repos_get_repo_rulesets", err).await,
            ));
        }
    };
    let active_names: Vec<String> = rulesets
        .iter()
        .filter(|rule| {
            rule.enforcement
                .as_ref()
                .is_some_and(|mode| format!("{mode:?}").eq_ignore_ascii_case("Active"))
        })
        .filter_map(|rule| rule.name.clone())
        .collect();
    Ok(RulesetAudit {
        total_rulesets: rulesets.len(),
        active_names,
    })
}

async fn create_org_mirror(
    client: &GitHubClient,
    request: &MirrorSetupRequest<'_>,
) -> Result<(), ForgeError> {
    let (private, visibility) = match request.visibility {
        MirrorVisibility::Private => (Some(true), Some(ReposCreateInOrgBodyVisibility::Private)),
        MirrorVisibility::Internal => (
            Some(true),
            Some(ReposCreateInOrgBodyVisibility::Unknown(
                "internal".to_owned(),
            )),
        ),
        MirrorVisibility::Public => (Some(false), Some(ReposCreateInOrgBodyVisibility::Public)),
    };
    let custom_properties = (!request.custom_properties.is_empty()).then(|| {
        request
            .custom_properties
            .iter()
            .map(|(key, val)| (key.clone(), Value::String(val.clone())))
            .collect()
    });
    #[expect(
        deprecated,
        reason = "ctl-forge generated ReposCreateInOrgBody includes deprecated GitHub field"
    )]
    let body = ReposCreateInOrgBody {
        allow_auto_merge: None,
        allow_merge_commit: None,
        allow_rebase_merge: None,
        allow_squash_merge: None,
        auto_init: Some(false),
        custom_properties,
        delete_branch_on_merge: None,
        description: Some("Managed mirror synced by soro".to_owned()),
        gitignore_template: None,
        has_downloads: Some(false),
        has_issues: Some(false),
        has_projects: Some(false),
        has_wiki: Some(false),
        hash_algorithm: None,
        homepage: None,
        is_template: Some(false),
        license_template: None,
        merge_commit_message: None,
        merge_commit_title: None,
        name: request.repo.to_owned(),
        private,
        squash_merge_commit_message: None,
        squash_merge_commit_title: None,
        team_id: None,
        use_squash_pr_title_as_default: None,
        visibility,
    };
    let params = ReposCreateInOrgParams {
        org: request.org.to_owned(),
        body,
    };
    if let Err(err) = client.rest().repos_create_in_org(params).send().await {
        return Err(ForgeError::GitHub(
            client.map_rest_error("repos_create_in_org", err).await,
        ));
    }
    Ok(())
}

async fn set_repo_actions(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    change: ActionsChange,
) -> Result<(), ForgeError> {
    let enabled = match change {
        ActionsChange::Disable => false,
        ActionsChange::Enable => true,
    };
    let params = ActionsSetGithubActionsPermissionsRepositoryParams {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        body: ActionsSetGithubActionsPermissionsRepositoryBody {
            allowed_actions: None,
            enabled,
            sha_pinning_required: None,
        },
    };
    if let Err(err) = client
        .rest()
        .actions_set_github_actions_permissions_repository(params)
        .send()
        .await
    {
        return Err(ForgeError::GitHub(
            client
                .map_rest_error("actions_set_github_actions_permissions_repository", err)
                .await,
        ));
    }
    Ok(())
}

async fn patch_custom_properties(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    properties: &BTreeMap<String, String>,
) -> Result<bool, ForgeError> {
    let get_params = ReposCustomPropertiesForReposGetRepositoryValuesParams {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
    };
    let existing = match client
        .rest()
        .repos_custom_properties_for_repos_get_repository_values(get_params)
        .send()
        .await
    {
        Ok(resp) => resp.into_value(),
        Err(err) => {
            return Err(ForgeError::GitHub(
                client
                    .map_rest_error(
                        "repos_custom_properties_for_repos_get_repository_values",
                        err,
                    )
                    .await,
            ));
        }
    };

    let mut entries: Vec<CustomPropertyValue> = properties
        .iter()
        .map(|(key, val)| CustomPropertyValue {
            property_name: key.clone(),
            value: Some(CustomPropertyBatchItemPayloadDefaultValue::Text(Box::new(
                Some(val.clone()),
            ))),
        })
        .collect();

    for current in existing {
        if let Some(name) = current.property_name
            && !properties.contains_key(&name)
        {
            entries.push(CustomPropertyValue {
                property_name: name,
                value: None,
            });
        }
    }

    if entries.is_empty() {
        return Ok(false);
    }

    let params = ReposCustomPropertiesForReposCreateOrUpdateRepositoryValuesParams {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        body: ReposCustomPropertiesForReposCreateOrUpdateRepositoryValuesBody {
            properties: entries,
        },
    };
    match client
        .rest()
        .repos_custom_properties_for_repos_create_or_update_repository_values(params)
        .send()
        .await
    {
        Ok(_) => Ok(true),
        Err(err) => Err(ForgeError::GitHub(
            client
                .map_rest_error(
                    "repos_custom_properties_for_repos_create_or_update_repository_values",
                    err,
                )
                .await,
        )),
    }
}
