//! Parser, writer, and drift checks for `.gitmodules` files.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, File},
    io::{ErrorKind, Write as _},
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
    /// Additional preserved submodule keys (such as `shallow`, `update`, or
    /// `ignore`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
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

/// Parses `.gitmodules` text into entries keyed by relative `path`, preserving
/// extra submodule settings and decoding Git config quoted values.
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
                extra: BTreeMap::new(),
            });
            continue;
        }
        let (section, key, raw_val) = match (current.as_mut(), line.split_once('=')) {
            (Some(section), Some((key, val))) => (section, key.trim(), val.trim()),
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
        let val = decode_config_field(source_path, raw_val)?;
        match key {
            "path" => section.path = val,
            "url" => section.url = val,
            "branch" => section.branch = Some(val),
            other => {
                section.extra.insert(other.to_owned(), val);
            }
        }
    }

    if let Some(section) = current.take() {
        insert_section(source_path, section, &mut entries)?;
    }

    Ok(entries)
}

/// Renders submodule entries into sorted, safely escaped `.gitmodules` text.
///
/// # Errors
///
/// Returns [`GitError::Submodule`] if any name, key, or value contains control
/// characters such as newlines.
pub fn render_gitmodules<'a>(
    entries: impl IntoIterator<Item = &'a GitmodulesEntry>,
) -> Result<String, GitError> {
    let sorted: BTreeMap<&str, &GitmodulesEntry> = entries
        .into_iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let mut out = String::new();
    for entry in sorted.values() {
        let name = escape_section_name(&entry.name)?;
        let path_val = encode_config_field(&entry.path)?;
        let url_val = encode_config_field(&entry.url)?;
        let _ = writeln!(out, r#"[submodule "{name}"]"#);
        let _ = writeln!(out, "\tpath = {path_val}");
        let _ = writeln!(out, "\turl = {url_val}");
        if let Some(branch) = entry.branch.as_deref() {
            let branch_val = encode_config_field(branch)?;
            let _ = writeln!(out, "\tbranch = {branch_val}");
        }
        for (key, val) in &entry.extra {
            if !is_valid_config_key(key) {
                return Err(GitError::Submodule {
                    path: PathBuf::from(&entry.path),
                    reason: format!("invalid gitmodules key `{key}`"),
                });
            }
            let encoded = encode_config_field(val)?;
            let _ = writeln!(out, "\t{key} = {encoded}");
        }
    }
    Ok(out)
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

/// Writes `.gitmodules` atomically via temp file, fsync, and rename,
/// preserving existing unmanaged keys on matching submodule paths.
///
/// Returns `Ok(true)` when the file changed on disk, or `Ok(false)` when it
/// already matched.
///
/// # Errors
///
/// Returns [`GitError::Submodule`] if values contain control characters or
/// [`GitError::Io`] if reading, writing, syncing, or renaming fails.
pub fn sync_gitmodules_file(
    gitmodules_path: &Path,
    entries: &BTreeMap<String, GitmodulesEntry>,
) -> Result<bool, GitError> {
    let existing_raw = match fs::read_to_string(gitmodules_path) {
        Ok(raw) => Some(raw),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(source) => {
            return Err(GitError::Io {
                path: gitmodules_path.to_path_buf(),
                source,
            });
        }
    };
    let existing_parsed = existing_raw
        .as_deref()
        .map(|raw| parse_gitmodules(gitmodules_path, raw))
        .transpose()?
        .unwrap_or_default();

    let mut merged = entries.clone();
    for (path, entry) in &mut merged {
        if let Some(prev) = existing_parsed.get(path) {
            for (k, v) in &prev.extra {
                entry.extra.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    let rendered = render_gitmodules(merged.values())?;
    if existing_raw.as_deref() == Some(rendered.as_str()) {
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
    let quoted = inner
        .trim()
        .strip_prefix("submodule")
        .map(str::trim)
        .filter(|rest| rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2)
        .ok_or_else(|| GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("invalid submodule section header `{line}`"),
        })?;
    let decoded = decode_config_field(source_path, quoted)?;
    if decoded.is_empty() {
        return Err(GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("empty submodule section name in `{line}`"),
        });
    }
    Ok(decoded)
}

fn escape_section_name(name: &str) -> Result<String, GitError> {
    reject_control_chars(name)?;
    Ok(name.replace('\\', r"\\").replace('"', r#"\""#))
}

fn encode_config_field(text: &str) -> Result<String, GitError> {
    reject_control_chars(text)?;
    let needs_quotes = text.is_empty()
        || text.starts_with(' ')
        || text.ends_with(' ')
        || text.contains(['#', ';', '"', '\\', '\t']);
    if !needs_quotes {
        return Ok(text.to_owned());
    }
    let escaped = text.replace('\\', r"\\").replace('"', r#"\""#);
    Ok(format!(r#""{escaped}""#))
}

fn decode_config_field(source_path: &Path, raw: &str) -> Result<String, GitError> {
    let mut out = String::with_capacity(raw.len());
    let mut in_quotes = false;
    let mut last_significant_len = 0_usize;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                last_significant_len = out.len();
            }
            '\\' => {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => {
                        return Err(GitError::Submodule {
                            path: source_path.to_path_buf(),
                            reason: "trailing backslash in gitmodules value".to_owned(),
                        });
                    }
                }
                last_significant_len = out.len();
            }
            '#' | ';' if !in_quotes => break,
            other => {
                out.push(other);
                if in_quotes || !other.is_whitespace() {
                    last_significant_len = out.len();
                }
            }
        }
    }
    if in_quotes {
        return Err(GitError::Submodule {
            path: source_path.to_path_buf(),
            reason: format!("unclosed quote in gitmodules value `{raw}`"),
        });
    }
    out.truncate(last_significant_len);
    Ok(out)
}

fn reject_control_chars(value: &str) -> Result<(), GitError> {
    if value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(GitError::Submodule {
            path: PathBuf::from(".gitmodules"),
            reason: "gitmodules value contains control characters".to_owned(),
        });
    }
    Ok(())
}

fn is_valid_config_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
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
