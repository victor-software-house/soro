//! GitHub release creation and asset copy.

use std::{sync::Arc, time::Duration};

use bok::Builder;
use ctl_forge::{
    AllowedHosts,
    github::{
        GitHubClient, GitHubError,
        generated::{
            client::{ReposCreateReleaseParams, ReposGetReleaseByTagParams},
            types::{ReposCreateReleaseBody, ReposCreateReleaseBodyMakeLatest},
        },
    },
};
use reqwest::{
    Client, Response, Url,
    header::{CONTENT_TYPE, LOCATION},
    redirect::Policy,
};
use serde::Serialize;
use soro_core::GlobMatcher;
use tokio::{sync::Semaphore, task::JoinSet};

use crate::error::ForgeError;

/// Default maximum asset size copied into memory (128 MiB). Set
/// `max_asset_bytes` to `0` to disable the size cap explicitly.
pub const DEFAULT_MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;

const MAX_DOWNLOAD_REDIRECTS: usize = 5;
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);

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

/// Metadata and downloadable assets fetched for one GitHub release by tag.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FetchedRelease {
    /// Numeric GitHub release ID.
    pub id: i64,
    /// Release tag name.
    pub tag: String,
    /// Optional release title.
    pub name: Option<String>,
    /// Optional release notes body.
    pub body: Option<String>,
    /// Whether this release is a prerelease.
    pub prerelease: bool,
    /// Downloadable release assets.
    pub assets: Vec<SourceReleaseAsset>,
}

/// Fetches a GitHub release by tag name along with its downloadable assets.
///
/// # Errors
///
/// Returns [`ForgeError::GitHub`] if the REST request fails or omits the
/// numeric release ID.
pub async fn fetch_release_by_tag(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    tag: &str,
) -> Result<FetchedRelease, ForgeError> {
    let params = ReposGetReleaseByTagParams {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        tag: tag.to_owned(),
    };
    let release = match client.rest().repos_get_release_by_tag(params).send().await {
        Ok(resp) => resp.into_value(),
        Err(err) => {
            return Err(ForgeError::GitHub(
                client.map_rest_error("repos_get_release_by_tag", err).await,
            ));
        }
    };
    let id = release.id.ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "repos_get_release_by_tag",
            message: format!("release for tag `{tag}` omitted numeric id"),
        })
    })?;
    let assets = release
        .assets
        .unwrap_or_default()
        .into_iter()
        .filter_map(|asset| {
            let name = asset.name?;
            let download_url = asset.browser_download_url?;
            let size_bytes = asset
                .size
                .and_then(|size| u64::try_from(size).ok())
                .unwrap_or(0);
            Some(SourceReleaseAsset {
                name,
                size_bytes,
                download_url,
            })
        })
        .collect();
    Ok(FetchedRelease {
        id,
        tag: release.tag_name.unwrap_or_else(|| tag.to_owned()),
        name: release.name,
        body: release.body,
        prerelease: release.prerelease.unwrap_or(false),
        assets,
    })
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
    /// Optional explicit uploads host base URL (for example
    /// `https://uploads.github.com`). When omitted, uses the `upload_url`
    /// returned by GitHub or derives `https://uploads.<host>`.
    pub uploads_base_url: Option<&'a str>,
    /// Host allowlist checked before every asset download hop and upload.
    pub allowed_hosts: &'a AllowedHosts,
    /// Upstream release assets to filter and copy.
    pub assets: &'a [SourceReleaseAsset],
    /// Glob matcher picking which asset names to copy.
    pub asset_matcher: &'a GlobMatcher,
    /// Max allowed bytes per asset (`0` disables the cap).
    #[bok(default = DEFAULT_MAX_ASSET_BYTES)]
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
    upload_endpoint: String,
    max_asset_bytes: u64,
}

