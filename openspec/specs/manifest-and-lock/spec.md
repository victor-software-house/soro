# manifest-and-lock Specification

## Purpose

Specify multi-format catalog loading, pattern matching, deterministic `catalog.lock` output, and the pure sync planner.

## Requirements

### Requirement: Multi-format catalog loading

`soro-core` MUST find `catalog.{yaml,yml,toml,json,jsonc}` and `.config/catalog.*` by walking up from the current dir.
It MUST parse files via `ctl-input` with strict unknown-field checks and line spans.

#### Scenario: Load a catalog in any format

- **WHEN** a user runs `soro` inside a dir with `.config/catalog.toml` or `catalog.yaml`
- **THEN** `soro-core` loads the nearest file and reports exact file and line spans on bad keys

### Requirement: Recursive import graphs

A catalog MAY list child files under `imports` resolved from the file that lists them.
`soro-core` MUST catch import cycles, reject repeated repo keys, and resolve each repo path from its own file.

#### Scenario: Three-level import tree

- **WHEN** a root file imports workspace files that each import group files
- **THEN** each repo path resolves from its group file, and a cycle or repeated key fails cleanly

### Requirement: Mirror name patterns and ref globs

Mirror names MUST support templates with `{name}`, `{repo}`, `{owner}`, `{group}`, and `{catalog}`.
Branch, tag, and asset filters MUST use `globset` globs, with `$default` matching the upstream default branch.

#### Scenario: Expand pattern and match branches

- **WHEN** a catalog sets `name_pattern: "hub.{name}"` and `branches: ["$default", "release/**"]`
- **THEN** the mirror name replaces `{name}` with the key and matches only the default branch and `release/**`

### Requirement: Target filter expressions

Named `targets` and `--tags-expr` MUST parse `&&`, `||`, `!`, and parentheses over tags, groups, and paths.

#### Scenario: Filter repos with a boolean rule

- **WHEN** a user passes `--tags-expr "(kernel || packages) && !archived"`
- **THEN** only repos matching `kernel` or `packages` without `archived` are picked in key order

### Requirement: Fixed `catalog.lock` layout

`catalog.lock` MUST write sorted `BTreeMap` entries with `schema`, `repo_id`, `upstream`, `default_branch`, `checkout_rev`, `branches`, `provisioned`, and `status`.
`tags` MUST default to `{ count, digest }` and `releases` MUST default to `{ count, latest_tag, digest }`, with opt-in `full` maps for both.

#### Scenario: Summary mode versus full mode

- **WHEN** a catalog uses default `lock_refs: summary`
- **THEN** `catalog.lock` writes branch hashes plus BLAKE3 digests for tags and releases, while `full` writes every tag hash

### Requirement: Pure sync planner

`soro-core::plan` MUST build typed `SyncPlan` steps from manifest rules, lock state, and live refs without I/O.
Default rules MUST archive diverged branches and moved tags under `diverged/<ref>/<stamp>` once per commit hash and keep deleted refs.

#### Scenario: Force-push with archive rule

- **WHEN** a mirror tip is not an ancestor of upstream, `on_diverged_branch` is `archive`, and no `diverged/<branch>/*` ref already points to the upstream tip
- **THEN** the planner keeps the mirror branch intact and emits one `ArchiveDiverged` action for `diverged/<branch>/<stamp>`

#### Scenario: Already archived divergence is skipped

- **WHEN** a mirror tip is diverged from upstream and a `diverged/<branch>/*` ref already points to that same upstream tip
- **THEN** the planner emits no duplicate `ArchiveDiverged` action on later sync runs
