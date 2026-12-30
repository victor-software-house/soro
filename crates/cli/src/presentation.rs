//! Semantic `ctl-core` presentation models for `soro` commands.

use std::collections::BTreeMap;

use ctl_core::{
    prelude::{Column, Document, Fields, Notice, NoticeLevel, Outcome, Present, Table},
    shell::Script,
};
use serde::Serialize;
use soro_sdk::{
    CatalogFinding, CatalogSyncSummary, FindingSeverity, ForkLagReport, InitSummary, LockSummary,
    ProbeFailure, RepoCommandReport, RepoStatusRow, core::ResolvedRepo, daemon::DaemonStatus,
};

/// Unified command output rendered by `ctl-core`.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Report {
    Init(InitSummary),
    List(ListReport),
    Tree(TreeReport),
    Status(StatusReport),
    Lock(LockReport),
    Sync(CatalogSyncSummary),
    Check(CheckReport),
    Task(TaskReport),
    DaemonStatus(DaemonStatus),
    DaemonAction(DaemonActionReport),
    DaemonUnit(DaemonUnitReport),
    Script(Script),
}

impl Present for Report {
    fn present(&self) -> Document {
        match self {
            Self::Init(report) => present_init(report),
            Self::List(report) => report.present(),
            Self::Tree(report) => report.present(),
            Self::Status(report) => report.present(),
            Self::Lock(report) => report.present(),
            Self::Sync(report) => present_sync(report),
            Self::Check(report) => report.present(),
            Self::Task(report) => report.present(),
            Self::DaemonStatus(report) => present_daemon_status(report),
            Self::DaemonAction(report) => report.present(),
            Self::DaemonUnit(report) => report.present(),
            Self::Script(script) => script.present(),
        }
    }

    fn outcome(&self) -> Outcome {
        match self {
            Self::Lock(report) => report.outcome(),
            Self::Check(report) => report.outcome(),
            Self::Task(report) => report.outcome(),
            Self::Init(_)
            | Self::List(_)
            | Self::Tree(_)
            | Self::Status(_)
            | Self::Sync(_)
            | Self::DaemonStatus(_)
            | Self::DaemonAction(_)
            | Self::DaemonUnit(_)
            | Self::Script(_) => Outcome::Success,
        }
    }
}

fn present_init(summary: &InitSummary) -> Document {
    Document::new().fields(
        Fields::new()
            .row("manifest", summary.manifest_path.clone())
            .row("format", summary.format.as_str().to_owned())
            .row("created", summary.created.to_string()),
    )
}

/// Output of `soro list`.
#[derive(Debug, Serialize)]
pub(crate) struct ListReport {
    pub(crate) catalog_path: String,
    pub(crate) repos: Vec<ResolvedRepo>,
}

impl Present for ListReport {
    fn present(&self) -> Document {
        if self.repos.is_empty() {
            return Document::new().paragraph("No repositories matched.");
        }
        let mut table = Table::new([
            Column::id("repo"),
            Column::text("group"),
            Column::text("checkout"),
            Column::text("path"),
            Column::text("pin"),
            Column::text("tags"),
        ]);
        for row in &self.repos {
            table = table.row([
                row.key.clone(),
                row.entry.group.clone().unwrap_or_else(|| "-".to_owned()),
                row.checkout.as_str().to_owned(),
                row.rel_path.display().to_string(),
                row.entry.pin.clone(),
                row.entry.tags.join(", "),
            ]);
        }
        Document::new().table(table)
    }
}

/// Output of `soro tree`.
#[derive(Debug, Serialize)]
pub(crate) struct TreeReport {
    pub(crate) root_dir: String,
    pub(crate) groups: BTreeMap<String, Vec<String>>,
}

impl Present for TreeReport {
    fn present(&self) -> Document {
        if self.groups.is_empty() {
            return Document::new().paragraph("No repositories matched.");
        }
        let mut table = Table::new([Column::id("group"), Column::text("entry")]);
        for (group, entries) in &self.groups {
            for entry in entries {
                table = table.row([group.clone(), entry.clone()]);
            }
        }
        Document::new()
            .fields(Fields::new().row("root", self.root_dir.clone()))
            .table(table)
    }
}

/// Output of `soro status`.
#[derive(Debug, Serialize)]
pub(crate) struct StatusReport {
    pub(crate) root_dir: String,
    pub(crate) lock_present: bool,
    pub(crate) repos: Vec<RepoStatusRow>,
    pub(crate) forks: Vec<ForkLagReport>,
}