/// Syncs one release and copies matched assets under a bounded worker cap.
///
/// Upstream asset downloads use a dedicated credential-free HTTP client with
/// bounded manual redirect validation against `allowed_hosts`, connect/read
/// timeouts, and streaming `max_asset_bytes` enforcement before buffering.
/// All spawned asset tasks are drained before returning any failure.
///
/// # Errors
///
/// Returns [`ForgeError::GitHub`] on API errors, [`ForgeError::Host`] on a
/// blocked download, redirect, or upload host, or [`ForgeError::AssetTooLarge`]
/// if an asset exceeds `max_asset_bytes`.
pub async fn sync_release(
    client: &GitHubClient,
    request: &ReleaseSyncRequest<'_>,
) -> Result<ReleaseSyncOutcome, ForgeError> {
    let preliminary_endpoint = resolve_upload_endpoint(client, request, 0, None);
    let _ = request.allowed_hosts.validate_url(&preliminary_endpoint)?;

    let (release_id, created_release, returned_upload_url) = if request.create_release {
        let (id, upload_url) = create_mirror_release(client, request).await?;
        (id, true, upload_url)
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
        (id, false, None)
    };

    let upload_endpoint =
        resolve_upload_endpoint(client, request, release_id, returned_upload_url.as_deref());
    let _ = request.allowed_hosts.validate_url(&upload_endpoint)?;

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
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .read_timeout(DOWNLOAD_READ_TIMEOUT)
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
        upload_endpoint,
        max_asset_bytes: request.max_asset_bytes,
    });
    let mut join_set = JoinSet::new();
    for asset in to_upload {
        let sem = Arc::clone(&permits);
        let worker = Arc::clone(&copier);
        join_set.spawn(async move {
            let _permit = sem.acquire_owned().await.map_err(|err| {
                ForgeError::GitHub(GitHubError::Decode {
                    operation: "sync_release_semaphore",
                    message: err.to_string(),
                })
            })?;
            copy_single_asset(&worker, &asset).await
        });
    }

    let mut uploaded_assets = Vec::new();
    let mut first_error = None;
    while let Some(joined) = join_set.join_next().await {
        let result = joined
            .map_err(|err| {
                ForgeError::GitHub(GitHubError::Decode {
                    operation: "sync_release_join",
                    message: err.to_string(),
                })
            })
            .and_then(|inner| inner);
        match result {
            Ok(name) => uploaded_assets.push(name),
            Err(err) => {
                first_error.get_or_insert(err);
            }
        }
    }
    if let Some(err) = first_error {
        return Err(err);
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
) -> Result<(i64, Option<String>), ForgeError> {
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
    let id = created.id.ok_or_else(|| {
        ForgeError::GitHub(GitHubError::Decode {
            operation: "repos_create_release",
            message: format!(
                "created release for tag `{}` omitted numeric id",
                request.tag
            ),
        })
    })?;
    Ok((id, created.upload_url))
}

fn resolve_upload_endpoint(
    client: &GitHubClient,
    request: &ReleaseSyncRequest<'_>,
    release_id: i64,
    returned_upload_url: Option<&str>,
) -> String {
    if let Some(base) = request.uploads_base_url {
        let trimmed = base.trim_end_matches('/');
        return format!(
            "{trimmed}/repos/{}/{}/releases/{release_id}/assets",
            request.owner, request.repo
        );
    }
    if let Some(template) = returned_upload_url {
        let stripped = template.split('{').next().unwrap_or(template);
        if !stripped.is_empty() {
            return stripped.to_owned();
        }
    }
    let api_base = client.api_base_url().trim_end_matches('/');
    let derived_base = api_base.strip_prefix("https://api.").map_or_else(
        || {
            api_base
                .strip_suffix("/api/v3")
                .map_or_else(|| api_base.to_owned(), |root| format!("{root}/api/uploads"))
        },
        |rest| format!("https://uploads.{rest}"),
    );
    format!(
        "{derived_base}/repos/{}/{}/releases/{release_id}/assets",
        request.owner, request.repo
    )
}

async fn copy_single_asset(
    copier: &AssetCopier,
    asset: &SourceReleaseAsset,
) -> Result<String, ForgeError> {
    let bytes = download_asset_bounded(
        &copier.download_client,
        &copier.allowed_hosts,
        asset,
        copier.max_asset_bytes,
    )
    .await?;

    let upload_url = copier.allowed_hosts.validate_url(&copier.upload_endpoint)?;
    let response = copier
        .upload_client
        .http_client()
        .post(upload_url)
        .query(&[("name", asset.name.as_str())])
        .header(CONTENT_TYPE, "application/octet-stream")
        .body(bytes)
        .send()
        .await
        .map_err(|source| {
            ForgeError::GitHub(GitHubError::Transport {
                operation: "upload_release_asset",
                source: source.without_url(),
            })
        })?;
    let _ = copier
        .upload_client
        .read_response_bytes("upload_release_asset", response)
        .await?;
    Ok(asset.name.clone())
}

async fn download_asset_bounded(
    download_client: &Client,
    allowed_hosts: &AllowedHosts,
    asset: &SourceReleaseAsset,
    max_asset_bytes: u64,
) -> Result<Vec<u8>, ForgeError> {
    let mut current_url = allowed_hosts.validate_url(&asset.download_url)?;
    let mut response = send_download_hop(download_client, current_url.clone()).await?;

    for _ in 0..MAX_DOWNLOAD_REDIRECTS {
        if !response.status().is_redirection() {
            break;
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|hdr| hdr.to_str().ok())
            .ok_or_else(|| {
                ForgeError::GitHub(GitHubError::Decode {
                    operation: "download_release_asset",
                    message: format!(
                        "redirect HTTP {} for `{}` omitted Location header",
                        response.status(),
                        asset.name
                    ),
                })
            })?;
        let next_url = current_url.join(location).map_err(|err| {
            ForgeError::GitHub(GitHubError::Decode {
                operation: "download_release_asset",
                message: format!("invalid redirect URL for `{}`: {err}", asset.name),
            })
        })?;
        current_url = allowed_hosts.validate_url(next_url.as_str())?;
        response = send_download_hop(download_client, current_url.clone()).await?;
    }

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

async fn send_download_hop(download_client: &Client, url: Url) -> Result<Response, ForgeError> {
    download_client.get(url).send().await.map_err(|source| {
        ForgeError::GitHub(GitHubError::Transport {
            operation: "download_release_asset",
            source: source.without_url(),
        })
    })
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
