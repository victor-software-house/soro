//! Library entrypoint and configured [`ctl_core::App`] for `soro`.

pub mod cli;
pub mod diagnostic;
mod skill;

use anyhow::Result;
use ctl_core::{prelude::*, shell};
use serde::Serialize;

use crate::{
    cli::{Cli, Command},
    diagnostic::CliDiagnostic,
};

/// Unified command output rendered by `ctl-core`.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Report {
    Script(shell::Script),
}

impl Present for Report {
    fn present(&self) -> Document {
        match self {
            Self::Script(script) => script.present(),
        }
    }
}

/// Builds the configured [`App`] for `soro`.
#[must_use]
pub fn build_app() -> App<Cli> {
    App::<Cli>::new("soro")
        .mounted_as("soro")
        .completion()
        .command_metas(skill::command_meta())
        .skill(skill::doc())
        .view(|cli| match &cli.command {
            Command::Completion(_) => shell::view(cli.output.format),
        })
}

/// Runs `soro` against process arguments.
#[must_use]
pub fn run() -> ExitCode {
    build_app().run(execute)
}

fn execute(cli: Cli) -> Result<Report> {
    match cli.command {
        Command::Completion(cmd) => cmd
            .script("soro")
            .map(Report::Script)
            .map_err(|err| CliDiagnostic::runtime(err.to_string()).into_anyhow()),
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};
    use ctl_core::{diagnostic::IntoDiagnostic as _, parser, prelude::Present as _};
    use soro_sdk::{SdkError, core::CoreError};

    use super::{build_app, execute};
    use crate::{cli::Cli, diagnostic::CliDiagnostic};

    #[test]
    fn cli_contract_and_completion_execution() {
        parser::verify::<Cli>();
        let _ = Cli::command();
        let app = build_app();
        assert_eq!(app.catalog().name, "soro", "catalog carries binary name");
        app.verify_skill().expect("soro SkillDoc passes contract");

        let cli = Cli::try_parse_from(["soro", "completion", "zsh"]).expect("valid argv");
        let report = execute(cli).expect("completion succeeds");
        assert!(!report.present().is_empty(), "completion renders document");
    }

    #[test]
    fn cli_diagnostics_preserve_codes() {
        let runtime = CliDiagnostic::runtime("boom".to_owned());
        assert_eq!(runtime.into_diagnostic().code(), "soro.cli.runtime", "code");

        let sdk = CliDiagnostic::from(SdkError::from(CoreError::InvalidManifest {
            path: "catalog.yaml".to_owned(),
            reason: "bad".to_owned(),
        }));
        assert_eq!(
            sdk.into_diagnostic().code(),
            "soro.core.invalid_manifest",
            "sdk diagnostic forwards domain code"
        );
        let err = CliDiagnostic::runtime("boom".to_owned()).into_anyhow();
        assert!(!err.to_string().is_empty(), "anyhow wrapper formats detail");
    }
}