impl Present for StatusReport {
    fn present(&self) -> Document {
        let mut doc = Document::new().fields(
            Fields::new()
                .row("root", self.root_dir.clone())
                .row(
                    "lockfile",
                    if self.lock_present { "present" } else { "missing" },
                )
                .row("repos", self.repos.len().to_string()),
        );
        if !self.repos.is_empty() {
            let mut table = Table::new([
                Column::id("repo"),
                Column::text("checkout"),
                Column::text("present"),
                Column::text("dirty"),
                Column::text("lock"),
                Column::text("path"),
            ]);
            for row in &self.repos {
                table = table.row([
                    row.repo_key.clone(),
                    row.checkout.as_str().to_owned(),
                    if row.present { "yes" } else { "no" }.to_owned(),
                    if row.dirty { "dirty" } else { "clean" }.to_owned(),
                    row.lock_status.clone(),
                    row.rel_path.clone(),
                ]);
            }
            doc = doc.table(table);
        }
        if !self.forks.is_empty() {
            let mut ftable = Table::new([
                Column::id("repo"),
                Column::text("fork"),
                Column::text("lag"),
            ]);
            for fork in &self.forks {
                ftable = ftable.row([
                    fork.repo_key.clone(),
                    fork.fork_repo.clone(),
                    fork.summary.clone(),
                ]);
            }
            doc = doc.heading("Forks").table(ftable);
        }
        doc
    }
}

/// Output of `soro lock`.
#[derive(Debug, Serialize)]
pub(crate) struct LockReport {
    pub(crate) check: bool,
    #[serde(flatten)]
    pub(crate) summary: LockSummary,
}

impl Present for LockReport {
    fn present(&self) -> Document {
        let status = match (self.check, self.summary.drifted, self.summary.wrote) {
            (true, true, _) => "drift",
            (true, false, _) => "up-to-date",
            (false, _, true) => "written",
            (false, _, false) => "unchanged",
        };
        Document::new().fields(
            Fields::new()
                .row("lockfile", self.summary.lock_path.clone())
                .row("repos", self.summary.repo_count.to_string())
                .row("refs", self.summary.refs_mode.as_str().to_owned())
                .row("status", status),
        )
    }

    fn outcome(&self) -> Outcome {
        if self.check && self.summary.drifted {
            Outcome::Error
        } else {
            Outcome::Success
        }
    }
}

fn present_sync(report: &CatalogSyncSummary) -> Document {
    let summary = &report.checkout;
    let mut doc = Document::new().fields(
        Fields::new()
            .row("root", summary.root_dir.clone())
            .row("dry_run", summary.dry_run.to_string())
            .row("gitmodules_updated", summary.gitmodules_updated.to_string())
            .row("lock_updated", summary.lock_updated.to_string()),
    );
    if !summary.repos.is_empty() {
        let mut table = Table::new([
            Column::id("repo"),
            Column::text("checkout"),
            Column::text("action"),
            Column::text("hooks"),
            Column::text("path"),
        ]);
        for row in &summary.repos {
            table = table.row([
                row.repo_key.clone(),
                row.checkout.as_str().to_owned(),
                row.action.clone(),
                row.hooks_run.to_string(),
                row.rel_path.clone(),
            ]);
        }
        doc = doc.table(table);
    }
    if !report.mirrors.is_empty() {
        let mut mtable = Table::new([
            Column::id("repo"),
            Column::text("mirror"),
            Column::text("status"),
            Column::text("pushed"),
            Column::text("archived"),
            Column::text("releases"),
        ]);
        for mirror in &report.mirrors {
            mtable = mtable.row([
                mirror.repo_key.clone(),
                mirror.mirror_repo.clone(),
                mirror.status.as_str().to_owned(),
                mirror.refs_pushed.to_string(),
                mirror.refs_archived.to_string(),
                mirror.releases_synced.to_string(),
            ]);
        }
        doc = doc.heading("Mirrors").table(mtable);
    }
    doc
}

/// Output of `soro check`.
#[derive(Debug, Serialize)]
pub(crate) struct CheckReport {
    pub(crate) ok: bool,
    pub(crate) strict: bool,
    pub(crate) error_count: usize,
    pub(crate) warning_count: usize,
    pub(crate) findings: Vec<CatalogFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) probe_failures: Vec<ProbeFailure>,
}

impl Present for CheckReport {
    fn present(&self) -> Document {
        let mut doc = Document::new().fields(
            Fields::new()
                .row("status", if self.ok { "ok" } else { "failed" })
                .row("errors", self.error_count.to_string())
                .row("warnings", self.warning_count.to_string()),
        );
        for finding in &self.findings {
            let level = match finding.severity() {
                FindingSeverity::Error => NoticeLevel::Error,
                FindingSeverity::Warning => NoticeLevel::Warning,
            };
            doc = doc.notice(Notice::new(level, format_finding(finding)));
        }
        for failure in &self.probe_failures {
            let level = match failure.severity() {
                FindingSeverity::Error => NoticeLevel::Error,
                FindingSeverity::Warning => NoticeLevel::Warning,
            };
            let msg = if failure.used_cached_tips {
                format!(
                    "repo `{}` live upstream probe failed ({}); compared cached remote tips",
                    failure.repo_key, failure.reason
                )
            } else {
                format!(
                    "repo `{}` live upstream probe failed ({})",
                    failure.repo_key, failure.reason
                )
            };
            doc = doc.notice(Notice::new(level, msg));
        }
        doc
    }

