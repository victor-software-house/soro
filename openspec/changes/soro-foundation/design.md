# Design: `soro` Architecture

## Overview

`soro` manages a **catalog** of Git repos from one file (`catalog.yaml`, `catalog.toml`, `catalog.json`, or `catalog.jsonc`, also checked under `.config/catalog.*`) paired with a fixed `catalog.lock`.
It replaces [mani][mani] and custom mirror scripts while working beside [forkctl][forkctl].

## Workspace Crate Graph

The workspace places each crate under `crates/<role>/` with a `soro-<role>` name, and `crates/cli/` builds the `soro` binary.

```text
soro (crates/cli)
  └── soro-sdk (crates/sdk, facade + runner + tasks + hooks + forkctl)
        ├── soro-core (crates/core, pure model, lockfile, planner)
        ├── soro-git (crates/git, gix + ctl-git HTTP push + checkouts)
        ├── soro-forge (crates/forge, ctl-forge GraphQL/REST + releases)
        └── soro-daemon (crates/daemon, unixd bg daemon + socket server)
```

### Dependency Walls (`cargo-deny` `wrappers`)

- `soro-core` stays free of `tokio`, `reqwest`, `gix`, `ctl-forge`, and `unixd`.
- `gix` and `ctl-git` live only in `soro-git`.
- `ctl-forge` and `reqwest` live only in `soro-forge` (and `soro-git` via `ctl-git`).
- `unixd-*` crates live only in `soro-daemon`.
- `tokio` stays inside `soro-forge`, `soro-daemon`, and `soro-sdk` opt-in async features.
- `soro-sdk` keeps `default = ["core"]` and exposes `git`, `forge`, `daemon`, `tasks`, `forkctl`, and `full` features.

## Core Model (`soro-core`)

### Manifest Schema

A catalog file sets:

- `schema: 1`
- `imports`: ordered child catalog paths resolved from the importing file, with cycle checks and unique keys.
- `catalog`: defaults for `dir`, `checkout` (`clone | submodule | bare | remote`), `concurrency`, `timeouts` (`http`, `transfer`), `lock_refs` (`summary | full`), and `sync_gitignore`.
- `mirror`: `org`, `name_pattern` (`{name}`, `{repo}`, `{owner}`, `{group}`, `{catalog}`), `visibility`, `actions` (`disabled | enabled | inherit`), `custom_properties`, `branches` globs (default `["$default"]`), `tags` globs, `releases` (`enabled`, `limit`, `assets`, `max_asset_bytes`), and `policy` (`on_diverged_branch`, `on_deleted_ref`, `on_moved_tag`, `on_upstream_deleted`).
- `daemon`: `refresh_secs`, `idle_secs`, and `max_frame_bytes`.
- `targets`: named boolean `tags_expr` filters (`&&`, `||`, `!`, parentheses) over tags, groups, and paths.
- `tasks`: named commands with `desc`, `cmd`, `env`, `shell`, `target`, `parallel`, `timeout`, and `ignore_missing`.
- `hooks`: commands for `post_clone`, `post_sync`, `pre_commit`, and `pre_push`.
- `repos`: sorted map (`BTreeMap`) of entries with `upstream`, `url`, `path`, `group`, `tags`, `checkout`, `pin` (`latest` default), `sync` (`true` default), `mirror` overrides, and optional `fork` link (`repo`, `path`).

Static defaults and error metadata live in TOML files under `crates/core/src/assets/` loaded with `#[derive(bok::Defaults)]`.
All builders, overlays, getters, and string enums use [bok][bok] `0.0.5` without twin structs or field-by-field copies.

### Lockfile Schema (`catalog.lock`)

Written deterministically with `BTreeMap` and `schema = 1`:

- `repo_id` (fixed forge numeric ID) and resolved `upstream` URL.
- `default_branch` and `checkout_rev` (40-hex commit hash for `clone` and `submodule`).
- `branches`: explicit `BTreeMap<String, String>` of tracked branch tips.
- `tags`: in `summary` mode (default), `{ count, digest }` (BLAKE3 over sorted `name=sha` lines); in `full` mode, a full map.
- `releases`: in `summary` mode (default), `{ count, latest_tag, digest }`; in `full` mode, tag-keyed asset summaries.
- `provisioned`: `{ mirror_repo, custom_properties_hash, actions_disabled }` so ready mirrors skip write calls unless `--reconcile` runs.
- `status`: `active | upstream-deleted | diverged`.

### Sync Planner (Pure State Machine)

Pure functions in `soro-core::plan` compare manifest policy, lockfile state, upstream refs, and mirror refs to emit typed `SyncPlan` actions:

- `FastForward { ref_name, old_oid, new_oid }`
- `CreateRef { ref_name, new_oid }`
- `ArchiveDiverged { ref_name, archive_ref, upstream_oid, mirror_oid }`
- `ForceUpdate { ref_name, old_oid, new_oid }`
- `PruneRef { ref_name, old_oid }`
- `PreserveDeleted { ref_name, mirror_oid }`
- `FollowRename { repo_id, old_url, new_url }`
- `PauseDeletedUpstream { repo_id, url }`
- `ProvisionMirror { missing_repo, patch_properties, disable_actions }`
- `SyncRelease { tag, missing_assets }`

Exhaustive `match` over policy enums drives every step with no `if`/`else if` ladders.

## Sync Pipeline (`soro-git` + `soro-forge` + `soro-sdk`)

1. **Probe:** Batch GitHub repos in chunked GraphQL queries via [ctl-forge][ctl-forge] `cynic`.
   Use parallel HTTP `info/refs` via [ctl-git][ctl-git] for non-GitHub hosts.
2. **Plan:** Run `soro-core::plan` in memory.
   Unchanged repos skip fetch, push, and write calls.
3. **Provision:** Create missing private mirrors, disable Actions before the first push, apply `custom_properties`, and check rulesets.
4. **Transfer:** Fetch missing packs via `gix`, check ancestry, and push refs with `ctl-git::push` ref leases.
   Copy missing releases and assets in parallel under the network semaphore.
5. **Checkout:** Update `clone`, `submodule` (syncing `.gitmodules` and gitlinks), `bare`, or `remote` checkouts, then write `catalog.lock` atomically.

## Tasks, Hooks, Checks, and `forkctl` (`soro-sdk`)

- **Child launcher:** One launcher passes explicit argv, working dir, env, process group, deadline, and structured error capture.
- **Checks:** Pure checks return typed `CatalogFinding` values converted once through a shared context.
  They cover manifest validity, lock drift, `.gitmodules` parity, dirty trees, mirror setup, and pre-push freshness.
- **`forkctl` link:** When an entry sets `fork:` and feature `forkctl` is on, `soro status` and `soro check` call `forkctl --format json` to report how far the fork lags its mirror.

## Background Daemon (`soro-daemon`)

Built on [unixd][unixd] `0.1.0-rc.3`:

- `flock` instance lock with inode check and stale-socket guard.
- Private `0600` Unix socket inside a verified `0700` dir with `peer_cred` euid checks.
- Length-framed messages over the local socket with strict byte caps and phase deadlines.
- Zero idle CPU ticks; refresh timers run only for registered catalogs and drain under a hard grace limit on stop.
- Service files for macOS `launchd` and Linux `systemd` with start-burst limits and log paths.

## CLI and Errors (`soro`)

Built on [ctl-core][ctl-core] `0.9.0-rc.26` with `#[command(env_prefix = "SORO")]`:

- Verbs: `init`, `list`, `tree`, `status`, `lock`, `sync`, `check`, `run`, `exec`, `daemon {start,stop,status,install,uninstall}`, `skill`, `describe`, `completion`.
- Errors derive `#[derive(ctl_core::Diagnostic)]` with `title`, `note`, `help`, and inline `#(expr)` splicing.
- Guides use `skill!`, `topic!`, `doc!`, and `text!` macros and export `share/skills/soro/SKILL.md` in signed [packslip][packslip] packs.

## Configurable Limits

Every limit has a tested default, a config override, and a disable path where safe:

| Limit | Default | Override | Disable |
|:--|:--|:--|:--|
| Network concurrency | `clamp(cores * 2, 6, 16)` | `catalog.concurrency.network`, `--jobs`, `SORO_JOBS` | n/a (`>= 1`) |
| Per-host concurrency | `6` | `catalog.concurrency.per_host` | `0` (uncapped) |
| Local concurrency | `available_parallelism()` | `catalog.concurrency.local` | n/a (`>= 1`) |
| HTTP connect and idle-read timeout | `30s` | `catalog.timeouts.http` | `0` (none) |
| Pack and release total transfer timeout | `0` (none; stalls use `catalog.timeouts.http`) | `catalog.timeouts.transfer` | `0` (none) |
| Task/hook timeout | `300s` | `tasks.<name>.timeout`, `--timeout` | `0` (none) |
| Release asset size cap | `2 GiB` | `mirror.releases.max_asset_bytes` | `0` (uncapped) |
| Daemon refresh interval | `300s` | `daemon.refresh_secs` | `0` (on-demand only) |
| Daemon idle timeout | `900s` | `daemon.idle_secs` | `0` (stay resident) |
| Daemon frame size cap | `16 MiB` | `daemon.max_frame_bytes` | n/a (safety floor) |

[bok]: https://github.com/victor-software-house/bok
[ctl-core]: https://github.com/victor-software-house/ctl-core
[ctl-git]: https://github.com/victor-software-house/ctl-core
[ctl-forge]: https://github.com/victor-software-house/ctl-core
[forkctl]: https://github.com/victor-software-house/forkctl
[mani]: https://github.com/alajmo/mani
[packslip]: https://github.com/victor-software-house/packslip
[unixd]: https://github.com/victor-software-house/unixd
