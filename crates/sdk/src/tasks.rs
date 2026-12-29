//! Workspace task fan-out, ad-hoc exec, and lifecycle hook runners.

use std::{
    collections::BTreeMap,
    io::{Error as IoError, ErrorKind},
    path::Path,
    sync::Arc,
};

use bok::{Builder, EnumStr};
use serde::Serialize;
use soro_core::{
    CheckoutMode, ResolvedCatalog, ResolvedRepo, TargetExpr, TargetSubject, TaskCommand,
};
use tokio::task::JoinSet;

use crate::{
    error::SdkError,
    process::{ChildSpec, EnvPolicy, run_child},
    scheduler::WorkScheduler,
};

/// Lifecycle hook phase supported by `soro`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum HookPhase {
    /// Commands run after a checkout is created.
    PostClone,
    /// Commands run after `soro sync` updates a repo.
    PostSync,
    /// Commands run during pre-commit checks.
    PreCommit,
    /// Commands run during pre-push checks.
    PrePush,
}

/// Filter options selecting which catalog repos a task or command runs in.
#[derive(Debug, Clone, Default, Builder)]
pub struct RepoFilter<'a> {
    /// Named target expression from `targets:` in the catalog.
    pub target: Option<&'a str>,
    /// Inline boolean target expression (`&&`, `||`, `!`).
    pub tags_expr: Option<&'a str>,
    /// Explicit repo keys to include.
    #[bok(default = &[])]
    pub only_repos: &'a [String],
}

/// Result of running a task or ad-hoc command inside one repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoCommandReport {
    /// Catalog repo key.
    pub repo_key: String,
    /// Relative path where the command ran.
    pub rel_path: String,
    /// True when the repo was skipped because its checkout was absent and
    /// `ignore_missing` was set.
    pub skipped_missing: bool,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// Non-`None` error detail when this repo failed while sibling repos ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Options for [`run_task`] and [`exec_command`].
#[derive(Debug, Clone, Default, Builder)]
pub struct RunOptions<'a> {
    /// Repo filter narrowing which repos run.
    #[bok(default)]
    pub filter: RepoFilter<'a>,
    /// Override parallel execution (`None` uses the task's `parallel` setting).
    pub parallel: Option<bool>,
    /// Skip repos whose local checkout directory does not exist.
    #[bok(default)]
    pub ignore_missing: bool,
    /// Environment policy for child processes.
    #[bok(default)]
    pub env_policy: EnvPolicy,
    /// Extra environment variables merged into every child invocation.
    pub extra_env: Option<&'a BTreeMap<String, String>>,
    /// Per-command timeout override in seconds (`None` uses task or catalog
    /// default).
    pub timeout_secs: Option<u64>,
}

/// Resolves matching repos from `catalog` in deterministic key order.
///
/// # Errors
///
/// Returns [`SdkError::TargetNotFound`], [`SdkError::RepoNotFound`], or
/// [`SdkError::Core`] if a filter expression fails to parse.
pub fn select_repos<'a>(
    catalog: &'a ResolvedCatalog,
    filter: &RepoFilter<'_>,
) -> Result<Vec<&'a ResolvedRepo>, SdkError> {
    for key in filter.only_repos {
        if !catalog.repos.contains_key(key) {
            return Err(SdkError::RepoNotFound { key: key.clone() });
        }
    }

    let target_expr = match filter.target {
        Some(name) => {
            let raw =
                catalog
                    .manifest
                    .targets
                    .get(name)
                    .ok_or_else(|| SdkError::TargetNotFound {
                        name: name.to_owned(),
                    })?;
            Some(TargetExpr::parse(raw)?)
        }
        None => None,
    };
    let inline_expr = filter.tags_expr.map(TargetExpr::parse).transpose()?;

    let mut out = Vec::new();
    for repo in catalog.repos.values() {
        if !filter.only_repos.is_empty() && !filter.only_repos.contains(&repo.key) {
            continue;
        }
        let path_str = repo.rel_path.display().to_string();
        let subject = TargetSubject {
            name: &repo.key,
            path: &path_str,
            group: repo.entry.group.as_deref(),
            tags: &repo.entry.tags,
        };
        let target_ok = target_expr
            .as_ref()
            .is_none_or(|expr| expr.matches(&subject));
        let inline_ok = inline_expr
            .as_ref()
            .is_none_or(|expr| expr.matches(&subject));
        if target_ok && inline_ok {
            out.push(repo);
        }
    }
    Ok(out)
}