    fn outcome(&self) -> Outcome {
        if self.ok { Outcome::Success } else { Outcome::Error }
    }
}

fn format_finding(finding: &CatalogFinding) -> String {
    match finding {
        CatalogFinding::MissingLockfile { path } => format!("missing lockfile at {path}"),
        CatalogFinding::LockRepoMissing { repo_key } => {
            format!("repo `{repo_key}` is missing from catalog.lock")
        }
        CatalogFinding::LockRepoExtra { repo_key } => {
            format!("stale repo `{repo_key}` in catalog.lock is not in catalog")
        }
        CatalogFinding::LockUpstreamDrift {
            repo_key,
            manifest_url,
            locked_url,
        } => format!("repo `{repo_key}` upstream drifted: {locked_url} -> {manifest_url}"),
        CatalogFinding::MissingCheckout { repo_key, path } => {
            format!("repo `{repo_key}` checkout missing at {path}")
        }
        CatalogFinding::DirtyCheckout { repo_key, path } => {
            format!("repo `{repo_key}` has uncommitted edits at {path}")
        }
        CatalogFinding::SubmoduleDrift { path, detail } => {
            format!("submodule `{path}` drift: {detail}")
        }
        CatalogFinding::MirrorUnprovisioned {
            repo_key,
            mirror_repo,
        } => format!("repo `{repo_key}` mirror `{mirror_repo}` is not provisioned"),
        CatalogFinding::MirrorBehind {
            repo_key,
            branch,
            mirror_oid,
            upstream_oid,
        } => format!(
            "repo `{repo_key}` mirror branch `{branch}` lags upstream ({mirror_oid} != {upstream_oid})"
        ),
        CatalogFinding::UpstreamDeleted { repo_key, url } => {
            format!("repo `{repo_key}` upstream is marked deleted ({url})")
        }
        CatalogFinding::ForkLagging {
            repo_key,
            fork_repo,
            behind_commits,
        } => format!(
            "repo `{repo_key}` fork `{fork_repo}` trails its mirror by {behind_commits} commit(s)"
        ),
    }
}

/// Output of `soro run` and `soro exec`.
#[derive(Debug, Serialize)]
pub(crate) struct TaskReport {
    pub(crate) label: String,
    pub(crate) results: Vec<RepoCommandReport>,
}

impl Present for TaskReport {
    fn present(&self) -> Document {
        let mut doc = Document::new().fields(
            Fields::new()
                .row("command", self.label.clone())
                .row("repos", self.results.len().to_string()),
        );
        if !self.results.is_empty() {
            let mut table = Table::new([
                Column::id("repo"),
                Column::text("status"),
                Column::text("output"),
            ]);
            for row in &self.results {
                let status = if row.error.is_some() {
                    "failed"
                } else if row.skipped_missing {
                    "skipped"
                } else {
                    "ok"
                };
                let preview = row.error.as_deref().unwrap_or_else(|| row.stdout.trim());
                table = table.row([row.repo_key.clone(), status.to_owned(), preview.to_owned()]);
            }
            doc = doc.table(table);
        }
        doc
    }

    fn outcome(&self) -> Outcome {
        if self.results.iter().any(|row| row.error.is_some()) {
            Outcome::Error
        } else {
            Outcome::Success
        }
    }
}

fn present_daemon_status(status: &DaemonStatus) -> Document {
    Document::new().fields(
        Fields::new()
            .row("pid", status.pid.to_string())
            .row("protocol", status.protocol.to_string())
            .row("cached_entries", status.cached_entries.to_string())
            .row("max_frame_bytes", status.max_frame_bytes.to_string())
            .row("socket", status.socket_path.clone()),
    )
}

/// Output of `soro daemon stop|install|uninstall|start`.
#[derive(Debug, Serialize)]
pub(crate) struct DaemonActionReport {
    pub(crate) action: String,
    pub(crate) target: String,
    pub(crate) ok: bool,
}

impl Present for DaemonActionReport {
    fn present(&self) -> Document {
        Document::new().fields(
            Fields::new()
                .row("action", self.action.clone())
                .row("target", self.target.clone())
                .row("ok", self.ok.to_string()),
        )
    }
}

/// Output of `soro daemon unit`.
#[derive(Debug, Serialize)]
pub(crate) struct DaemonUnitReport {
    pub(crate) target: String,
    pub(crate) socket_unit: Option<String>,
    pub(crate) service_unit: String,
}

impl Present for DaemonUnitReport {
    fn present(&self) -> Document {
        let mut doc = Document::new().fields(Fields::new().row("target", self.target.clone()));
        if let Some(socket) = self.socket_unit.as_deref() {
            doc = doc
                .heading("Socket unit")
                .code_block("ini", socket.to_owned());
        }
        let lang = if self.target == "launchd" { "xml" } else { "ini" };
        doc.heading("Service unit")
            .code_block(lang, self.service_unit.clone())
    }
}
