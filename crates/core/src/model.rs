//! Declarative catalog schema, defaults, and overlay types for `soro`.

use std::{collections::BTreeMap, fmt};

use bok::{Defaults, EnumStr, Partial, With};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, SeqAccess, Visitor},
};

/// Current schema version for catalog files.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// Checkout mode for a repository declared in a `soro` catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum CheckoutMode {
    /// Standalone Git working tree checkout.
    #[default]
    Clone,
    /// Git submodule tracked in `.gitmodules`.
    Submodule,
    /// Bare Git object cache with no working tree.
    Bare,
    /// Remote mirror only with no local checkout.
    Remote,
}

/// Lockfile verbosity for tags and releases.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum LockRefsMode {
    /// Write counts and BLAKE3 digests for tags and releases.
    #[default]
    Summary,
    /// Write every matched tag and release map entry.
    Full,
}

/// Target visibility for created mirror repositories.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum MirrorVisibility {
    /// Private mirror repository.
    #[default]
    Private,
    /// Organization-internal mirror repository.
    Internal,
    /// Public mirror repository.
    Public,
}

/// GitHub Actions policy applied to managed mirrors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum ActionsPolicy {
    /// Disable Actions before the first ref push.
    #[default]
    Disabled,
    /// Keep Actions enabled on the mirror.
    Enabled,
    /// Keep the forge default as-is.
    Inherit,
}

/// Policy when an upstream branch is not a fast-forward over the mirror tip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum DivergedBranchPolicy {
    /// Keep the mirror branch intact and save the upstream tip under
    /// `diverged/`.
    #[default]
    Archive,
    /// Report a divergence failure without writing refs.
    Fail,
    /// Force-update the mirror branch with a ref lease.
    Force,
}

/// Policy when an upstream branch or tag disappears.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum DeletedRefPolicy {
    /// Keep the ref on the mirror.
    #[default]
    Keep,
    /// Delete the ref from the mirror with a ref lease.
    Prune,
}

/// Policy when an existing upstream tag moves to a different object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum MovedTagPolicy {
    /// Keep the mirror tag and archive the new target under `diverged/`.
    #[default]
    Archive,
    /// Keep the mirror tag as-is.
    Keep,
    /// Force-update the mirror tag with a ref lease.
    Force,
}

/// Policy when an upstream repository returns gone or deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, EnumStr)]
#[bok(rename_all = "kebab-case", serde)]
pub enum UpstreamDeletedPolicy {
    /// Mark the lock entry deleted and keep the mirror intact.
    #[default]
    Pause,
    /// Mark the mirror for archival while keeping refs intact.
    Archive,
    /// Treat a missing upstream as a hard sync failure.
    Fail,
}

/// Concurrency limits for network, per-host, and local Git work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "concurrency")]
#[serde(default, deny_unknown_fields)]
pub struct ConcurrencyConfig {
    /// Max concurrent network tasks (`0` picks `clamp(cores * 2, 6, 16)`).
    pub network: usize,
    /// Max concurrent tasks per host (`0` disables per-host cap).
    pub per_host: usize,
    /// Max concurrent local Git tasks (`0` picks CPU parallelism).
    pub local: usize,
}

impl ConcurrencyConfig {
    /// Resolves adaptive defaults against a machine's core count.
    #[must_use]
    pub fn resolved(self, cores: usize) -> Self {
        let cores = cores.max(1);
        Self {
            network: if self.network == 0 {
                cores.saturating_mul(2).clamp(6, 16)
            } else {
                self.network
            },
            per_host: self.per_host,
            local: if self.local == 0 { cores } else { self.local },
        }
    }
}

/// Timeout limits in seconds (`0` disables a limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "timeouts")]
#[serde(default, deny_unknown_fields)]
pub struct TimeoutConfig {
    /// Connect and idle-read timeout in seconds for HTTP requests.
    pub http: u64,
    /// Total pack or asset transfer cap in seconds (`0` means no cap).
    pub transfer: u64,
    /// Default timeout in seconds for tasks and hooks.
    pub task: u64,
}

/// Top-level catalog defaults under `catalog:`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "catalog")]
#[serde(default, deny_unknown_fields)]
pub struct CatalogConfig {
    /// Default base directory for repo checkouts relative to the catalog root.
    pub dir: String,
    /// Default checkout mode for repos that do not set one.
    #[bok(defaults(skip))]
    pub checkout: CheckoutMode,
    /// Default lockfile detail level for tags and releases.
    #[bok(defaults(skip))]
    pub lock_refs: LockRefsMode,
    /// Whether `sync` updates `.gitignore` for `clone` and `bare` checkouts.
    pub sync_gitignore: bool,
    /// Network, per-host, and local worker caps.
    #[bok(defaults(skip))]
    pub concurrency: ConcurrencyConfig,
    /// HTTP, transfer, and task timeouts.
    #[bok(defaults(skip))]
    pub timeouts: TimeoutConfig,
}

