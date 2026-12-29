//! Library entrypoint and configured [`ctl_core::App`] for `soro`.

pub mod cli;
mod commands;
pub mod diagnostic;
mod presentation;
mod skill;

use ctl_core::{prelude::*, shell};

use crate::cli::{Cli, Command};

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
            Command::Init(_)
            | Command::List(_)
            | Command::Tree(_)
            | Command::Status(_)
            | Command::Lock(_)
            | Command::Sync(_)
            | Command::Check(_)
            | Command::Run(_)
            | Command::Exec(_)
            | Command::Daemon(_) => cli.output.view(),
        })
}

/// Runs `soro` against process arguments.
pub fn run() -> ExitCode {
    build_app().run(commands::execute)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;
    use ctl_core::parser;

    use super::build_app;
    use crate::cli::Cli;

    #[test]
    fn cli_contract_and_skill_pass() {
        parser::verify::<Cli>();
        let _ = Cli::command();
        let app = build_app();
        assert_eq!(app.catalog().name, "soro", "catalog carries binary name");
        assert!(app.catalog().command(&["sync"]).is_some(), "sync listed");
        assert!(
            app.catalog().command(&["daemon", "unit"]).is_some(),
            "daemon unit listed"
        );
        app.verify_skill().expect("soro SkillDoc passes contract");
    }
}
