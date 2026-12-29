//! Thin CLI command dispatch over `soro-sdk`.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::{Path, PathBuf},
};

use anyhow::Result;
use soro_sdk::{
    CatalogFinding, EnvPolicy, FindingSeverity, InitMode, InitRequest, InitSummary, LockWriteMode,
    RunOptions, SdkError, SyncRequest, SyncSummary, block_on, check_fork_lag,
    check_pre_push_freshness, check_workspace_integrity,
    core::{
        CatalogLock, DaemonConfig, LockRefsMode, ResolvedCatalog, ResolvedRepo, discover_catalog,
        load_catalog,
    },
    daemon::{
        DaemonClient, DaemonServerConfig, ServiceSpec, install_service,
        protocol as daemon_protocol, render_launchd_plist, render_systemd_units, soro_service,
        uninstall_service,
    },
    exec_command,
    git::gix,
    init_catalog, inspect_status, lock_catalog, lockfile_path, read_lockfile, run_task,
    select_repos, serve_daemon, sync_catalog,
};

use crate::{
    cli::{
        CheckArgs, Cli, Command, DaemonAction, ExecArgs, FilterArgs, InitArgs, LockArgs, RunArgs,
        ServiceUnitFormat, StatusArgs, SyncArgs,
    },
    diagnostic::CliDiagnostic,
    presentation::{
        CheckReport, DaemonActionReport, DaemonUnitReport, ListReport, LockReport, Report,
        StatusReport, TaskReport, TreeReport,
    },
};

/// Dispatches parsed CLI arguments into a structured [`Report`].
pub(crate) fn execute(cli: Cli) -> Result<Report> {
    let catalog_override = cli.catalog.as_deref();
    let jobs_override = cli.jobs;
    match cli.command {
        Command::Completion(cmd) => cmd
            .script("soro")
            .map(Report::Script)
            .map_err(|err| CliDiagnostic::runtime(err.to_string()).into_anyhow()),
        Command::Init(args) => run_init(&args).map(Report::Init),
        Command::List(filter) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_list(&catalog, &filter).map(Report::List)
        }
        Command::Tree(filter) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_tree(&catalog, &filter).map(Report::Tree)
        }
        Command::Status(args) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_status(&catalog, &args).map(Report::Status)
        }
        Command::Lock(args) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_lock(&catalog, &args).map(Report::Lock)
        }
        Command::Sync(args) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_sync(&catalog, &args).map(Report::Sync)
        }
        Command::Check(args) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_check(&catalog, &args).map(Report::Check)
        }
        Command::Run(args) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_named_task(&catalog, &args).map(Report::Task)
        }
        Command::Exec(args) => {
            let catalog = resolve_catalog(catalog_override, jobs_override)?;
            run_exec(&catalog, &args).map(Report::Task)
        }
        Command::Daemon(args) => run_daemon(args.action),
    }
}

fn resolve_catalog(
    explicit: Option<&Path>,
    jobs_override: Option<usize>,
) -> Result<ResolvedCatalog> {
    let manifest_path = if let Some(path) = explicit {
        path.to_path_buf()
    } else {
        let cwd = env::current_dir()
            .map_err(|err| CliDiagnostic::runtime(err.to_string()).into_anyhow())?;
        discover_catalog(&cwd)
            .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?
            .map(|found| found.path().to_path_buf())
            .ok_or_else(|| {
                CliDiagnostic::catalog_not_found(cwd.display().to_string()).into_anyhow()
            })?
    };
    let mut resolved = load_catalog(&manifest_path)
        .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
    if let Some(jobs) = jobs_override {
        if jobs == 0 {
            return Err(CliDiagnostic::usage("--jobs must be at least 1".to_owned()).into_anyhow());
        }
        resolved.manifest.catalog.concurrency.network = jobs;
        resolved.manifest.catalog.concurrency.local = jobs;
    }
    Ok(resolved)
}

fn run_init(args: &InitArgs) -> Result<InitSummary> {
    let mode = if args.force { InitMode::Overwrite } else { InitMode::CreateOnly };
    init_catalog(
        &InitRequest::builder()
            .dir(&args.dir)
            .format(args.manifest_format.into())
            .repo_dir(&args.repo_dir)
            .mode(mode)
            .build(),
    )
    .map_err(|err| CliDiagnostic::from(err).into_anyhow())
}

fn run_list(catalog: &ResolvedCatalog, filter: &FilterArgs) -> Result<ListReport> {
    let selected = select_repos(catalog, &filter.as_repo_filter())
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    let repos = selected.into_iter().cloned().collect();
    Ok(ListReport {
        catalog_path: catalog.root_file.display().to_string(),
        repos,
    })
}