/// Policy rules governing mirror divergence, deletion, and gone upstreams.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, With, Partial)]
#[bok(partial(
    name = "MirrorPolicyOverride",
    derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize),
    attr(serde(default, deny_unknown_fields))
))]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::struct_field_names,
    reason = "matches catalog manifest mirror.policy.* keys verbatim"
)]
pub struct MirrorPolicy {
    /// Action when an upstream branch is not a fast-forward over the mirror.
    pub on_diverged_branch: DivergedBranchPolicy,
    /// Action when an upstream branch or tag is removed.
    pub on_deleted_ref: DeletedRefPolicy,
    /// Action when an existing upstream tag moves to another object.
    pub on_moved_tag: MovedTagPolicy,
    /// Action when an upstream repo is deleted.
    pub on_upstream_deleted: UpstreamDeletedPolicy,
}

/// Settings for mirroring releases and assets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Defaults, With, Partial)]
#[bok(
    defaults(file = "src/assets/defaults.toml", section = "releases"),
    partial(
        name = "ReleaseMirrorOverride",
        derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize),
        attr(serde(default, deny_unknown_fields))
    )
)]
#[serde(default, deny_unknown_fields)]
pub struct ReleaseMirrorConfig {
    /// Whether to mirror forge releases and assets.
    pub enabled: bool,
    /// Max recent releases to mirror (`0` means unlimited).
    pub limit: usize,
    /// Glob filters for release asset filenames.
    pub assets: Vec<String>,
    /// Max bytes per release asset (`0` means unlimited).
    pub max_asset_bytes: u64,
}

/// Mirror setup and ref-selection defaults under `mirror:`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Defaults, With, Partial)]
#[bok(
    defaults(file = "src/assets/defaults.toml", section = "mirror"),
    partial(
        name = "MirrorOverride",
        derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize),
        attr(serde(default, deny_unknown_fields))
    )
)]
#[serde(default, deny_unknown_fields)]
pub struct MirrorConfig {
    /// Target forge organization or owner hosting private mirrors.
    #[bok(defaults(skip))]
    pub org: Option<String>,
    /// Name template supporting `{name}`, `{repo}`, `{owner}`, `{group}`, and
    /// `{catalog}`.
    pub name_pattern: String,
    /// Visibility for created mirrors.
    #[bok(defaults(skip))]
    pub visibility: MirrorVisibility,
    /// Actions policy applied to mirrors.
    #[bok(defaults(skip))]
    pub actions: ActionsPolicy,
    /// GitHub custom properties applied to mirrors (defaults to `mirror=true`
    /// on use).
    #[bok(defaults(skip))]
    pub custom_properties: BTreeMap<String, String>,
    /// Branch glob filters (`$default` expands to the upstream default branch).
    pub branches: Vec<String>,
    /// Tag glob filters.
    pub tags: Vec<String>,
    /// Release and asset mirroring settings.
    #[bok(defaults(skip), partial(nested = ReleaseMirrorOverride))]
    pub releases: ReleaseMirrorConfig,
    /// Divergence, deletion, and gone-upstream policies.
    #[bok(defaults(skip), partial(nested = MirrorPolicyOverride))]
    pub policy: MirrorPolicy,
}

impl MirrorConfig {
    /// Returns effective custom properties, always ensuring `mirror = "true"`
    /// unless overridden explicitly.
    #[must_use]
    pub fn effective_custom_properties(&self) -> BTreeMap<String, String> {
        let mut props = self.custom_properties.clone();
        props
            .entry("mirror".to_owned())
            .or_insert_with(|| "true".to_owned());
        props
    }
}

/// Background daemon defaults under `daemon:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Defaults, With)]
#[bok(file = "src/assets/defaults.toml", section = "daemon")]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// Background refresh interval in seconds (`0` disables periodic refresh).
    pub refresh_secs: u64,
    /// Idle shutdown timeout in seconds (`0` stays resident).
    pub idle_secs: u64,
    /// Maximum framed socket message size in bytes.
    pub max_frame_bytes: usize,
}

