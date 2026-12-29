//! Optional `forkctl --format json` lag integration for linked downstream
//! forks.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use soro_core::ResolvedCatalog;

use crate::{
    error::SdkError,
    findings::CatalogFinding,
    process::{ChildSpec, EnvPolicy, run_child},
};

/// Parsed lag report returned by `forkctl --format json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForkLagReport {
    /// Catalog repo key owning the `fork:` link.
    pub repo_key: String,
    /// Downstream fork slug (`owner/repo`).
    pub fork_repo: String,
    /// Commits the downstream fork lags behind its upstream mirror.
    pub behind_commits: u64,
    /// Commits ahead in the downstream fork stack.
    pub ahead_commits: u64,
    /// Short summary string from `forkctl`.
    pub summary: String,
}

#[derive(Debug, Deserialize)]
struct RawForkctlStatus {
    behind: u64,
    ahead: u64,
    #[serde(default)]
    summary: Option<String>,
}

/// Parses `forkctl status --format json` output into a typed [`ForkLagReport`].
///
/// # Errors
///
/// Returns [`SdkError::ForkctlParse`] if `stdout` is not valid JSON matching
/// the `forkctl` envelope or object shape.
pub fn parse_forkctl_status_json(
    repo_key: &str,
    fork_repo: &str,
    stdout: &str,
) -> Result<ForkLagReport, SdkError> {
    let parsed: serde_json::Value =
        serde_json::from_str(stdout).map_err(|err| SdkError::ForkctlParse {
            reason: err.to_string(),
        })?;
    let payload = parsed
        .get("data")
        .or_else(|| parsed.get("status"))
        .unwrap_or(&parsed);
    let raw: RawForkctlStatus =
        serde_json::from_value(payload.clone()).map_err(|err| SdkError::ForkctlParse {
            reason: err.to_string(),
        })?;
    let summary = raw
        .summary
        .unwrap_or_else(|| format!("{} behind, {} ahead", raw.behind, raw.ahead));
    Ok(ForkLagReport {
        repo_key: repo_key.to_owned(),
        fork_repo: fork_repo.to_owned(),
        behind_commits: raw.behind,
        ahead_commits: raw.ahead,
        summary,
    })
}

/// Queries `forkctl_bin` (`status --format json`) for every catalog repo with a
/// `fork:` link and emits [`CatalogFinding::ForkLagging`] when behind > 0.
///
/// # Errors
///
/// Returns [`SdkError`] if spawning `forkctl` fails, times out, exits non-zero,
/// or returns malformed JSON.
pub async fn check_fork_lag(
    catalog: &ResolvedCatalog,
    forkctl_bin: &str,
) -> Result<(Vec<ForkLagReport>, Vec<CatalogFinding>), SdkError> {
    let mut reports = Vec::new();
    let mut findings = Vec::new();
    let args = vec![
        "status".to_owned(),
        "--format".to_owned(),
        "json".to_owned(),
    ];
    let env = BTreeMap::new();

    for repo in catalog.repos.values() {
        let Some(fork) = repo.entry.fork.as_ref() else {
            continue;
        };
        let cwd = fork.path.as_deref().map_or_else(
            || catalog.root_dir.join(&repo.rel_path),
            |p| catalog.root_dir.join(p),
        );
        if !cwd.exists() {
            if fork.path.is_some() {
                findings.push(CatalogFinding::MissingCheckout {
                    repo_key: repo.key.clone(),
                    path: cwd.display().to_string(),
                });
            }
            continue;
        }
        let output = run_child(
            &ChildSpec::builder()
                .program(forkctl_bin)
                .args(&args)
                .cwd(&cwd)
                .env(&env)
                .env_policy(EnvPolicy::InheritOverlay)
                .timeout_secs(catalog.manifest.catalog.timeouts.task)
                .build(),
        )
        .await?;
        let report = parse_forkctl_status_json(&repo.key, &fork.repo, &output.stdout)?;
        if report.behind_commits > 0 {
            findings.push(CatalogFinding::ForkLagging {
                repo_key: repo.key.clone(),
                fork_repo: fork.repo.clone(),
                behind_commits: report.behind_commits,
            });
        }
        reports.push(report);
    }

    Ok((reports, findings))
}
