//! Clap command grammar for `soro`.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueHint};
use ctl_core::{
    completion::CompletionCommand,
    prelude::{EnvPrefix as _, OutputArgs},
};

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
    /// Command to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level `soro` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print shell completion scripts.
    #[command(flatten)]
    Completion(CompletionCommand),
}
