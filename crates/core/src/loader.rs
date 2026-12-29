//! Catalog lookup, parsing, and import graph loading.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, mem,
    path::{Component, Path, PathBuf},
};

use ctl_input::{ConfigSearch, Format, Input, LocatedConfig};
use serde::Serialize;

use crate::{
    error::CoreError,
    expr::TargetExpr,
    model::{CATALOG_SCHEMA_VERSION, CatalogFile, CheckoutMode, MirrorConfig, RepoEntry, TaskDef},
    pattern::{GlobMatcher, MirrorNameTemplate},
};

/// Default file stem searched by [`discover_catalog`].
pub const CATALOG_STEM: &str = "catalog";

/// One resolved repo anchored to its catalog file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedRepo {
    /// Repo key in the merged catalog.
    pub key: String,
    /// Fields read from the repo's catalog file.
    pub entry: RepoEntry,
    /// Checkout path relative to the root catalog folder.
    pub rel_path: PathBuf,
    /// Full path to the file that declared this repo.
    pub source_file: PathBuf,
    /// Final checkout mode after applying workspace defaults.
    pub checkout: CheckoutMode,
    /// Final mirror config after merging repo overrides.
    pub mirror: MirrorConfig,
}

/// Merged catalog after loading all `imports`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCatalog {
    /// Full path to the root catalog file.
    pub root_file: PathBuf,
    /// Root folder that owns the catalog.
    pub root_dir: PathBuf,
    /// Catalog name taken from the root folder name.
    pub name: String,
    /// Root settings plus merged `targets` and `tasks` from imports.
    pub manifest: CatalogFile,
    /// All merged repos keyed by unique name.
    pub repos: BTreeMap<String, ResolvedRepo>,
    /// All loaded catalog files in load order.
    pub loaded_files: Vec<PathBuf>,
}

/// Walks up from `start` to find `catalog.{yaml,yml,toml,json,jsonc}` or
/// `.config/catalog.*`.
///
/// # Errors
///
/// Returns [`CoreError::Input`] on duplicate files or read errors.
pub fn discover_catalog(start: &Path) -> Result<Option<LocatedConfig>, CoreError> {
    Input::locate_config(start, CATALOG_STEM, ConfigSearch::project()).map_err(CoreError::from)
}

/// Parses one catalog text in `format` and checks its schema and rules.
///
/// # Errors
///
/// Returns [`CoreError`] when parsing fails or a rule is not valid.
pub fn parse_catalog_str(
    name: &str,
    text: &str,
    format: &'static dyn Format,
) -> Result<CatalogFile, CoreError> {
    let file: CatalogFile = Input::new_with_format(name, text, format)
        .with_source_context()
        .parse()?;
    validate_file(name, &file)?;
    Ok(file)
}

/// Loads `path` and all `imports`, resolves repo paths from each file,
/// catches import cycles, and rejects duplicate repo keys.
///
/// # Errors
///
/// Returns [`CoreError`] on read, parse, schema, cycle, or duplicate errors.
pub fn load_catalog(path: &Path) -> Result<ResolvedCatalog, CoreError> {
    let root_file = canonicalize_file(path)?;
    let root_dir = ctl_input::project_root_of(&root_file);
    let name = root_dir.file_name().map_or_else(
        || "catalog".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );

    let mut root_parsed = read_and_parse(&root_file)?;
    let root_repos = mem::take(&mut root_parsed.repos);
    let root_imports = mem::take(&mut root_parsed.imports);
    let root_dir_cfg = root_parsed.catalog.dir.clone();
    let out = ResolvedCatalog {
        root_file: root_file.clone(),
        root_dir,
        name,
        manifest: root_parsed,
        repos: BTreeMap::new(),
        loaded_files: Vec::new(),
    };
    let mut state = LoadState {
        out,
        visited: BTreeSet::new(),
        stack: Vec::new(),
    };
    state.visit_parts(
        &root_file,
        &root_dir_cfg,
        BTreeMap::new(),
        BTreeMap::new(),
        root_repos,
        root_imports,
    )?;
    Ok(state.out)
}

struct LoadState {
    out: ResolvedCatalog,
    visited: BTreeSet<PathBuf>,
    stack: Vec<PathBuf>,
}

impl LoadState {
    fn visit_parts(
        &mut self,
        file_path: &Path,
        catalog_dir: &str,
        targets: BTreeMap<String, String>,
        tasks: BTreeMap<String, TaskDef>,
        repos: BTreeMap<String, RepoEntry>,
        imports: Vec<String>,
    ) -> Result<(), CoreError> {
        let in_stack = self.stack.iter().any(|item| item == file_path);
        match (in_stack, self.visited.insert(file_path.to_path_buf())) {
            (true, _) => {
                let mut chain = self.stack.clone();
                chain.push(file_path.to_path_buf());
                return Err(CoreError::ImportCycle {
                    path: file_path.to_path_buf(),
                    chain,
                });
            }
            (false, false) => return Ok(()),
            (false, true) => {}
        }

        self.stack.push(file_path.to_path_buf());
        self.out.loaded_files.push(file_path.to_path_buf());

        for (name, expr) in targets {
            self.out.manifest.targets.entry(name).or_insert(expr);
        }
        for (name, task) in tasks {
            self.out.manifest.tasks.entry(name).or_insert(task);
        }

        let file_dir = ctl_input::project_root_of(file_path);
        let base_dir =
            if catalog_dir == "." { file_dir.clone() } else { file_dir.join(catalog_dir) };

        for (key, entry) in repos {
            let resolved = self.resolve_repo(&key, entry, file_path, &base_dir)?;
            self.check_unique_repo(&resolved, file_path)?;
            self.out.repos.insert(key, resolved);
        }

        let import_base = file_path.parent().unwrap_or(&file_dir);
        for child_rel in imports {
            let child_path = canonicalize_file(&import_base.join(&child_rel))?;
            if self.stack.iter().any(|item| item == &child_path) {
                let mut chain = self.stack.clone();
                chain.push(child_path.clone());
                return Err(CoreError::ImportCycle {
                    path: child_path,
                    chain,
                });
            }
            if !self.visited.contains(&child_path) {
                let child = read_and_parse(&child_path)?;
                self.visit_parts(
                    &child_path,
                    &child.catalog.dir,
                    child.targets,
                    child.tasks,
                    child.repos,
                    child.imports,
                )?;
            }
        }

        let _ = self.stack.pop();
        Ok(())
    }

