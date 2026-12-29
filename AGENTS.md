# `soro` Contributor Guide

Sync Git workspaces, mirrors, and tasks from one file.

## Checks and Builds

- Run `mise run verify:static`, `mise run lint:patterns`, and `mise run check:structure` locally before pushing.
- Full workspace builds, Clippy, tests, coverage, docs, and feature-matrix checks run in GitHub Actions CI.
- Keep `mise.toml`, `Cargo.toml`, and rendered template files managed through Copier updates rather than hand edits.

## Architecture Rules

- Keep `soro-core` free of `tokio`, `reqwest`, `gix`, `ctl-forge`, and `unixd`.
- Enforce crate boundaries with `cargo-deny` `wrappers` bans in `.copier-answers.yml`.
- Use [bok][bok] for builders, `With` updates, getters, partial overlays, string enums, and compile-time defaults.
- Avoid twin structs, manual field projections, early-return ladders, and long `if`/`else if` chains.
- Derive library errors with `thiserror` and CLI diagnostics with `ctl-core` `Diagnostic`.
- Lock user-facing outputs and diagnostics with `rstest` cases, `ctl-fixture` trees, and `insta` snapshots.
- Keep synthetic names (`acme/demo`, `alice`) in all tests and fixtures.

## OpenSpec and Releases

- Plan every feature in `openspec/changes/<name>/` and validate with `mise run specs` and `mise run specs:budget`.
- Keep all six workspace crates on one shared version managed by [verctl][verctl] changesets.

[bok]: https://github.com/victor-software-house/bok
[verctl]: https://github.com/victor-software-house/verctl
