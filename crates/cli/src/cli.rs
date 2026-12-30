//! Clap command grammar for `soro`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum, ValueHint};
use ctl_core::{
    completion::CompletionCommand,
    prelude::{EnvPrefix as _, OutputArgs},
};
use soro_sdk::{CatalogInitFormat, RepoFilter, core::LockRefsMode};

/// Sync Git workspaces, mirrors, and tasks from one file.
#[derive(Debug, Parser)]
#[command(
    name = "soro",
    version,
    about = "Sync Git workspaces, mirrors, and tasks from one file",
    arg_required_else_help = true,
    env_prefix = "SORO"
)]
pub struct Cli {
    /// Output format, color, quiet, and stream options shared by every command.
    #[command(flatten)]
    pub output: OutputArgs,
    /// Explicit path to a catalog manifest (`catalog.yaml`, `catalog.toml`, or
    /// `catalog.json`).
    #[arg(long, global = true, value_name = "PATH", value_hint = ValueHint::FilePath)]
    pub catalog: Option<PathBuf>,
    /// Override network worker concurrency for remote operations.
    #[arg(long, global = true, value_name = "N")]
    pub jobs: Option<usize>,
    /// Command to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Shared repo selection filters flattened into workspace commands.
#[derive(Debug, Clone, Default, Args)]
pub struct FilterArgs {
    /// Named target expression declared under `targets:` in the catalog.
    #[arg(long, value_name = "NAME")]
    pub target: Option<String>,
    /// Inline boolean filter over tags, groups, and paths (`&&`, `||`, `!`).
    #[arg(long, value_name = "EXPR")]
    pub tags_expr: Option<String>,
    /// Limit the operation to one or more explicit repo keys.
    #[arg(long = "repo", value_name = "KEY")]
    pub repos: Vec<String>,
}

impl FilterArgs {
    /// Borrows this filter as an SDK [`RepoFilter`].
    #[must_use]
    pub fn as_repo_filter(&self) -> RepoFilter<'_> {
        RepoFilter::builder()
            .maybe_target(self.target.as_deref())
            .maybe_tags_expr(self.tags_expr.as_deref())
            .only_repos(&self.repos)
            .build()
    }
}

/// Top-level `soro` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a starter catalog manifest in the target directory.
    Init(InitArgs),
    /// List repositories declared in the catalog.
    List(FilterArgs),
    /// Show catalog repositories grouped as a hierarchy tree.
    Tree(FilterArgs),
    /// Inspect local checkouts, lock state, and optional fork lag.
    Status(StatusArgs),
    /// Generate or verify `catalog.lock` from the current catalog.
    Lock(LockArgs),
    /// Sync checkouts, `.gitmodules`, hooks, and `catalog.lock`.
    Sync(SyncArgs),
    /// Run catalog, lockfile, submodule, dirty, and pre-push checks.
    Check(CheckArgs),
    /// Run a named task from `tasks:` across matching repositories.
    Run(RunArgs),
    /// Run an ad-hoc command across matching repositories.
    Exec(ExecArgs),
    /// Manage the `soro` background refresh daemon and service units.
    Daemon(DaemonArgs),
    /// Print shell completion scripts.
    #[command(flatten)]
    Completion(CompletionCommand),
}

/// Manifest format choices for `soro init`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum InitFormatArg {
    /// YAML (`catalog.yaml`).
    #[default]
    Yaml,
    /// TOML (`catalog.toml`).
    Toml,
    /// JSON (`catalog.json`).
    Json,
}

impl From<InitFormatArg> for CatalogInitFormat {
    fn from(value: InitFormatArg) -> Self {
        match value {
            InitFormatArg::Yaml => Self::Yaml,
            InitFormatArg::Toml => Self::Toml,
            InitFormatArg::Json => Self::Json,
        }
    }
}

/// Arguments for `soro init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// Directory where the starter catalog file is created.
    #[arg(long, default_value = ".", value_name = "DIR", value_hint = ValueHint::DirPath)]
    pub dir: PathBuf,
    /// Manifest format (`yaml`, `toml`, or `json`).
    #[arg(long = "manifest-format", value_enum, default_value_t = InitFormatArg::Yaml)]
    pub manifest_format: InitFormatArg,
    /// Default checkout base folder written to `catalog.dir`.
    #[arg(long, default_value = "repos", value_name = "DIR")]
    pub repo_dir: String,
    /// Overwrite an existing catalog file if present.
    #[arg(long)]
    pub force: bool,
}

/// Arguments for `soro status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Repo selection filter.
    #[command(flatten)]
    pub filter: FilterArgs,
    /// Query linked `forkctl` repos for lag against their upstream mirrors.
    #[arg(long)]
    pub forks: bool,
    /// Path or program name of the `forkctl` binary used with `--forks`.
    #[arg(long, default_value = "forkctl", value_name = "BIN")]
    pub forkctl_bin: String,
}

/// Lockfile verbosity choices for `soro lock --refs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LockRefsArg {
    /// Store counts and BLAKE3 digests for tags and releases.
    Summary,
    /// Store every matched tag and release map entry.
    Full,
}

impl From<LockRefsArg> for LockRefsMode {
    fn from(value: LockRefsArg) -> Self {
        match value {
            LockRefsArg::Summary => Self::Summary,
            LockRefsArg::Full => Self::Full,
        }
    }
}