    fn check_unique_repo(
        &self,
        resolved: &ResolvedRepo,
        file_path: &Path,
    ) -> Result<(), CoreError> {
        if let Some(existing) = self.out.repos.get(&resolved.key) {
            return Err(CoreError::DuplicateRepo {
                key: resolved.key.clone(),
                first: existing.source_file.clone(),
                second: file_path.to_path_buf(),
            });
        }
        let collision = (resolved.checkout != CheckoutMode::Remote)
            .then(|| {
                self.out.repos.values().find(|repo| {
                    repo.checkout != CheckoutMode::Remote && repo.rel_path == resolved.rel_path
                })
            })
            .flatten();
        collision.map_or(Ok(()), |other| {
            Err(CoreError::InvalidManifest {
                path: file_path.display().to_string(),
                reason: format!(
                    "repos `{}` and `{}` share checkout path `{}`",
                    other.key,
                    resolved.key,
                    resolved.rel_path.display()
                ),
            })
        })
    }

    fn resolve_repo(
        &self,
        key: &str,
        entry: RepoEntry,
        source_file: &Path,
        file_base_dir: &Path,
    ) -> Result<ResolvedRepo, CoreError> {
        if entry.upstream.trim().is_empty() {
            return Err(CoreError::InvalidManifest {
                path: source_file.display().to_string(),
                reason: format!("repo `{key}` must declare `upstream`"),
            });
        }
        let mirror = entry.mirror.as_ref().map_or_else(
            || self.out.manifest.mirror.clone(),
            |patch| self.out.manifest.mirror.clone().with_partial(patch.clone()),
        );
        validate_mirror_config(&mirror)?;

        let checkout = entry.checkout.unwrap_or(self.out.manifest.catalog.checkout);
        let raw_rel = entry.path.as_deref().unwrap_or(key);
        let abs_checkout = normalize_path(&file_base_dir.join(raw_rel));
        let rel_path = abs_checkout
            .strip_prefix(&self.out.root_dir)
            .ok()
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| {
                (checkout == CheckoutMode::Remote).then(|| {
                    normalize_path(&self.out.root_dir.join(key))
                        .strip_prefix(&self.out.root_dir)
                        .ok()
                        .filter(|rel| !rel.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                })?
            })
            .ok_or_else(|| CoreError::InvalidManifest {
                path: source_file.display().to_string(),
                reason: format!("repo `{key}` checkout path `{raw_rel}` escapes the catalog root"),
            })?;

        Ok(ResolvedRepo {
            key: key.to_owned(),
            entry,
            rel_path,
            source_file: source_file.to_path_buf(),
            checkout,
            mirror,
        })
    }
}

fn read_and_parse(path: &Path) -> Result<CatalogFile, CoreError> {
    let input = Input::open(path)?.with_source_context();
    let parsed: CatalogFile = input.parse()?;
    validate_file(&path.display().to_string(), &parsed)?;
    Ok(parsed)
}

fn validate_file(path: &str, file: &CatalogFile) -> Result<(), CoreError> {
    if file.schema != CATALOG_SCHEMA_VERSION {
        return Err(CoreError::InvalidManifest {
            path: path.to_owned(),
            reason: format!(
                "unsupported catalog schema {} (expected {CATALOG_SCHEMA_VERSION})",
                file.schema
            ),
        });
    }
    validate_mirror_config(&file.mirror)?;
    for expr in file.targets.values() {
        let _ = TargetExpr::parse(expr)?;
    }
    Ok(())
}

fn validate_mirror_config(mirror: &MirrorConfig) -> Result<(), CoreError> {
    let _ = MirrorNameTemplate::parse(&mirror.name_pattern)?;
    let _ = GlobMatcher::compile(mirror.branches.iter().map(String::as_str), Some("main"))?;
    let _ = GlobMatcher::compile(mirror.tags.iter().map(String::as_str), None)?;
    let _ = GlobMatcher::compile(mirror.releases.assets.iter().map(String::as_str), None)?;
    Ok(())
}

fn canonicalize_file(path: &Path) -> Result<PathBuf, CoreError> {
    fs::canonicalize(path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = normalized.pop();
            }
            other @ (Component::Prefix(_) | Component::RootDir | Component::Normal(_)) => {
                normalized.push(other.as_os_str());
            }
        }
    }
    normalized
}