/// Command specification for a task: either a shell command string or an
/// explicit argv vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskCommand {
    /// Single command string executed via a shell.
    Shell(String),
    /// Explicit program and argument list executed without a shell.
    Argv(Vec<String>),
}

impl Default for TaskCommand {
    fn default() -> Self {
        Self::Shell(String::new())
    }
}

impl Serialize for TaskCommand {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Shell(cmd) => serializer.serialize_str(cmd),
            Self::Argv(argv) => argv.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for TaskCommand {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TaskCommandVisitor;

        impl<'de> Visitor<'de> for TaskCommandVisitor {
            type Value = TaskCommand;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a command string or list of argv strings")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(TaskCommand::Shell(v.to_owned()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(TaskCommand::Shell(v))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut argv = Vec::new();
                while let Some(arg) = seq.next_element::<String>()? {
                    argv.push(arg);
                }
                Ok(TaskCommand::Argv(argv))
            }
        }

        deserializer.deserialize_any(TaskCommandVisitor)
    }
}

/// Named task definition under `tasks:`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskDef {
    /// Short human description shown in task listings.
    pub desc: Option<String>,
    /// Command string or argv list executed in each selected repo.
    pub cmd: TaskCommand,
    /// Extra environment variables passed to the command.
    pub env: BTreeMap<String, String>,
    /// Optional shell wrapper (for example `sh` or `nu`).
    pub shell: Option<String>,
    /// Optional named target filter from `targets:`.
    pub target: Option<String>,
    /// Run across matching repos in parallel when true.
    pub parallel: bool,
    /// Per-task timeout override in seconds (`0` disables timeout).
    pub timeout: Option<u64>,
    /// Skip repos whose local checkout directory is absent.
    pub ignore_missing: bool,
}

/// Lifecycle hook commands under `hooks:`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HooksConfig {
    /// Commands run after a repository is cloned or initialized.
    pub post_clone: Vec<String>,
    /// Commands run after `soro sync` updates a repository.
    pub post_sync: Vec<String>,
    /// Commands run by `soro` pre-commit hook checks.
    pub pre_commit: Vec<String>,
    /// Commands run by `soro` pre-push hook checks.
    pub pre_push: Vec<String>,
}

/// Optional link to a `forkctl`-managed downstream fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkLink {
    /// Downstream fork slug (`owner/repo`).
    pub repo: String,
    /// Optional local path to the fork checkout.
    #[serde(default)]
    pub path: Option<String>,
}

fn default_pin() -> String {
    "latest".to_owned()
}

const fn default_true() -> bool {
    true
}

/// One repository entry under `repos:` in a catalog file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoEntry {
    /// Upstream repository URL or `owner/repo` slug.
    #[serde(default, alias = "url")]
    pub upstream: String,
    /// Checkout path relative to the defining catalog file or `catalog.dir`.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional logical group name.
    #[serde(default)]
    pub group: Option<String>,
    /// Tags used for `targets` and `--tags-expr` filtering.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Per-repo checkout mode override.
    #[serde(default)]
    pub checkout: Option<CheckoutMode>,
    /// Target ref or commit pin (`latest` tracks upstream continuously).
    #[serde(default = "default_pin")]
    pub pin: String,
    /// Include this entry in default `soro sync` runs (`true` by default).
    #[serde(default = "default_true")]
    pub sync: bool,
    /// Per-repo mirror overrides merged on top of `mirror:`.
    #[serde(default)]
    pub mirror: Option<MirrorOverride>,
    /// Optional companion `forkctl` fork link.
    #[serde(default)]
    pub fork: Option<ForkLink>,
}

/// Single parsed catalog manifest file before resolving `imports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogFile {
    /// Manifest schema version (must equal [`CATALOG_SCHEMA_VERSION`]).
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// Child catalog paths resolved relative to this file.
    #[serde(default)]
    pub imports: Vec<String>,
    /// Workspace defaults.
    #[serde(default)]
    pub catalog: CatalogConfig,
    /// Mirror defaults.
    #[serde(default)]
    pub mirror: MirrorConfig,
    /// Background daemon defaults.
    #[serde(default)]
    pub daemon: DaemonConfig,
    /// Named boolean target filter expressions.
    #[serde(default)]
    pub targets: BTreeMap<String, String>,
    /// Named workspace tasks.
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskDef>,
    /// Lifecycle hooks.
    #[serde(default)]
    pub hooks: HooksConfig,
    /// Repositories declared directly in this file.
    #[serde(default)]
    pub repos: BTreeMap<String, RepoEntry>,
}

const fn default_schema() -> u32 {
    CATALOG_SCHEMA_VERSION
}