/// Runs a named task declared under `tasks:` across all matching repos.
///
/// # Errors
///
/// Returns [`SdkError::TaskNotFound`] if the task does not exist, or child
/// process / I/O errors from any repo invocation.
pub async fn run_task(
    catalog: &ResolvedCatalog,
    task_name: &str,
    options: &RunOptions<'_>,
) -> Result<Vec<RepoCommandReport>, SdkError> {
    let task = catalog
        .manifest
        .tasks
        .get(task_name)
        .ok_or_else(|| SdkError::TaskNotFound {
            name: task_name.to_owned(),
        })?;
    let merged_filter = RepoFilter {
        target: options.filter.target.or(task.target.as_deref()),
        tags_expr: options.filter.tags_expr,
        only_repos: options.filter.only_repos,
    };
    let repos = select_repos(catalog, &merged_filter)?;
    let (program, args) = resolve_task_argv(&task.cmd, task.shell.as_deref())?;

    let mut env = task.env.clone();
    if let Some(extra) = options.extra_env {
        env.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    let parallel = options.parallel.unwrap_or(task.parallel);
    let ignore_missing = options.ignore_missing || task.ignore_missing;
    let timeout = options
        .timeout_secs
        .or(task.timeout)
        .or(Some(catalog.manifest.catalog.timeouts.task));

    execute_across_repos(
        catalog,
        &repos,
        &ExecPlan {
            program,
            args,
            env,
            env_policy: options.env_policy,
            parallel,
            ignore_missing,
            timeout_secs: timeout,
        },
    )
    .await
}

/// Runs an ad-hoc explicit `argv` command across all matching repos.
///
/// # Errors
///
/// Returns [`SdkError::ChildFailed`] or [`SdkError::ChildTimeout`] on failure,
/// or [`SdkError::Io`] if `argv` is empty or spawn fails.
pub async fn exec_command(
    catalog: &ResolvedCatalog,
    argv: &[String],
    options: &RunOptions<'_>,
) -> Result<Vec<RepoCommandReport>, SdkError> {
    let Some((program, rest)) = argv.split_first() else {
        return Err(SdkError::ChildFailed {
            argv: Vec::new(),
            status: "empty argv".to_owned(),
            stderr: "command must not be empty".to_owned(),
        });
    };
    let repos = select_repos(catalog, &options.filter)?;
    let env = options.extra_env.cloned().unwrap_or_default();
    let timeout = options
        .timeout_secs
        .or(Some(catalog.manifest.catalog.timeouts.task));

    execute_across_repos(
        catalog,
        &repos,
        &ExecPlan {
            program: program.clone(),
            args: rest.to_vec(),
            env,
            env_policy: options.env_policy,
            parallel: options.parallel.unwrap_or(false),
            ignore_missing: options.ignore_missing,
            timeout_secs: timeout,
        },
    )
    .await
}

/// Runs all commands configured for `phase` under `hooks:` inside one repo.
///
/// # Errors
///
/// Returns [`SdkError`] if any hook command exits non-zero or times out.
pub async fn run_hooks(
    catalog: &ResolvedCatalog,
    phase: HookPhase,
    repo: &ResolvedRepo,
) -> Result<Vec<RepoCommandReport>, SdkError> {
    let commands = match phase {
        HookPhase::PostClone => &catalog.manifest.hooks.post_clone,
        HookPhase::PostSync => &catalog.manifest.hooks.post_sync,
        HookPhase::PreCommit => &catalog.manifest.hooks.pre_commit,
        HookPhase::PrePush => &catalog.manifest.hooks.pre_push,
    };
    let mut reports = Vec::with_capacity(commands.len());
    for raw in commands {
        let cmd = TaskCommand::Shell(raw.clone());
        let (program, args) = resolve_task_argv(&cmd, None)?;
        let plan = ExecPlan {
            program,
            args,
            env: BTreeMap::new(),
            env_policy: EnvPolicy::InheritOverlay,
            parallel: false,
            ignore_missing: false,
            timeout_secs: Some(catalog.manifest.catalog.timeouts.task),
        };
        reports.push(run_in_repo(catalog, repo, &plan).await?);
    }
    Ok(reports)
}

struct ExecPlan {
    program: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    env_policy: EnvPolicy,
    parallel: bool,
    ignore_missing: bool,
    timeout_secs: Option<u64>,
}

async fn execute_across_repos(
    catalog: &ResolvedCatalog,
    repos: &[&ResolvedRepo],
    plan: &ExecPlan,
) -> Result<Vec<RepoCommandReport>, SdkError> {
    if !plan.parallel {
        let mut out = Vec::with_capacity(repos.len());
        for repo in repos {
            out.push(run_in_repo_capturing(catalog, repo, plan).await);
        }
        return Ok(out);
    }

    let scheduler = Arc::new(WorkScheduler::from_config(
        catalog.manifest.catalog.concurrency,
    ));
    let mut join_set = JoinSet::new();
    for (idx, repo) in repos.iter().enumerate() {
        let sched = Arc::clone(&scheduler);
        let root_dir = catalog.root_dir.clone();
        let repo_owned = (*repo).clone();
        let program = plan.program.clone();
        let args = plan.args.clone();
        let env = plan.env.clone();
        let env_policy = plan.env_policy;
        let ignore_missing = plan.ignore_missing;
        let timeout_secs = plan.timeout_secs;
        join_set.spawn(async move {
            let report = Box::pin(sched.run_local(run_in_dir_capturing(
                &root_dir,
                &repo_owned,
                &ExecPlan {
                    program,
                    args,
                    env,
                    env_policy,
                    parallel: true,
                    ignore_missing,
                    timeout_secs,
                },
            )))
            .await;
            (idx, report)
        });
    }

    let mut ordered = BTreeMap::new();
    while let Some(joined) = join_set.join_next().await {
        let (idx, report) = joined.map_err(|err| SdkError::ChildFailed {
            argv: vec![plan.program.clone()],
            status: "task join error".to_owned(),
            stderr: err.to_string(),
        })?;
        ordered.insert(idx, report);
    }
    Ok(ordered.into_values().collect())
}

async fn run_in_repo_capturing(
    catalog: &ResolvedCatalog,
    repo: &ResolvedRepo,
    plan: &ExecPlan,
) -> RepoCommandReport {
    run_in_dir_capturing(&catalog.root_dir, repo, plan).await
}

async fn run_in_dir_capturing(
    root_dir: &Path,
    repo: &ResolvedRepo,
    plan: &ExecPlan,
) -> RepoCommandReport {
    match run_in_dir(root_dir, repo, plan).await {
        Ok(report) => report,
        Err(err) => {
            let stderr = match &err {
                SdkError::ChildFailed {
                    argv: _,
                    status: _,
                    stderr,
                }
                | SdkError::ChildTimeout {
                    argv: _,
                    timeout_secs: _,
                    stderr,
                } => stderr.clone(),
                SdkError::Core(_)
                | SdkError::TaskNotFound { name: _ }
                | SdkError::TargetNotFound { name: _ }
                | SdkError::RepoNotFound { key: _ }
                | SdkError::ForkctlParse { reason: _ }
                | SdkError::SyncPartialFailure { failures: _ }
                | SdkError::Io { path: _, source: _ } => err.to_string(),
                #[cfg(feature = "git")]
                SdkError::Git(inner) => inner.to_string(),
                #[cfg(feature = "forge")]
                SdkError::Forge(inner) => inner.to_string(),
                #[cfg(feature = "daemon")]
                SdkError::Daemon(inner) => inner.to_string(),
            };
            RepoCommandReport {
                repo_key: repo.key.clone(),
                rel_path: repo.rel_path.display().to_string(),
                skipped_missing: false,
                stdout: String::new(),
                stderr,
                error: Some(err.to_string()),
            }
        }
    }
}

async fn run_in_repo(
    catalog: &ResolvedCatalog,
    repo: &ResolvedRepo,
    plan: &ExecPlan,
) -> Result<RepoCommandReport, SdkError> {
    run_in_dir(&catalog.root_dir, repo, plan).await
}

async fn run_in_dir(
    root_dir: &Path,
    repo: &ResolvedRepo,
    plan: &ExecPlan,
) -> Result<RepoCommandReport, SdkError> {
    let cwd = if repo.checkout == CheckoutMode::Remote {
        root_dir.to_path_buf()
    } else {
        root_dir.join(&repo.rel_path)
    };
    if !cwd.exists() {
        if plan.ignore_missing {
            return Ok(RepoCommandReport {
                repo_key: repo.key.clone(),
                rel_path: repo.rel_path.display().to_string(),
                skipped_missing: true,
                stdout: String::new(),
                stderr: String::new(),
                error: None,
            });
        }
        return Err(SdkError::Io {
            path: cwd,
            source: IoError::new(ErrorKind::NotFound, "repo checkout missing"),
        });
    }

    let mut env = plan.env.clone();
    env.insert("SORO_REPO_KEY".to_owned(), repo.key.clone());
    env.insert(
        "SORO_REPO_PATH".to_owned(),
        repo.rel_path.display().to_string(),
    );
    env.insert(
        "SORO_CATALOG_ROOT".to_owned(),
        root_dir.display().to_string(),
    );

    let output = run_child(
        &ChildSpec::builder()
            .program(&plan.program)
            .args(&plan.args)
            .cwd(&cwd)
            .env(&env)
            .env_policy(plan.env_policy)
            .maybe_timeout_secs(plan.timeout_secs)
            .build(),
    )
    .await?;

    Ok(RepoCommandReport {
        repo_key: repo.key.clone(),
        rel_path: repo.rel_path.display().to_string(),
        skipped_missing: false,
        stdout: output.stdout,
        stderr: output.stderr,
        error: None,
    })
}

fn resolve_task_argv(
    cmd: &TaskCommand,
    shell_override: Option<&str>,
) -> Result<(String, Vec<String>), SdkError> {
    match cmd {
        TaskCommand::Argv(argv) => argv
            .split_first()
            .map(|(prog, rest)| (prog.clone(), rest.to_vec()))
            .ok_or_else(|| SdkError::ChildFailed {
                argv: Vec::new(),
                status: "empty task argv".to_owned(),
                stderr: "task argv must not be empty".to_owned(),
            }),
        TaskCommand::Shell(script) => {
            if script.trim().is_empty() {
                return Err(SdkError::ChildFailed {
                    argv: Vec::new(),
                    status: "empty task command".to_owned(),
                    stderr: "task command string must not be empty".to_owned(),
                });
            }
            let shell = shell_override.unwrap_or("sh").to_owned();
            Ok((shell, vec!["-c".to_owned(), script.clone()]))
        }
    }
}
