# `cli-surface-and-diagnostics` Specification

## Purpose

Specify the `soro` CLI verbs, `SORO_*` env bindings, structured diagnostics, output formats, and bundled guides.

## Requirements

### Requirement: Full CLI verbs and env bindings

The `soro` binary MUST use `ctl-core` with `#[command(env_prefix = "SORO")]` so every long flag binds `SORO_<LONG>`.
It MUST provide `init`, `list`, `tree`, `status`, `lock`, `sync`, `check`, `run`, `exec`, `daemon`, `skill`, `describe`, and `completion`, with `pretty`, `json`, `tsv`, `csv`, and `markdown` outputs.

#### Scenario: Emit JSON output on stdout

- **WHEN** a caller runs `soro list --format json` or `soro status --format json`
- **THEN** `soro` writes ANSI-free JSON to stdout and writes any errors to stderr in `ErrorBody` JSON form

### Requirement: Rich declarative errors

All user-facing CLI errors MUST derive `#[derive(ctl_core::Diagnostic)]` with `title`, `note`, and `help` blocks using inline `#(expr)` splicing and `soro.<domain>.<reason>` codes.
Plain terminal and JSON error renders MUST be locked with `rstest` and `insta` snapshots.

#### Scenario: Show source span on bad manifest

- **WHEN** `catalog.yaml` has an unknown key or bad glob
- **THEN** `soro` prints an underlined source snippet via `annotate-snippets` in pretty mode and a matching `ErrorBody` in JSON mode

### Requirement: Embedded `skill` and `describe` guides

`soro` MUST define its guide in `crates/cli/src/skill.rs` using `ctl-core` `skill!`, `topic!`, `doc!`, and `text!` macros with no committed raw Markdown skill files.
`soro skill --stub` MUST print the archive stub packed at `share/skills/soro/SKILL.md`.

#### Scenario: Print progressive skill tiers and command list

- **WHEN** an agent runs `soro skill`, `soro skill sync`, `soro skill --stub`, or `soro describe`
- **THEN** `soro` outputs structured guidance matching the live flags and env vars

### Requirement: Signed multi-platform packs and OIDC publishing

`soro` MUST ship `darwin-arm64`, `linux-x64-musl` (with `mimalloc`), and `linux-arm64-musl` (with `mimalloc`) packs signed via `packslip`, bundling the binary, completions, `share/usage/soro.kdl`, and `share/skills/soro/SKILL.md`.
All six crates MUST publish to crates.io via `verctl` OIDC publishing after one local `0.0.0` bootstrap.

#### Scenario: Archive bundles binary, usage spec, and skill stub

- **WHEN** `verctl` builds a `soro` release pack
- **THEN** the archive ships `bin/soro`, `share/usage/soro.kdl`, and `share/skills/soro/SKILL.md`, signed by `packslip.sigstore.json`
