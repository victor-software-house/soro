//! GitHub release creation and asset copy.

use std::sync::Arc;

use bok::Builder;
use ctl_forge::{
    AllowedHosts,
    github::{
        GitHubClient, GitHubError,
        generated::{
            client::{ReposCreateReleaseParams, ReposUploadReleaseAssetParams},
            types::{ReposCreateReleaseBody, ReposCreateReleaseBodyMakeLatest},
        },
    },
};
use reqwest::{Client, Response, redirect::Policy};
use serde::Serialize;
use soro_core::GlobMatcher;
use tokio::{sync::Semaphore, task::JoinSet};

use crate::error::ForgeError;

/// Controls whether a created mirror release becomes the latest release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseMakeLatest {
    /// Mark this release as the repository's latest release.
    True,
    /// Do not mark this release as latest.
    False,
    /// Use GitHub's legacy date/semver latest logic.
    Legacy,
}

impl From<ReleaseMakeLatest> for ReposCreateReleaseBodyMakeLatest {
    fn from(value: ReleaseMakeLatest) -> Self {
        match value {
            ReleaseMakeLatest::True => Self::True,
            ReleaseMakeLatest::False => Self::False,
            ReleaseMakeLatest::Legacy => Self::Legacy,
        }
    }
}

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
    /// Mark the created mirror release as a prerelease.
    #[bok(default)]
    pub prerelease: bool,
    /// Control whether GitHub marks the created release as latest.
    pub make_latest: Option<ReleaseMakeLatest>,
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

struct AssetCopier {
    upload_client: GitHubClient,
    download_client: Client,
    allowed_hosts: AllowedHosts,
    max_asset_bytes: u64,
}

/// Syncs one release and copies matched assets under a bounded worker cap.
///
/// Upstream asset downloads use a dedicated credential-free HTTP client with
/// redirects disabled, enforcing `max_asset_bytes` before buffering each chunk.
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
        (create_mirror_release(client, request).await?, true)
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

    let download_client = Client::builder()
        .redirect(Policy::none())
        .build()
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation: "build_asset_download_client",
                source: source.without_url(),
            })
        })?;

    let permits = Arc::new(Semaphore::new(request.max_parallel.clamp(1, 16)));
    let copier = Arc::new(AssetCopier {
        upload_client: client.clone(),
        download_client,
        allowed_hosts: request.allowed_hosts.clone(),
        max_asset_bytes: request.max_asset_bytes,
    });
    let mut join_set = JoinSet::new();
    for asset in to_upload {
        let sem = Arc::clone(&permits);
        let worker = Arc::clone(&copier);
        let upload_template = ReposUploadReleaseAssetParams {
            label: None,
            name: asset.name.clone(),
            owner: request.owner.to_owned(),
            release_id,
            repo: request.repo.to_owned(),
            body: None,
        };
        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.map_err(|err| {
                ForgeError::GitHub(GitHubError::Decode {
                    operation: "sync_release_semaphore",
                    message: err.to_string(),
                })
            })?;
            copy_single_asset(&worker, upload_template, &asset).await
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
    request: &ReleaseSyncRequest<'_>,
) -> Result<i64, ForgeError> {
    let params = ReposCreateReleaseParams {
        owner: request.owner.to_owned(),
        repo: request.repo.to_owned(),
        body: ReposCreateReleaseBody {
            body: request.body.map(ToOwned::to_owned),
            discussion_category_name: None,
            draft: Some(false),
            generate_release_notes: Some(false),
            make_latest: request.make_latest.map(Into::into),
            name: request.name.map(ToOwned::to_owned),
            prerelease: Some(request.prerelease),
            tag_name: request.tag.to_owned(),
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
            message: format!(
                "created release for tag `{}` omitted numeric id",
                request.tag
            ),
        })
    })
}

async fn copy_single_asset(
    copier: &AssetCopier,
    mut upload: ReposUploadReleaseAssetParams,
    asset: &SourceReleaseAsset,
) -> Result<String, ForgeError> {
    let bytes = download_asset_bounded(
        &copier.download_client,
        &copier.allowed_hosts,
        asset,
        copier.max_asset_bytes,
    )
    .await?;
    upload.body = Some(bytes);

    match copier
        .upload_client
        .rest()
        .repos_upload_release_asset(upload)
        .send()
        .await
    {
        Ok(_) => Ok(asset.name.clone()),
        Err(err) => Err(ForgeError::GitHub(
            copier
                .upload_client
                .map_rest_error("repos_upload_release_asset", err)
                .await,
        )),
    }
}

async fn download_asset_bounded(
    download_client: &Client,
    allowed_hosts: &AllowedHosts,
    asset: &SourceReleaseAsset,
    max_asset_bytes: u64,
) -> Result<Vec<u8>, ForgeError> {
    let validated_url = allowed_hosts.validate_url(&asset.download_url)?;
    let mut response = download_client
        .get(validated_url)
        .send()
        .await
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation: "download_release_asset",
                source: source.without_url(),
            })
        })?;
    check_download_head(&response, &asset.name, max_asset_bytes)?;

    let mut bytes = Vec::new();
    let mut total = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(|source| {
        ForgeError::GitHub(GitHubError::Transport {
            operation: "download_release_asset",
            source: source.without_url(),
        })
    })? {
        let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        total = total.saturating_add(chunk_len);
        if max_asset_bytes > 0 && total > max_asset_bytes {
            return Err(ForgeError::AssetTooLarge {
                asset: asset.name.clone(),
                size: total,
                limit: max_asset_bytes,
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn check_download_head(
    response: &Response,
    asset_name: &str,
    max_asset_bytes: u64,
) -> Result<(), ForgeError> {
    let status = response.status();
    match (status.is_success(), response.content_length()) {
        (false, _) => Err(ForgeError::GitHub(GitHubError::HttpStatus {
            operation: "download_release_asset",
            status: status.as_u16(),
            rate_limit_remaining: None,
            retry_after: None,
            body: format!("asset download returned HTTP {status}"),
        })),
        (true, Some(content_len)) if max_asset_bytes > 0 && content_len > max_asset_bytes => {
            Err(ForgeError::AssetTooLarge {
                asset: asset_name.to_owned(),
                size: content_len,
                limit: max_asset_bytes,
            })
        }
        (true, _) => Ok(()),
    }
}
