//! URL, host-allowlist, UTC archive stamp, and release-sync helpers for
//! [`super`].

use std::{
    collections::BTreeSet,
    env, fs,
    io::Error as IoError,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use soro_forge::{
    AllowedHosts, ForgeError, GitHubClient, GitHubConfig, ReleaseSyncRequest, Token,
    fetch_release_by_tag, sync_release,
};
use soro_git::{HttpAuth, remote_host};

use super::execute::{MirrorExecContext, ReleaseCreateMode, RepoExecTarget};
use crate::{error::SdkError, lock_io::lockfile_path, ops::sync::resolve_https_auth};

pub(super) fn parse_github_slug(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))?;
    let (owner, repo) = rest.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

pub(super) fn env_github_token() -> Option<String> {
    ["SORO_GITHUB_TOKEN", "GITHUB_TOKEN", "GH_TOKEN"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|val| !val.trim().is_empty()))
}

pub(super) fn build_default_github_client(
    catalog: &ResolvedCatalog,
) -> Result<GitHubClient, SdkError> {
    let secret = env_github_token().ok_or_else(|| SdkError::Io {
        path: lockfile_path(&catalog.root_dir),
        source: IoError::other(
            "missing GitHub token for mirror sync (set SORO_GITHUB_TOKEN, GITHUB_TOKEN, or GH_TOKEN)",
        ),
    })?;
    let config = GitHubConfig::github_com(Token::new(secret))
        .with_user_agent(format!("soro-sdk/{}", env!("CARGO_PKG_VERSION")));
    Ok(GitHubClient::new(config).map_err(ForgeError::GitHub)?)
}

pub(super) fn resolve_mirror_git_auth(host: &str) -> Option<HttpAuth> {
    env_github_token()
        .map(|secret| HttpAuth::basic("x-access-token", secret))
        .or_else(|| resolve_https_auth(host))
}

pub(super) fn default_allowed_hosts(forge_host: &str, git_base_url: Option<&str>) -> AllowedHosts {
    let mut hosts = vec![
        forge_host.to_owned(),
        format!("api.{forge_host}"),
        format!("uploads.{forge_host}"),
        "objects.githubusercontent.com".to_owned(),
        "release-assets.githubusercontent.com".to_owned(),
    ];
    let mut allow_loopback = forge_host == "127.0.0.1" || forge_host == "localhost";
    if let Some(base) = git_base_url {
        let host = remote_host(base);
        if host == "127.0.0.1" || host == "localhost" {
            allow_loopback = true;
        }
        hosts.push(host.to_owned());
    }
    let allowed = AllowedHosts::new(hosts);
    if allow_loopback { allowed.allow_insecure_loopback_http() } else { allowed }
}

pub(super) fn mirror_object_dir(catalog: &ResolvedCatalog, repo: &ResolvedRepo) -> PathBuf {
    match repo.checkout {
        CheckoutMode::Remote => catalog.root_dir.join(".soro/mirrors").join(&repo.key),
        CheckoutMode::Clone | CheckoutMode::Submodule | CheckoutMode::Bare => {
            catalog.root_dir.join(&repo.rel_path)
        }
    }
}

pub(super) fn utc_archive_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_secs());
    let days = secs / 86_400;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn civil_from_days(days_since_epoch: u64) -> (u64, u64, u64) {
    let z = days_since_epoch + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

pub(super) fn mirror_remote_url(
    base_override: Option<&str>,
    forge_host: &str,
    mirror_slug: &str,
) -> String {
    if let Some(base) = base_override {
        format!("{}/{mirror_slug}.git", base.trim_end_matches('/'))
    } else {
        format!("https://{forge_host}/{mirror_slug}.git")
    }
}

pub(super) fn upstream_fetch_url(
    base_override: Option<&str>,
    canonical_upstream_url: &str,
) -> String {
    if let Some(base) = base_override
        && let Some((owner, repo)) = parse_github_slug(canonical_upstream_url)
    {
        return format!("{}/{owner}/{repo}.git", base.trim_end_matches('/'));
    }
    canonical_upstream_url.to_owned()
}

pub(super) fn ensure_parent_dir(path: &Path) -> Result<(), SdkError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| SdkError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

pub(super) async fn apply_release_sync(
    ctx: &MirrorExecContext<'_>,
    target: &RepoExecTarget<'_>,
    tag: &str,
    mode: ReleaseCreateMode,
    missing_assets: &[String],
) -> Result<(), SdkError> {
    let UpstreamProbe::Found {
        repo_id: _,
        canonical_url,
        default_branch: _,
        branches: _,
        all_branches: _,
        tags: _,
        all_tags: _,
        releases: _,
    } = target.upstream
    else {
        return Ok(());
    };
    let Some((up_owner, up_repo)) = parse_github_slug(canonical_url) else {
        return Ok(());
    };
    let source_release = fetch_release_by_tag(ctx.client, &up_owner, &up_repo, tag).await?;
    let (create_release, existing_id) = match mode {
        ReleaseCreateMode::Create => (true, None),
        ReleaseCreateMode::UpdateExisting => (
            false,
            Some(
                fetch_release_by_tag(ctx.client, target.mirror_org, target.mirror_name, tag)
                    .await?
                    .id,
            ),
        ),
    };
    let missing_set: BTreeSet<&str> = missing_assets.iter().map(String::as_str).collect();
    let assets_to_sync: Vec<_> = source_release
        .assets
        .into_iter()
        .filter(|asset| missing_set.contains(asset.name.as_str()))
        .collect();
    let asset_matcher = GlobMatcher::compile(
        target
            .repo
            .mirror
            .releases
            .assets
            .iter()
            .map(String::as_str),
        None,
    )?;
    let mut rel_req = ReleaseSyncRequest::builder()
        .owner(target.mirror_org)
        .repo(target.mirror_name)
        .tag(tag)
        .maybe_name(source_release.name.as_deref())
        .maybe_body(source_release.body.as_deref())
        .maybe_existing_release_id(existing_id)
        .maybe_uploads_base_url(ctx.options.uploads_base_url)
        .allowed_hosts(ctx.allowed_hosts)
        .assets(&assets_to_sync)
        .asset_matcher(&asset_matcher)
        .max_asset_bytes(target.repo.mirror.releases.max_asset_bytes)
        .build();
    rel_req.prerelease = source_release.prerelease;
    rel_req.create_release = create_release;
    let _ = sync_release(ctx.client, &rel_req).await?;
    Ok(())
}
