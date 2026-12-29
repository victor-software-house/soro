//! GitHub release creation and asset copy.

use std::sync::Arc;

use bok::Builder;
use ctl_forge::{
    AllowedHosts,
    github::{
        GitHubClient, GitHubError,
        generated::{
            client::{ReposCreateReleaseParams, ReposUploadReleaseAssetParams},
            types::ReposCreateReleaseBody,
        },
    },
};
use serde::Serialize;
use soro_core::GlobMatcher;
use tokio::{sync::Semaphore, task::JoinSet};

use crate::error::ForgeError;

/// One upstream release asset to copy to a mirror release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReleaseAsset {
    /// Asset file name.
    pub name: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Download URL for the asset bytes.
    pub download_url: String,
}

/// Inputs to sync one release and its matched assets.
#[derive(Debug, Builder)]
pub struct ReleaseSyncRequest<'a> {
    /// Target mirror owner or org.
    pub owner: &'a str,
    /// Target mirror repo name.
    pub repo: &'a str,
    /// Release tag name.
    pub tag: &'a str,
    /// Optional release title.
    pub name: Option<&'a str>,
    /// Optional release notes body.
    pub body: Option<&'a str>,
    /// Create the mirror release before asset upload.
    #[bok(default)]
    pub create_release: bool,
    /// Mirror release ID when `create_release` is false.
    pub existing_release_id: Option<i64>,
    /// Host allowlist checked before asset download.
    pub allowed_hosts: &'a AllowedHosts,
    /// Upstream release assets to filter and copy.
    pub assets: &'a [SourceReleaseAsset],
    /// Glob matcher picking which asset names to copy.
    pub asset_matcher: &'a GlobMatcher,
    /// Max allowed bytes per asset (`0` means no cap).
    #[bok(default)]
    pub max_asset_bytes: u64,
    /// Max asset copies to run at once.
    #[bok(default = 4_usize)]
    pub max_parallel: usize,
}

/// Result of syncing one release and its assets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseSyncOutcome {
    /// Mirror release numeric ID.
    pub release_id: i64,
    /// True when the release was created on this run.
    pub created_release: bool,
    /// Sorted asset names uploaded to the mirror.
    pub uploaded_assets: Vec<String>,
    /// Sorted asset names skipped for being over `max_asset_bytes`.
    pub skipped_oversize: Vec<String>,
}

/// Syncs one release and copies matched assets under a bounded worker cap.
///
/// # Errors
///
/// Returns [`ForgeError::GitHub`] on API errors, [`ForgeError::Host`] on a
/// blocked asset host, or [`ForgeError::AssetTooLarge`] if an asset exceeds
/// `max_asset_bytes`.
pub async fn sync_release(
    client: &GitHubClient,
    request: &ReleaseSyncRequest<'_>,
) -> Result<ReleaseSyncOutcome, ForgeError> {
    let (release_id, created_release) = if request.create_release {
        (
            create_mirror_release(
                client,
                request.owner,
                request.repo,
                request.tag,
                request.name,
                request.body,
            )
            .await?,
            true,
        )
    } else {
        let id = request.existing_release_id.ok_or_else(|| {
            ForgeError::GitHub(GitHubError::Decode {
                operation: "sync_release",
                message: format!(
                    "missing existing release id for tag `{}` when create_release is false",
                    request.tag
                ),
            })
        })?;
        (id, false)
    };

    let mut to_upload = Vec::new();
    let mut skipped_oversize = Vec::new();
    for asset in request.assets {
        if !request.asset_matcher.is_match(&asset.name) {
            continue;
        }
        if request.max_asset_bytes > 0 && asset.size_bytes > request.max_asset_bytes {
            skipped_oversize.push(asset.name.clone());
            continue;
        }
        to_upload.push(asset.clone());
    }

    let permits = Arc::new(Semaphore::new(request.max_parallel.clamp(1, 16)));
    let allowed = Arc::new(request.allowed_hosts.clone());
    let mut join_set = JoinSet::new();
    for asset in to_upload {
        let sem = Arc::clone(&permits);
        let allowed_hosts = Arc::clone(&allowed);
        let client_clone = client.clone();
        let owner = request.owner.to_owned();
        let repo = request.repo.to_owned();
        let limit = request.max_asset_bytes;
        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.map_err(|err| {
                ForgeError::GitHub(GitHubError::Decode {
                    operation: "sync_release_semaphore",
                    message: err.to_string(),
                })
            })?;
            copy_single_asset(
                &client_clone,
                &allowed_hosts,
                &owner,
                &repo,
                release_id,
                &asset,
                limit,
            )
            .await
        });
    }

    let mut uploaded_assets = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        let name = joined.map_err(|err| {
            ForgeError::GitHub(GitHubError::Decode {
                operation: "sync_release_join",
                message: err.to_string(),
            })
        })??;
        uploaded_assets.push(name);
    }

    uploaded_assets.sort();
    skipped_oversize.sort();

    Ok(ReleaseSyncOutcome {
        release_id,
        created_release,
        uploaded_assets,
        skipped_oversize,
    })
}

async fn create_mirror_release(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    tag: &str,
    name: Option<&str>,
    body: Option<&str>,
) -> Result<i64, ForgeError> {
    let params = ReposCreateReleaseParams {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        body: ReposCreateReleaseBody {
            body: body.map(ToOwned::to_owned),
            discussion_category_name: None,
            draft: Some(false),
            generate_release_notes: Some(false),
            make_latest: None,
            name: name.map(ToOwned::to_owned),
            prerelease: Some(false),
            tag_name: tag.to_owned(),
            target_commitish: None,
        },
    };
    let created = match client.rest().repos_create_release(params).send().await {
        Ok(resp) => resp.into_value().body,
        Err(err) => {
            return Err(ForgeError::GitHub(
                client.map_rest_error("repos_create_release", err).await,
            ));
        }
    };
    created.id.ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "repos_create_release",
            message: format!("created release for tag `{tag}` omitted numeric id"),
        })
    })
}

async fn copy_single_asset(
    client: &GitHubClient,
    allowed_hosts: &AllowedHosts,
    owner: &str,
    repo: &str,
    release_id: i64,
    asset: &SourceReleaseAsset,
    max_asset_bytes: u64,
) -> Result<String, ForgeError> {
    let validated_url = allowed_hosts.validate_url(&asset.download_url)?;
    let response = client
        .http_client()
        .get(validated_url)
        .send()
        .await
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation: "download_release_asset",
                source: source.without_url(),
            })
        })?;
    let bytes = client
        .read_response_bytes("download_release_asset", response)
        .await?;
    let actual_size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if max_asset_bytes > 0 && actual_size > max_asset_bytes {
        return Err(ForgeError::AssetTooLarge {
            asset: asset.name.clone(),
            size: actual_size,
            limit: max_asset_bytes,
        });
    }

    let upload = ReposUploadReleaseAssetParams {
        label: None,
        name: asset.name.clone(),
        owner: owner.to_owned(),
        release_id,
        repo: repo.to_owned(),
        body: Some(bytes),
    };
    match client
        .rest()
        .repos_upload_release_asset(upload)
        .send()
        .await
    {
        Ok(_) => Ok(asset.name.clone()),
        Err(err) => Err(ForgeError::GitHub(
            client
                .map_rest_error("repos_upload_release_asset", err)
                .await,
        )),
    }
}
