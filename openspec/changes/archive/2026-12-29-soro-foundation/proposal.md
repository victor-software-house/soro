# Proposal: `soro` Catalog, Mirror Sync, and Daemon

## Motivation

Managing many Git repos splits across separate tools and scripts today.
Workspaces use [mani][mani], which has no lockfile, JSON output, submodule mode, hooks, or mirror sync.

Private mirrors use shell scripts that run one by one and drift across repos.
Downstream forks use [forkctl][forkctl], which owns one patch stack and should stay focused on one repo.

`soro` brings catalogs, pure-Rust mirror sync, tasks, hooks, and a background daemon into one fast Rust tool and SDK.

## Changes

- Set up six crates under `crates/`: `soro-core`, `soro-git`, `soro-forge`, `soro-daemon`, `soro-sdk`, and `soro`.
- Parse `catalog.{yaml,toml,json,jsonc}` and `.config/catalog.*` with `import` trees and a fixed `catalog.lock`.
- Add pure-Rust Git sync and checkouts (`clone`, `submodule`, `bare`, `remote`) over [ctl-git][ctl-git] and [gix][gix].
- Add typed forge probes, private mirror setup, rename tracking by repo ID, and release copy over [ctl-forge][ctl-forge].
- Add a two-pool runner, tasks (`run` and `exec`), hooks, checks, and optional [forkctl][forkctl] links in `soro-sdk`.
- Add a per-user daemon in `soro-daemon` built on [unixd][unixd].
- Build the `soro` CLI on [ctl-core][ctl-core] with rich errors, `skill`, `describe`, and signed [packslip][packslip] packs.

## Capabilities

### New Capabilities

- `manifest-and-lock`: Multi-format catalog loading, `import` graphs, name patterns, target filters, `catalog.lock`, and sync plans.
- `checkout-and-submodules`: Pure-Rust Git probes, pack fetch, safe HTTP push, and `clone`, `submodule`, `bare`, and `remote` checkouts.
- `mirror-sync-and-forge`: Batched GraphQL probes, repo ID rename and delete tracking, private mirror setup, and release sync.
- `tasks-hooks-and-forkctl`: Two-pool scheduling, tag filters, `run` and `exec` tasks, hooks, typed checks, and optional `forkctl` lag.
- `background-daemon`: Per-user `unixd` daemon with `flock`, `0700`/`0600` private Unix sockets, capped frames, and warm cache reads.
- `cli-surface-and-diagnostics`: CLI verbs, `SORO_*` env vars, rich errors, `skill` and `describe`, completions, and `packslip` packs.

## Impact

- Ships all six crates at `0.0.0` via [verctl][verctl] with crates.io OIDC publishing and signed archives.
- Replaces [mani][mani] files and ad-hoc mirror scripts with one typed, locked tool.
- Keeps strict crate walls with `cargo-deny` `wrappers` bans and opt-in Cargo features.

[ctl-core]: https://github.com/victor-software-house/ctl-core
[ctl-git]: https://github.com/victor-software-house/ctl-core
[ctl-forge]: https://github.com/victor-software-house/ctl-core
[forkctl]: https://github.com/victor-software-house/forkctl
[gix]: https://github.com/GitoxideLabs/gitoxide
[mani]: https://github.com/alajmo/mani
[packslip]: https://github.com/victor-software-house/packslip
[unixd]: https://github.com/victor-software-house/unixd
[verctl]: https://github.com/victor-software-house/verctl
