//! Atomic `catalog.lock` reading and writing.

use std::{
    fs::{self, File},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
};

use soro_core::CatalogLock;

use crate::error::SdkError;

/// Default lockfile name written beside a root catalog file.
pub const LOCKFILE_NAME: &str = "catalog.lock";

/// Returns the default `catalog.lock` path inside `root_dir`.
#[must_use]
pub fn lockfile_path(root_dir: &Path) -> PathBuf {
    root_dir.join(LOCKFILE_NAME)
}

/// Reads and parses `catalog.lock` at `path`, returning `Ok(None)` if absent.
///
/// # Errors
///
/// Returns [`SdkError::Io`] on non-`NotFound` read errors or [`SdkError::Core`]
/// when the lockfile syntax or schema is invalid.
pub fn read_lockfile(path: &Path) -> Result<Option<CatalogLock>, SdkError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(SdkError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let parsed = CatalogLock::from_toml_str(&raw)?;
    Ok(Some(parsed))
}

/// Writes `lock` atomically via temp file, fsync, and rename.
///
/// Returns `Ok(false)` without touching disk when the file already matches the
/// serialized lockfile bytes (zero writes on no-op sync).
///
/// # Errors
///
/// Returns [`SdkError::Core`] on serialization failure or [`SdkError::Io`] on
/// filesystem errors.
pub fn write_lockfile_atomic(path: &Path, lock: &CatalogLock) -> Result<bool, SdkError> {
    let rendered = lock.to_toml_string()?;
    if let Ok(existing) = fs::read_to_string(path)
        && existing == rendered
    {
        return Ok(false);
    }

    let parent = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    fs::create_dir_all(&parent).map_err(|source| SdkError::Io {
        path: parent.clone(),
        source,
    })?;

    let tmp_path = parent.join(".catalog.lock.soro.tmp");
    let mut file = File::create(&tmp_path).map_err(|source| SdkError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    file.write_all(rendered.as_bytes())
        .map_err(|source| SdkError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    file.sync_all().map_err(|source| SdkError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    drop(file);

    fs::rename(&tmp_path, path).map_err(|source| SdkError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(true)
}
