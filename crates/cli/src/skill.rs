//! Skill doc and command metadata for `soro`.

use ctl_core::{
    catalog::{CommandHints, CommandMeta, ErrorKindDoc},
    prelude::*,
};

/// Builds the skill doc for `soro skill`.
pub(crate) fn doc() -> SkillDoc {
    skill! {
        description: "Sync Git workspaces, private mirrors, tasks, hooks, and background refresh caches from a declarative catalog file and lockfile.",
        license: "MIT",
        compatibility: "Requires `soro` on PATH.",
        allowed_tools: ["Bash(soro:*)"],
        align_tables;

        section("Rules") {
            ul {
                li {
                    "Commit " code("catalog.lock") " beside " code("catalog.yaml")
                    " or " code(".config/catalog.toml") " to track fixed refs and mirror state."
                }
                li {
                    "Every long option binds " code("SORO_<LONG>")
                    " automatically, such as " code("SORO_CATALOG") " for " code("--catalog")
                    " and " code("SORO_JOBS") " for " code("--jobs") "."
                }
                li {
                    "Pass " code("--format json")
                    " (or " code("tsv") ", " code("csv") ", " code("markdown")
                    ") for structured stdout across every verb."
                }
                li {
                    "Run " code("soro sync --dry-run") " before mutating checkouts, and "
                    code("soro check --strict") " in pre-push or CI gates."
                }
            }
        }

        commands_slot;

        examples {
            "Initialize a starter catalog manifest" => "soro init --dir .",
            "List catalog repositories as JSON" => "soro list --format json",
            "Inspect checkout and lock status" => "soro status --target core",
            "Verify lockfile and worktree integrity" => "soro check --strict",
            "Preview checkout and submodule sync" => "soro sync --dry-run",
            "Run a named task in parallel" => "soro run test --parallel",
            "Run an ad-hoc command across tagged repos" => r#"soro exec --tags-expr "rust && !archived" -- git status -sb"#,
            "Render a launchd or systemd service file" => "soro daemon unit --target systemd",
        }

        topic("lockfile") {
            summary: "Deterministic catalog.lock format, summary vs full refs, and drift checks",
            aliases: ["lock"],
            keywords: ["summary", "full", "blake3", "drift"],

            ul {
                li {
                    "Default " code("lock_refs: summary")
                    " stores explicit branch tips plus counts and BLAKE3 digests for tags and releases."
                }
                li {
                    "Pass " code("soro lock --refs full")
                    " to record every matched tag and release map entry."
                }
                li {
                    "Run " code("soro lock --check")
                    " or " code("soro sync --locked")
                    " to fail when " code("catalog.lock") " is missing or out of date."
                }
            }
        }

        topic("tasks") {
            summary: "Target boolean filters, named tasks, ad-hoc exec, and lifecycle hooks",
            aliases: ["exec", "hooks"],
            keywords: ["target", "tags-expr", "parallel", "timeout"],

            table(code) {
                head { "Variable", "Meaning" }
                row { "SORO_REPO_KEY", "Catalog key of the current repository" }
                row { "SORO_REPO_PATH", "Checkout path relative to the catalog root" }
                row { "SORO_CATALOG_ROOT", "Absolute path to the root catalog directory" }
            }
            p {
                "Filter repos with " code("--target <name>") ", "
                code(r#"--tags-expr "tag1 && !tag2""#) ", or repeated "
                code("--repo <key>") " flags."
            }
        }

        topic("daemon") {
            summary: "Background unixd socket server, warm cache, and launchd/systemd units",
            aliases: ["service"],
            keywords: ["unixd", "socket", "launchd", "systemd"],

            ul {
                li {
                    "Run " code("soro daemon start")
                    " to serve framed RPC requests over a private " code("0600") " Unix socket."
                }
                li {
                    "Run " code("soro daemon status") " and " code("soro daemon stop")
                    " to inspect or drain the running instance."
                }
                li {
                    "Run " code("soro daemon install") " or "
                    code("soro daemon unit --target systemd|launchd")
                    " to manage host socket activation."
                }
            }
        }
    }
}

/// Returns per-command catalog metadata, safety hints, and error kinds for
/// `soro`.
pub(crate) fn command_meta() -> Vec<CommandMeta> {
    let usage = ErrorKindDoc::new(
        "usage",
        2,
        "Invalid CLI flags, target expression, or manifest",
    );
    let runtime = ErrorKindDoc::new(
        "runtime",
        1,
        "Sync, checkout, task, check, or daemon failure",
    );

    vec![
        CommandMeta::new(["init"])
            .hints(CommandHints::new().idempotent())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["list"])
            .hints(CommandHints::new().read_only().idempotent())
            .error(usage.clone())
            .error(runtime.clone())
            .as_resource(),
        CommandMeta::new(["tree"])
            .hints(CommandHints::new().read_only().idempotent())
            .error(usage.clone())
            .error(runtime.clone())
            .as_resource(),
        CommandMeta::new(["status"])
            .hints(CommandHints::new().read_only().idempotent())
            .error(usage.clone())
            .error(runtime.clone())
            .as_resource(),
        CommandMeta::new(["lock"])
            .hints(CommandHints::new().idempotent())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["sync"])
            .hints(CommandHints::new().idempotent().open_world())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["check"])
            .hints(CommandHints::new().read_only().idempotent())
            .error(usage.clone())
            .error(runtime.clone())
            .as_resource(),
        CommandMeta::new(["run"])
            .hints(CommandHints::new().open_world())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["exec"])
            .hints(CommandHints::new().open_world())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["daemon", "start"])
            .hints(CommandHints::new())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["daemon", "stop"])
            .hints(CommandHints::new().idempotent())
            .error(runtime.clone()),
        CommandMeta::new(["daemon", "status"])
            .hints(CommandHints::new().read_only().idempotent())
            .error(runtime.clone())
            .as_resource(),
        CommandMeta::new(["daemon", "install"])
            .hints(CommandHints::new().idempotent())
            .error(usage.clone())
            .error(runtime.clone()),
        CommandMeta::new(["daemon", "uninstall"])
            .hints(CommandHints::new().destructive().idempotent())
            .error(runtime.clone()),
        CommandMeta::new(["daemon", "unit"])
            .hints(CommandHints::new().read_only().idempotent())
            .error(usage)
            .error(runtime)
            .as_resource(),
    ]
}