/// Arguments for `soro lock`.
#[derive(Debug, Args)]
pub struct LockArgs {
    /// Exit non-zero if `catalog.lock` is missing or out of date.
    #[arg(long)]
    pub check: bool,
    /// Override lockfile verbosity (`summary` or `full`).
    #[arg(long, value_enum)]
    pub refs: Option<LockRefsArg>,
}

/// Arguments for `soro sync`.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Repo selection filter.
    #[command(flatten)]
    pub filter: FilterArgs,
    /// Print planned operations without mutating checkouts or lockfile.
    #[arg(long)]
    pub dry_run: bool,
    /// Refuse to update `catalog.lock`; fail if it is missing or drifted.
    #[arg(long)]
    pub locked: bool,
    /// Skip `post_clone` and `post_sync` lifecycle hooks.
    #[arg(long)]
    pub no_hooks: bool,
    /// Re-verify mirror Actions, custom properties, and rulesets even on
    /// already-provisioned mirrors.
    #[arg(long)]
    pub reconcile: bool,
}

/// Arguments for `soro check`.
#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Repo selection filter.
    #[command(flatten)]
    pub filter: FilterArgs,
    /// Treat warning findings as check failures as well as errors.
    #[arg(long)]
    pub strict: bool,
    /// Query linked `forkctl` repos and flag lagging forks.
    #[arg(long)]
    pub forks: bool,
    /// Path or program name of the `forkctl` binary used with `--forks`.
    #[arg(long, default_value = "forkctl", value_name = "BIN")]
    pub forkctl_bin: String,
}

/// Arguments for `soro run`.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// Name of a task defined under `tasks:` in the catalog.
    pub task: String,
    /// Repo selection filter.
    #[command(flatten)]
    pub filter: FilterArgs,
    /// Run across matching repositories in parallel.
    #[arg(long, conflicts_with = "serial")]
    pub parallel: bool,
    /// Run across matching repositories one at a time.
    #[arg(long, conflicts_with = "parallel")]
    pub serial: bool,
    /// Skip repositories whose local checkout directory is absent.
    #[arg(long)]
    pub ignore_missing: bool,
    /// Override per-command timeout in seconds (`0` disables timeout).
    #[arg(long, value_name = "SECS")]
    pub timeout: Option<u64>,
    /// Extra `KEY=VALUE` environment variables merged into each command.
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env_vars: Vec<String>,
}

/// Arguments for `soro exec`.
#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Repo selection filter.
    #[command(flatten)]
    pub filter: FilterArgs,
    /// Run across matching repositories in parallel.
    #[arg(long)]
    pub parallel: bool,
    /// Skip repositories whose local checkout directory is absent.
    #[arg(long)]
    pub ignore_missing: bool,
    /// Override per-command timeout in seconds (`0` disables timeout).
    #[arg(long, value_name = "SECS")]
    pub timeout: Option<u64>,
    /// Extra `KEY=VALUE` environment variables merged into each command.
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env_vars: Vec<String>,
    /// Program and arguments to run inside each selected repository.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub argv: Vec<String>,
}

/// Arguments for `soro daemon`.
#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// Daemon control subcommand.
    #[command(subcommand)]
    pub action: DaemonAction,
}

/// Target service unit format for `soro daemon unit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServiceUnitFormat {
    /// Linux `systemd --user` socket and service units.
    Systemd,
    /// macOS `launchd` `LaunchAgent` plist.
    Launchd,
}

/// Subcommands under `soro daemon`.
#[derive(Debug, Subcommand)]
pub enum DaemonAction {
    /// Run the Unix socket daemon in the foreground until stopped.
    Start {
        /// Runtime directory storing the daemon lock, socket, and cache.
        #[arg(long, value_name = "DIR", value_hint = ValueHint::DirPath)]
        runtime_dir: Option<PathBuf>,
        /// Idle shutdown timeout in seconds (`0` stays resident).
        #[arg(long, value_name = "SECS")]
        idle_secs: Option<u64>,
        /// Maximum framed RPC message size in bytes.
        #[arg(long, value_name = "BYTES")]
        max_frame_bytes: Option<usize>,
    },
    /// Send a graceful shutdown request to the running daemon.
    Stop {
        /// Path to the daemon Unix socket.
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        socket: Option<PathBuf>,
    },
    /// Query the running daemon status over its Unix socket.
    Status {
        /// Path to the daemon Unix socket.
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        socket: Option<PathBuf>,
    },
    /// Install the host socket-activated daemon service (`launchd` or
    /// `systemd`).
    Install {
        /// Path to the `soro` binary recorded in the service file.
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        program: Option<PathBuf>,
        /// Socket path recorded in the service file.
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        socket: Option<PathBuf>,
        /// Optional stdout log path (`launchd`).
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        stdout_log: Option<PathBuf>,
        /// Optional stderr log path (`launchd`).
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        stderr_log: Option<PathBuf>,
    },
    /// Remove the installed host daemon service.
    Uninstall,
    /// Render `systemd` or `launchd` service descriptors without installing.
    Unit {
        /// Target service format (`systemd` or `launchd`).
        #[arg(long, value_enum)]
        target: ServiceUnitFormat,
        /// Path to the `soro` binary recorded in the service file.
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        program: Option<PathBuf>,
        /// Socket path recorded in the service file.
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        socket: Option<PathBuf>,
        /// Optional stdout log path (`launchd`).
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        stdout_log: Option<PathBuf>,
        /// Optional stderr log path (`launchd`).
        #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath)]
        stderr_log: Option<PathBuf>,
    },
}