fn run_tree(catalog: &ResolvedCatalog, filter: &FilterArgs) -> Result<TreeReport> {
    let selected = select_repos(catalog, &filter.as_repo_filter())
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for repo in selected {
        let group_name = repo
            .entry
            .group
            .clone()
            .unwrap_or_else(|| "ungrouped".to_owned());
        groups.entry(group_name).or_default().push(format!(
            "{} ({}, {})",
            repo.key,
            repo.checkout.as_str(),
            repo.rel_path.display()
        ));
    }
    Ok(TreeReport {
        root_dir: catalog.root_dir.display().to_string(),
        groups,
    })
}

fn run_status(catalog: &ResolvedCatalog, args: &StatusArgs) -> Result<StatusReport> {
    let lock = read_lockfile(&lockfile_path(&catalog.root_dir))
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    let repos = inspect_status(catalog, lock.as_ref(), &args.filter.as_repo_filter())
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    let forks = if args.forks {
        let mut filtered = catalog.clone();
        let selected_keys: BTreeSet<&str> = repos.iter().map(|row| row.repo_key.as_str()).collect();
        filtered
            .repos
            .retain(|key, _| selected_keys.contains(key.as_str()));
        block_on(check_fork_lag(&filtered, &args.forkctl_bin))
            .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
            .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
            .0
    } else {
        Vec::new()
    };
    Ok(StatusReport {
        root_dir: catalog.root_dir.display().to_string(),
        lock_present: lock.is_some(),
        repos,
        forks,
    })
}

fn run_lock(catalog: &ResolvedCatalog, args: &LockArgs) -> Result<LockReport> {
    let refs_mode: Option<LockRefsMode> = args.refs.map(Into::into);
    let write_mode = if args.check { LockWriteMode::CheckOnly } else { LockWriteMode::Write };
    let summary = lock_catalog(catalog, refs_mode, write_mode)
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    Ok(LockReport {
        check: args.check,
        summary,
    })
}

fn run_sync(catalog: &ResolvedCatalog, args: &SyncArgs) -> Result<SyncSummary> {
    let request = SyncRequest {
        filter: args.filter.as_repo_filter(),
        dry_run: args.dry_run,
        locked: args.locked,
        run_hooks: !args.no_hooks,
    };
    block_on(sync_catalog(catalog, &request))
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())
}

fn run_check(catalog: &ResolvedCatalog, args: &CheckArgs) -> Result<CheckReport> {
    let lock = read_lockfile(&lockfile_path(&catalog.root_dir))
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    let selected_keys: BTreeSet<String> = select_repos(catalog, &args.filter.as_repo_filter())
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
        .into_iter()
        .map(|r| r.key.clone())
        .collect();
    let mut findings = check_workspace_integrity(catalog, lock.as_ref())
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    if let Some(locked) = lock.as_ref() {
        let live_branches = block_on(collect_live_branch_tips(catalog, locked, &selected_keys))
            .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
        findings.extend(check_pre_push_freshness(catalog, locked, &live_branches));
    }
    if args.forks {
        let mut filtered = catalog.clone();
        filtered.repos.retain(|key, _| selected_keys.contains(key));
        let (_, fork_findings) = block_on(check_fork_lag(&filtered, &args.forkctl_bin))
            .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
            .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
        findings.extend(fork_findings);
    }
    findings.retain(|finding| finding_matches_keys(finding, &selected_keys));

    let error_count = findings
        .iter()
        .filter(|f| f.severity() == FindingSeverity::Error)
        .count();
    let warning_count = findings
        .iter()
        .filter(|f| f.severity() == FindingSeverity::Warning)
        .count();
    let ok = error_count == 0 && (!args.strict || warning_count == 0);
    Ok(CheckReport {
        ok,
        strict: args.strict,
        error_count,
        warning_count,
        findings,
    })
}

fn finding_matches_keys(finding: &CatalogFinding, selected: &BTreeSet<String>) -> bool {
    match finding {
        CatalogFinding::MissingLockfile { path: _ }
        | CatalogFinding::LockRepoExtra { repo_key: _ }
        | CatalogFinding::SubmoduleDrift { path: _, detail: _ } => true,
        CatalogFinding::LockRepoMissing { repo_key }
        | CatalogFinding::LockUpstreamDrift {
            repo_key,
            manifest_url: _,
            locked_url: _,
        }
        | CatalogFinding::MissingCheckout { repo_key, path: _ }
        | CatalogFinding::DirtyCheckout { repo_key, path: _ }
        | CatalogFinding::MirrorUnprovisioned {
            repo_key,
            mirror_repo: _,
        }
        | CatalogFinding::MirrorBehind {
            repo_key,
            branch: _,
            mirror_oid: _,
            upstream_oid: _,
        }
        | CatalogFinding::UpstreamDeleted { repo_key, url: _ }
        | CatalogFinding::ForkLagging {
            repo_key,
            fork_repo: _,
            behind_commits: _,
        } => selected.contains(repo_key),
    }
}

