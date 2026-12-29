# `soro`

Sync Git workspaces, mirrors, and tasks from one file.

`soro` runs a catalog of Git repos from one file (`catalog.yaml`, `catalog.toml`, `catalog.json`, or `catalog.jsonc`, also checked under `.config/`).
It writes a deterministic `catalog.lock` beside that file.
`soro` replaces workspace runners and mirror scripts in one pure-Rust tool and SDK.

## Features

- **Catalog files and imports:** Merge root, workspace, and group catalogs with cycle checks and local paths.
- **Four checkout modes:** Keep repos as `clone`, `submodule` (syncing `.gitmodules`), `bare`, or `remote`.
- **Fast mirror sync:** Batch GitHub GraphQL probes and track renames by repo ID.
  Push refs with leases, archive force-pushed refs, set up private mirrors, and copy releases.
- **Tasks, hooks, and checks:** Run named tasks and commands by tag filter.
  Run hooks, check drift, and report [forkctl][forkctl] lag.
- **Background refresh daemon:** Keep fresh state in a [unixd][unixd] daemon that uses no idle CPU.
- **Structured CLI:** Print `pretty`, `json`, `tsv`, `csv`, and `markdown` output with clear errors, `soro skill`, and `soro describe`.

## Workspace Crates

| Crate | Path | Role |
|:--|:--|:--|
| `soro-core` | `crates/core` | Pure manifest, `import` graph, lockfile, globs, and sync planner |
| `soro-git` | `crates/git` | Pure-Rust Git probes, pack fetch, HTTP push, and checkouts |
| `soro-forge` | `crates/forge` | Batched GraphQL probes, repo ID tracking, mirror setup, and releases |
| `soro-daemon` | `crates/daemon` | Per-user `unixd` daemon, private socket server, and service units |
| `soro-sdk` | `crates/sdk` | Public facade, parallel runner, tasks, hooks, and `forkctl` link |
| `soro` | `crates/cli` | CLI binary, error rendering, `skill`, `describe`, and `packslip` pack |

## License

MIT.
See [LICENSE](LICENSE).

[forkctl]: https://github.com/victor-software-house/forkctl
[unixd]: https://github.com/victor-software-house/unixd
