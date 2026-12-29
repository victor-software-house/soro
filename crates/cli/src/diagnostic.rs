//! CLI errors rendered through `ctl-core`.

use anyhow::Error;
use ctl_core::diagnostic::{Diagnostic, DiagnosticError, IntoDiagnostic as _};
use soro_sdk::SdkError;
use thiserror::Error;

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
    /// SDK call failed with its domain error code preserved.
    #[error(transparent)]
    #[diagnostic(transparent)]
    Sdk(DiagnosticError),
}

impl From<SdkError> for CliDiagnostic {
    fn from(err: SdkError) -> Self {
        let diag = Diagnostic::builder()
            .code(err.code())
            .title(err.to_string())
            .build();
        Self::Sdk(DiagnosticError::from(diag))
    }
}

impl CliDiagnostic {
    /// Builds a runtime CLI error.
    #[must_use]
    pub const fn runtime(detail: String) -> Self {
        Self::Runtime { detail }
    }

    /// Boxes this error for `ctl_core::App::run`.
    #[must_use]
    pub fn into_anyhow(self) -> Error {
        Error::new(DiagnosticError::from(self.into_diagnostic()))
    }
}
