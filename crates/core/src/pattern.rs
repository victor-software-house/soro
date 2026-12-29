//! Mirror name templates and glob matchers for branches, tags, and assets.

use bok::{Builder, EnumStr};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::error::CoreError;

/// Placeholder token inside a [`MirrorNameTemplate`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Var(TemplateVar),
}

/// Supported variables in a mirror name template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumStr)]
#[bok(rename_all = "kebab-case")]
enum TemplateVar {
    Name,
    Repo,
    Owner,
    Group,
    Catalog,
}

/// Values substituted into a [`MirrorNameTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Builder)]
pub struct MirrorNameContext<'a> {
    /// Catalog repository key.
    pub name: &'a str,
    /// Upstream repository name without owner.
    pub repo: &'a str,
    /// Upstream owner or namespace.
    pub owner: &'a str,
    /// Optional catalog group name.
    pub group: Option<&'a str>,
    /// Catalog stem or workspace name.
    pub catalog: &'a str,
}

/// Parsed mirror name template supporting `{name}`, `{repo}`, `{owner}`,
/// `{group}`, and `{catalog}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorNameTemplate {
    raw: String,
    segments: Vec<Segment>,
}

impl MirrorNameTemplate {
    /// Parses and checks a mirror name template.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::InvalidPattern`] on empty templates, unclosed
    /// braces, stray closing braces, or unknown variable names.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        if raw.trim().is_empty() {
            return Err(CoreError::InvalidPattern {
                pattern: raw.to_owned(),
                reason: "pattern must not be empty".to_owned(),
            });
        }
        let segments = parse_segments(raw)?;
        Ok(Self {
            raw: raw.to_owned(),
            segments,
        })
    }

    /// Returns the raw template text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Expands this template with `ctx` and checks the resulting repo name.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::InvalidPattern`] when `{group}` is referenced on an
    /// entry with no group or when the expanded name has unsafe characters.
    pub fn expand(&self, ctx: &MirrorNameContext<'_>) -> Result<String, CoreError> {
        let mut out = String::with_capacity(self.raw.len() + 16);
        for segment in &self.segments {
            match segment {
                Segment::Literal(lit) => out.push_str(lit),
                Segment::Var(var) => out.push_str(self.resolve_var(*var, ctx)?),
            }
        }
        validate_mirror_repo_name(&self.raw, &out)?;
        Ok(out)
    }

    fn resolve_var<'a>(
        &self,
        var: TemplateVar,
        ctx: &'a MirrorNameContext<'a>,
    ) -> Result<&'a str, CoreError> {
        match var {
            TemplateVar::Name => Ok(ctx.name),
            TemplateVar::Repo => Ok(ctx.repo),
            TemplateVar::Owner => Ok(ctx.owner),
            TemplateVar::Catalog => Ok(ctx.catalog),
            TemplateVar::Group => ctx.group.ok_or_else(|| CoreError::InvalidPattern {
                pattern: self.raw.clone(),
                reason: "template uses {group} but repo has no group".to_owned(),
            }),
        }
    }
}

fn parse_segments(raw: &str) -> Result<Vec<Segment>, CoreError> {
    let mut segments = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        match rest.find(['{', '}']) {
            None => {
                segments.push(Segment::Literal(rest.to_owned()));
                break;
            }
            Some(pos) => {
                let (head, tail) =
                    rest.split_at_checked(pos)
                        .ok_or_else(|| CoreError::InvalidPattern {
                            pattern: raw.to_owned(),
                            reason: "invalid utf-8 boundary".to_owned(),
                        })?;
                if !head.is_empty() {
                    segments.push(Segment::Literal(head.to_owned()));
                }
                let (token, after_close) = match tail.strip_prefix('{') {
                    None => {
                        return Err(CoreError::InvalidPattern {
                            pattern: raw.to_owned(),
                            reason: "unexpected closing brace `}`".to_owned(),
                        });
                    }
                    Some(after_open) => {
                        after_open
                            .split_once('}')
                            .ok_or_else(|| CoreError::InvalidPattern {
                                pattern: raw.to_owned(),
                                reason: "unclosed placeholder `{`".to_owned(),
                            })?
                    }
                };
                let var =
                    token
                        .parse::<TemplateVar>()
                        .map_err(|err| CoreError::InvalidPattern {
                            pattern: raw.to_owned(),
                            reason: format!("unknown placeholder `{{{token}}}`: {err}"),
                        })?;
                segments.push(Segment::Var(var));
                rest = after_close;
            }
        }
    }
    Ok(segments)
}

fn validate_mirror_repo_name(pattern: &str, name: &str) -> Result<(), CoreError> {
    let valid_chars = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if name.is_empty() || name == "." || name == ".." || !valid_chars {
        return Err(CoreError::InvalidPattern {
            pattern: pattern.to_owned(),
            reason: format!("expanded mirror name `{name}` is not a valid repo name"),
        });
    }
    Ok(())
}

/// Compiled glob matcher for Git branch names, tag names, or release assets.
#[derive(Debug, Clone)]
pub struct GlobMatcher {
    include: GlobSet,
    exclude: GlobSet,
}

impl GlobMatcher {
    /// Compiles glob patterns, expanding `$default` when `default_branch` is
    /// given.
    ///
    /// Leading `!` marks an exclusion pattern. A candidate matches when it hits
    /// at least one include pattern and zero exclude patterns.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::InvalidGlob`] when any pattern is empty or has
    /// invalid glob syntax.
    pub fn compile<'a>(
        patterns: impl IntoIterator<Item = &'a str>,
        default_branch: Option<&str>,
    ) -> Result<Self, CoreError> {
        let mut include = GlobSetBuilder::new();
        let mut exclude = GlobSetBuilder::new();
        for raw in patterns {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::InvalidGlob {
                    pattern: raw.to_owned(),
                    reason: "glob pattern must not be empty".to_owned(),
                });
            }
            let (is_negated, body) = trimmed
                .strip_prefix('!')
                .map_or((false, trimmed), |inner| (true, inner));
            let expanded = if body == "$default" {
                let Some(branch) = default_branch else {
                    continue;
                };
                globset::escape(branch)
            } else {
                body.to_owned()
            };
            let glob = GlobBuilder::new(&expanded)
                .literal_separator(true)
                .build()
                .map_err(|err| CoreError::InvalidGlob {
                    pattern: raw.to_owned(),
                    reason: err.to_string(),
                })?;
            if is_negated {
                exclude.add(glob);
            } else {
                include.add(glob);
            }
        }
        let include = include.build().map_err(|err| CoreError::InvalidGlob {
            pattern: String::from("<set>"),
            reason: err.to_string(),
        })?;
        let exclude = exclude.build().map_err(|err| CoreError::InvalidGlob {
            pattern: String::from("<exclude>"),
            reason: err.to_string(),
        })?;
        Ok(Self { include, exclude })
    }

    /// Returns `true` when `candidate` matches the compiled include/exclude
    /// rules.
    #[must_use]
    pub fn is_match(&self, candidate: &str) -> bool {
        self.include.is_match(candidate) && !self.exclude.is_match(candidate)
    }
}