fn parse_env_pairs(pairs: &[String]) -> Result<BTreeMap<String, String>> {
    let mut env_map = BTreeMap::new();
    for pair in pairs {
        let Some((key, val)) = pair.split_once('=') else {
            return Err(CliDiagnostic::usage(format!(
                "invalid --env `{pair}`: expected KEY=VALUE"
            ))
            .into_anyhow());
        };
        if key.is_empty() {
            return Err(CliDiagnostic::usage(format!(
                "invalid --env `{pair}`: variable name is empty"
            ))
            .into_anyhow());
        }
        env_map.insert(key.to_owned(), val.to_owned());
    }
    Ok(env_map)
}

fn run_named_task(catalog: &ResolvedCatalog, args: &RunArgs) -> Result<TaskReport> {
    let extra_env = parse_env_pairs(&args.env_vars)?;
    let parallel = match (args.parallel, args.serial) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    };
    let options = RunOptions {
        filter: args.filter.as_repo_filter(),
        parallel,
        ignore_missing: args.ignore_missing,
        env_policy: EnvPolicy::default(),
        extra_env: Some(&extra_env),
        timeout_secs: args.timeout,
    };
    let results = block_on(run_task(catalog, &args.task, &options))
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    Ok(TaskReport {
        label: args.task.clone(),
        results,
    })
}

fn run_exec(catalog: &ResolvedCatalog, args: &ExecArgs) -> Result<TaskReport> {
    let extra_env = parse_env_pairs(&args.env_vars)?;
    let options = RunOptions {
        filter: args.filter.as_repo_filter(),
        parallel: Some(args.parallel),
        ignore_missing: args.ignore_missing,
        env_policy: EnvPolicy::default(),
        extra_env: Some(&extra_env),
        timeout_secs: args.timeout,
    };
    let results = block_on(exec_command(catalog, &args.argv, &options))
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?
        .map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
    Ok(TaskReport {
        label: args.argv.join(" "),
        results,
    })
}

async fn collect_live_branch_tips(
    catalog: &ResolvedCatalog,
    locked: &CatalogLock,
    selected_keys: &BTreeSet<String>,
) -> BTreeMap<String, BTreeMap<String, String>> {
    use soro_sdk::{ChildSpec, WorkScheduler, run_child};

    let scheduler = WorkScheduler::from_config(catalog.manifest.catalog.concurrency);
    let mut live = BTreeMap::new();
    let empty_env = BTreeMap::new();
    for key in selected_keys {
        let Some(repo_entry) = catalog.repos.get(key) else {
            continue;
        };
        let has_locked_branches = locked
            .repos
            .get(key)
            .is_some_and(|entry| !entry.branches.is_empty());
        if !has_locked_branches {
            continue;
        }
        let upstream = repo_entry.entry.upstream.as_str();
        let host = upstream.split_once("://").map_or("local", |(_, rest)| {
            rest.split('/')
                .next()
                .filter(|h| !h.is_empty())
                .unwrap_or("local")
        });
        let args = vec![
            "ls-remote".to_owned(),
            "--heads".to_owned(),
            upstream.to_owned(),
        ];
        if let Ok(out) = scheduler
            .run_network(
                host,
                run_child(
                    &ChildSpec::builder()
                        .program("git")
                        .args(&args)
                        .cwd(&catalog.root_dir)
                        .env(&empty_env)
                        .env_policy(EnvPolicy::InheritOverlay)
                        .timeout_secs(catalog.manifest.catalog.timeouts.http)
                        .build(),
                ),
            )
            .await
        {
            let mut branches = BTreeMap::new();
            for line in out.stdout.lines() {
                if let Some((oid, ref_name)) = line.split_once('\t')
                    && let Some(branch) = ref_name.strip_prefix("refs/heads/")
                {
                    branches.insert(branch.to_owned(), oid.trim().to_owned());
                }
            }
            if !branches.is_empty() {
                live.insert(key.clone(), branches);
                continue;
            }
        }
        if let Some(fallback) = read_local_remote_branch_tips(catalog, repo_entry) {
            live.insert(key.clone(), fallback);
        }
    }
    live
}

fn read_local_remote_branch_tips(
    catalog: &ResolvedCatalog,
    repo_entry: &ResolvedRepo,
) -> Option<BTreeMap<String, String>> {
    let abs = catalog.root_dir.join(&repo_entry.rel_path);
    let repo = gix::open(&abs).ok()?;
    let platform = repo.references().ok()?;
    let iter = platform.prefixed("refs/remotes/origin/").ok()?;
    let mut branches = BTreeMap::new();
    for mut reference in iter.flatten() {
        let full = reference.name().as_bstr().to_string();
        let Some(branch) = full.strip_prefix("refs/remotes/origin/") else {
            continue;
        };
        if branch == "HEAD" {
            continue;
        }
        if let Ok(oid) = reference.peel_to_id() {
            branches.insert(branch.to_owned(), oid.to_string());
        }
    }
    (!branches.is_empty()).then_some(branches)
}

