//! Parser, writer, and drift checks for `.gitmodules` files.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::error::GitError;

/// One submodule entry from a `.gitmodules` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitmodulesEntry {
    /// Logical submodule section name (`[submodule "<name>"]`).
    pub name: String,
    /// Relative checkout path inside the workspace.
    pub path: String,
    /// Remote clone URL.
    pub url: String,
    /// Optional tracked branch name.
    pub branch: Option<String>,
}

/// Difference found between expected catalog submodules and `.gitmodules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "drift", rename_all = "kebab-case")]
pub enum SubmoduleDrift {
    /// Submodule declared in the catalog is absent from `.gitmodules`.
    MissingEntry {
        /// Submodule path expected in `.gitmodules`.
        path: String,
        /// Expected remote URL.
        expected_url: String,
    },
    /// `.gitmodules` lists a submodule absent from the catalog.
    ExtraEntry {
        /// Submodule path found only in `.gitmodules`.
        path: String,
        /// Recorded remote URL.
        actual_url: String,
    },
    /// `.gitmodules` points a submodule at a different remote URL.
    UrlMismatch {
        /// Submodule path.
        path: String,
        /// Expected URL from the catalog.
        expected_url: String,
        /// Actual URL in `.gitmodules`.
        actual_url: String,
    },
    /// `.gitmodules` tracks a different branch than the catalog.
    BranchMismatch {
        /// Submodule path.
        path: String,
        /// Expected branch name, if any.
        expected_branch: Option<String>,
        /// Actual branch name, if any.
        actual_branch: Option<String>,
    },
}

/// Parses `.gitmodules` text into entries keyed by relative `path`.
///
/// # Errors
///
/// Returns [`GitError::Submodule`] when a section header is malformed or a
/// submodule section lacks `path` or `url`.
pub fn parse_gitmodules(
    source_path: &Path,
    text: &str,
) -> Result<BTreeMap<String, GitmodulesEntry>, GitError> {
    let mut entries = BTreeMap::new();
    let mut current: Option<GitmodulesEntry> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            if let Some(section) = current.take() {
                insert_section(source_path, section, &mut entries)?;
            }
            let name = parse_section_header(source_path, line)?;
            current = Some(GitmodulesEntry {
                name,
                path: String::new(),
                url: String::new(),
                branch: None,
            });
            continue;
        }
        let (section, key, val) = match (current.as_mut(), line.split_once('=')) {
            (Some(section), Some((key, val))) => (section, key.trim(), val.trim().to_owned()),
            (None, _) => {
                return Err(GitError::Submodule {
                    path: source_path.to_path_buf(),
                    reason: format!("key-value outside section: `{line}`"),
                });
            }
            (Some(_), None) => {
                return Err(GitError::Submodule {
                    path: source_path.to_path_buf(),
                    reason: format!("expected `key = value`, got `{line}`"),
                });
            }
        };
        match key {
            "path" => section.path = val,
            "url" => section.url = val,
            "branch" => section.branch = Some(val),
            _ => {}
        }
    }

    if let Some(section) = current.take() {
        insert_section(source_path, section, &mut entries)?;
    }

    Ok(entries)
}

/// Renders submodule entries into sorted `.gitmodules` text.
#[must_use]
pub fn render_gitmodules<'a>(entries: impl IntoIterator<Item = &'a GitmodulesEntry>) -> String {
    let sorted: BTreeMap<&str, &GitmodulesEntry> = entries
        .into_iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let mut out = String::new();
    for entry in sorted.values() {
        let name = &entry.name;
        let _ = writeln!(out, r#"[submodule "{name}"]"#);
        let _ = writeln!(out, "\tpath = {}", entry.path);
        let _ = writeln!(out, "\turl = {}", entry.url);
        if let Some(branch) = entry.branch.as_deref() {
            let _ = writeln!(out, "\tbranch = {branch}");
        }
    }
    out
}

/// Compares expected catalog submodules with actual `.gitmodules` entries.
#[must_use]
pub fn check_gitmodules_parity(
    expected: &BTreeMap<String, GitmodulesEntry>,
    actual: &BTreeMap<String, GitmodulesEntry>,
) -> Vec<SubmoduleDrift> {
    let mut drift = Vec::new();
    for (path, want) in expected {
        match actual.get(path) {
            None => drift.push(SubmoduleDrift::MissingEntry {
                path: path.clone(),
                expected_url: want.url.clone(),
            }),
            Some(found) => {
                if found.url != want.url {
                    drift.push(SubmoduleDrift::UrlMismatch {
                        path: path.clone(),
                        expected_url: want.url.clone(),
                        actual_url: found.url.clone(),
                    });
                }
                if found.branch != want.branch {
                    drift.push(SubmoduleDrift::BranchMismatch {
                        path: path.clone(),
                        expected_branch: want.branch.clone(),
                        actual_branch: found.branch.clone(),
                    });
                }
            }
        }
    }
    for (path, found) in actual {
        if !expected.contains_key(path) {
            drift.push(SubmoduleDrift::ExtraEntry {
                path: path.clone(),
                actual_url: found.url.clone(),
            });
        }
    }
    drift
}

/// Writes `.gitmodules` atomically via temp file, fsync, and rename.
///
/// Returns `Ok(true)` when the file changed on disk, or `Ok(false)` when it
/// already matched `entries`.
///
/// # Errors
///
/// Returns [`GitError::Io`] if reading, writing, syncing, or renaming fails.
pub fn sync_gitmodules_file(
    gitmodules_path: &Path,
    entries: &BTreeMap<String, GitmodulesEntry>,
) -> Result<bool, GitError> {
    let rendered = render_gitmodules(entries.values());
    if let Ok(existing) = fs::read_to_string(gitmodules_path)
        && existing == rendered
    {
        return Ok(false);
    }
    let parent = gitmodules_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    fs::create_dir_all(&parent).map_err(|source| GitError::Io {
        path: parent.clone(),
        source,
    })?;
    let tmp_path = parent.join(".gitmodules.soro.tmp");
    let mut file = File::create(&tmp_path).map_err(|source| GitError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    io_write_all(&mut file, rendered.as_bytes(), &tmp_path)?;
    file.sync_all().map_err(|source| GitError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    drop(file);
    fs::rename(&tmp_path, gitmodules_path).map_err(|source| GitError::Io {
        path: gitmodules_path.to_path_buf(),
        source,
    })?;
    Ok(true)
}

fn io_write_all(file: &mut File, bytes: &[u8], path: &Path) -> Result<(), GitError> {
    file.write_all(bytes).map_err(|source| GitError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn parse_section_header(source_path: &Path, line: &str) -> Result<String, GitError> {
    let inner = line
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("unclosed section header `{line}`"),
        })?;
    let name = inner
        .trim()
        .strip_prefix("submodule")
        .map(str::trim)
        .and_then(|quoted| quoted.strip_prefix('"'))
        .and_then(|quoted| quoted.strip_suffix('"'))
        .filter(|name| !name.is_empty())
        .ok_or_else(|| GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("invalid submodule section header `{line}`"),
        })?;
    Ok(name.to_owned())
}

fn insert_section(
    source_path: &Path,
    entry: GitmodulesEntry,
    entries: &mut BTreeMap<String, GitmodulesEntry>,
) -> Result<(), GitError> {
    match (entry.path.is_empty(), entry.url.is_empty()) {
        (true, _) => Err(GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("submodule `{}` is missing `path`", entry.name),
        }),
        (false, true) => Err(GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("submodule `{}` is missing `url`", entry.name),
        }),
        (false, false) => {
            entries.insert(entry.path.clone(), entry);
            Ok(())
        }
    }
}
