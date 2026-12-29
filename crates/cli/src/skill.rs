//! Skill doc and command metadata for `soro`.

use ctl_core::{catalog::CommandMeta, prelude::*};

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
                    " automatically, such as " code("SORO_CATALOG") " for " code("--catalog") "."
                }
                li {
                    "Pass " code("--format json") " for machine-readable stdout across every verb."
                }
            }
        }

        commands_slot;

        examples {
            "Print zsh shell completions" => "soro completion zsh",
            "Inspect the machine-readable command catalog" => "soro describe",
        }
    }
}

/// Returns per-command catalog metadata and safety hints for `soro`.
pub(crate) const fn command_meta() -> Vec<CommandMeta> {
    Vec::new()
}