fn default_runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .filter(|val| !val.is_empty())
        .map(|dir| PathBuf::from(dir).join("soro"))
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache/soro")))
        .unwrap_or_else(|| PathBuf::from("/tmp/soro"))
}

fn default_socket_path() -> PathBuf {
    default_runtime_dir().join(format!("soro-{}.sock", daemon_protocol()))
}

fn current_program_path(explicit: Option<PathBuf>) -> PathBuf {
    explicit
        .or_else(|| env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("soro"))
}

fn run_daemon(action: DaemonAction) -> Result<Report> {
    match action {
        DaemonAction::Start {
            runtime_dir,
            idle_secs,
            max_frame_bytes,
        } => {
            let dir = runtime_dir.unwrap_or_else(default_runtime_dir);
            let mut daemon_cfg = DaemonConfig::default();
            if let Some(secs) = idle_secs {
                daemon_cfg.idle_secs = secs;
            }
            if let Some(bytes) = max_frame_bytes {
                daemon_cfg.max_frame_bytes = bytes;
            }
            let server_cfg =
                DaemonServerConfig::from_core(&daemon_cfg, dir.clone(), dir.join("cache"));
            serve_daemon(server_cfg).map_err(|err| CliDiagnostic::from(err).into_anyhow())?;
            Ok(Report::DaemonAction(DaemonActionReport {
                action: "start".to_owned(),
                target: dir.display().to_string(),
                ok: true,
            }))
        }
        DaemonAction::Stop { socket } => {
            let sock = socket.unwrap_or_else(default_socket_path);
            let client = DaemonClient::new(&sock);
            client
                .shutdown()
                .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
            Ok(Report::DaemonAction(DaemonActionReport {
                action: "stop".to_owned(),
                target: sock.display().to_string(),
                ok: true,
            }))
        }
        DaemonAction::Status { socket } => {
            let sock = socket.unwrap_or_else(default_socket_path);
            let client = DaemonClient::new(&sock);
            let status = client
                .status()
                .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
            Ok(Report::DaemonStatus(status))
        }
        DaemonAction::Install {
            program,
            socket,
            stdout_log,
            stderr_log,
        } => {
            let service_socket = socket.unwrap_or_else(|| {
                soro_service()
                    .socket_path()
                    .unwrap_or_else(|_| default_socket_path())
            });
            let spec = ServiceSpec::builder()
                .program(current_program_path(program))
                .socket_path(service_socket)
                .maybe_stdout_log(stdout_log)
                .maybe_stderr_log(stderr_log)
                .build();
            install_service(&spec)
                .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
            Ok(Report::DaemonAction(DaemonActionReport {
                action: "install".to_owned(),
                target: soro_service().label(),
                ok: true,
            }))
        }
        DaemonAction::Uninstall => {
            uninstall_service()
                .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
            Ok(Report::DaemonAction(DaemonActionReport {
                action: "uninstall".to_owned(),
                target: soro_service().label(),
                ok: true,
            }))
        }
        DaemonAction::Unit {
            target,
            program,
            socket,
            stdout_log,
            stderr_log,
        } => run_daemon_unit(target, program, socket, stdout_log, stderr_log),
    }
}

fn run_daemon_unit(
    target: ServiceUnitFormat,
    program: Option<PathBuf>,
    socket: Option<PathBuf>,
    stdout_log: Option<PathBuf>,
    stderr_log: Option<PathBuf>,
) -> Result<Report> {
    let spec = ServiceSpec::builder()
        .program(current_program_path(program))
        .socket_path(socket.unwrap_or_else(default_socket_path))
        .maybe_stdout_log(stdout_log)
        .maybe_stderr_log(stderr_log)
        .build();
    let report = match target {
        ServiceUnitFormat::Systemd => {
            let units = render_systemd_units(&spec)
                .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
            DaemonUnitReport {
                target: "systemd".to_owned(),
                socket_unit: Some(units.socket_unit),
                service_unit: units.service_unit,
            }
        }
        ServiceUnitFormat::Launchd => {
            let plist = render_launchd_plist(&spec)
                .map_err(|err| CliDiagnostic::from(SdkError::from(err)).into_anyhow())?;
            DaemonUnitReport {
                target: "launchd".to_owned(),
                socket_unit: None,
                service_unit: plist,
            }
        }
    };
    Ok(Report::DaemonUnit(report))
}
