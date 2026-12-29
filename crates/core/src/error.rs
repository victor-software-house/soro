//! Error types for `soro-core`.

use std::{io, path::PathBuf};

use ctl_input::InputError;
use thiserror::Error;

/// Error returned when `soro-core` parses, checks, or plans a catalog.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CoreError {
    /// Catalog file failed schema or syntax parsing.
    #[error("catalog parse failed: {source}")]
    Input {
        /// Underlying located parse error from `ctl-input`.
        #[from]
        source: InputError,
    },
    /// Catalog file failed a semantic check.
    #[error("invalid catalog at {path}: {reason}")]
    InvalidManifest {
        /// Path of the file that failed checks.
        path: String,
        /// Short reason for the failure.
        reason: String,
    },
    /// Recursive `imports` formed a cycle.
    #[error("catalog import cycle involving {}", path.display())]
    ImportCycle {
        /// Canonical path that closed the import cycle.
        path: PathBuf,
        /// Ordered chain of files leading to the cycle.
        chain: Vec<PathBuf>,
    },
    /// Two catalog files declared the same repo key.
    #[error("duplicate repo key `{key}` in {} (already defined in {})", second.display(), first.display())]
    DuplicateRepo {
        /// Repeated repository key.
        key: String,
        /// First catalog file that declared the key.
        first: PathBuf,
        /// Second catalog file that repeated the key.
        second: PathBuf,
    },
    /// Mirror name template was invalid or had an unknown token.
    #[error("invalid mirror name pattern `{pattern}`: {reason}")]
    InvalidPattern {
        /// Pattern text that failed checks.
        pattern: String,
        /// Short reason for the failure.
        reason: String,
    },
    /// Branch, tag, or asset glob failed to compile.
    #[error("invalid glob `{pattern}`: {reason}")]
    InvalidGlob {
        /// Glob string that failed to compile.
        pattern: String,
        /// Short reason for the failure.
        reason: String,
    },
    /// Target filter expression had invalid syntax.
    #[error("invalid target expression `{expr}` at offset {offset}: {reason}")]
    InvalidExpression {
        /// Raw expression text.
        expr: String,
        /// Byte offset where parsing failed.
        offset: usize,
        /// Short reason for the failure.
        reason: String,
    },
    /// Lockfile could not be parsed or had an unsupported schema.
    #[error("invalid catalog lockfile: {reason}")]
    InvalidLockfile {
        /// Short reason for the failure.
        reason: String,
    },
    /// Reading a file from disk failed.
    #[error("read {}: {source}", path.display())]
    Io {
        /// Path that could not be read.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
}

impl CoreError {
    /// Returns the error code for this failure.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Input { source: _ } => "soro.core.input",
            Self::InvalidManifest { path: _, reason: _ } => "soro.core.invalid_manifest",
            Self::ImportCycle { path: _, chain: _ } => "soro.core.import_cycle",
            Self::DuplicateRepo {
                key: _,
                first: _,
                second: _,
            } => "soro.core.duplicate_repo",
            Self::InvalidPattern {
                pattern: _,
                reason: _,
            } => "soro.core.invalid_pattern",
            Self::InvalidGlob {
                pattern: _,
                reason: _,
            } => "soro.core.invalid_glob",
            Self::InvalidExpression {
                expr: _,
                offset: _,
                reason: _,
            } => "soro.core.invalid_expression",
            Self::InvalidLockfile { reason: _ } => "soro.core.invalid_lockfile",
            Self::Io { path: _, source: _ } => "soro.core.io",
        }
    }
}
