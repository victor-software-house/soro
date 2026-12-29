//! Declarative CLI diagnostics rendered through `ctl-core`.

use std::num::NonZeroU8;

use anyhow::Error;
use ctl_core::diagnostic::{Diagnostic, DiagnosticError, IntoDiagnostic as _};
use soro_sdk::{SdkError, core::CoreError};
use thiserror::Error;

const EXIT_RUNTIME: NonZeroU8 = NonZeroU8::MIN;
const EXIT_USAGE: NonZeroU8 = NonZeroU8::MIN.saturating_add(1);

/// Error shown to users by the `soro` CLI.
#[derive(Debug, Error, Diagnostic)]
#[non_exhaustive]
pub enum CliDiagnostic {
    /// Command failed at run time.
    #[error("{detail}")]
    #[diagnostic(
        code = "soro.cli.runtime",
        severity = error,
        exit_code = 1,
        title { "soro command failed: " #(detail) },
    )]
    Runtime {
        /// Short error detail.
        detail: String,
    },
    /// Invalid CLI flag or environment value.
    #[error("{detail}")]
    #[diagnostic(
        code = "soro.cli.usage",
        severity = error,
        exit_code = 2,
        title { "invalid argument: " #(detail) },
        help { "Run " code("soro --help") " or " code("soro skill") " for valid options." },
    )]
    Usage {
        /// Usage failure detail.
        detail: String,
    },
    /// No catalog manifest was found in the current directory or its parents.
    #[error("no catalog manifest found under {start_dir}")]
    #[diagnostic(
        code = "soro.cli.catalog_not_found",
        severity = error,
        exit_code = 2,
        title { "no catalog manifest found under " code { #(start_dir) } },
        note { "Looked for catalog.yaml, catalog.toml, catalog.json, and .config/catalog.*." },
        help { "Pass " code("--catalog <PATH>") " or run " code("soro init") " to create one." },
    )]
    CatalogNotFound {
        /// Starting directory where discovery began.
        start_dir: String,
    },
    /// SDK call failed with its domain error code preserved.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Sdk(DiagnosticError),
}

impl From<SdkError> for CliDiagnostic {
    fn from(err: SdkError) -> Self {
        let code = err.code();
        let exit_code = match &err {
            SdkError::Core(_)
            | SdkError::TaskNotFound { name: _ }
            | SdkError::TargetNotFound { name: _ }
            | SdkError::RepoNotFound { key: _ } => EXIT_USAGE,
            SdkError::Git(_)
            | SdkError::Forge(_)
            | SdkError::Daemon(_)
            | SdkError::ChildFailed {
                argv: _,
                status: _,
                stderr: _,
            }
            | SdkError::ChildTimeout {
                argv: _,
                timeout_secs: _,
                stderr: _,
            }
            | SdkError::ForkctlParse { reason: _ }
            | SdkError::Io { path: _, source: _ }
            | _ => EXIT_RUNTIME,
        };
        let help_hint = match &err {
            SdkError::Core(CoreError::InvalidManifest { path: _, reason: _ }) => {
                Some("Check catalog schema fields and run `soro check` after fixing the file.")
            }
            SdkError::TaskNotFound { name: _ } => {
                Some("Declare the task under `tasks:` in your catalog manifest.")
            }
            SdkError::TargetNotFound { name: _ } => {
                Some("Declare the target under `targets:` or use `--tags-expr` instead.")
            }
            SdkError::Core(_)
            | SdkError::Git(_)
            | SdkError::Forge(_)
            | SdkError::Daemon(_)
            | SdkError::RepoNotFound { key: _ }
            | SdkError::ChildFailed {
                argv: _,
                status: _,
                stderr: _,
            }
            | SdkError::ChildTimeout {
                argv: _,
                timeout_secs: _,
                stderr: _,
            }
            | SdkError::ForkctlParse { reason: _ }
            | SdkError::Io { path: _, source: _ }
            | _ => None,
        };
        let base = Diagnostic::builder()
            .code(code)
            .title(err.to_string())
            .exit_code(exit_code);
        let diag = match help_hint {
            Some(hint) => base.help(hint).build(),
            None => base.build(),
        };
        Self::Sdk(DiagnosticError::from(diag))
    }
}

impl CliDiagnostic {
    /// Builds a runtime CLI error.
    #[must_use]
    pub const fn runtime(detail: String) -> Self {
        Self::Runtime { detail }
    }

    /// Builds a CLI usage error (exit code 2).
    #[must_use]
    pub const fn usage(detail: String) -> Self {
        Self::Usage { detail }
    }

    /// Builds a missing-catalog diagnostic.
    #[must_use]
    pub const fn catalog_not_found(start_dir: String) -> Self {
        Self::CatalogNotFound { start_dir }
    }

    /// Boxes this error for `ctl_core::App::run`.
    #[must_use]
    pub fn into_anyhow(self) -> Error {
        Error::new(DiagnosticError::from(self.into_diagnostic()))
    }
}
