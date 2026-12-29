# Research: Prior Art and Crate Survey for `soro`

## Prior Art

### Workspace Runners

- [mani][mani]: Runs three-level `import` trees, `projects`, `tags`, `targets`, `tasks`, and `exec`.
  It has no lockfile, submodule mode, mirror sync, hooks, or JSON output.
- [mr][myrepos]: Chains `.mrconfig` shell hooks across repos.
  It uses plain shell text with no schema, lockfile, or forge calls.
- [meta][meta-repo] and [gita][gita]: Run status and batch shell commands locally.
  They do not create mirrors, archive force-pushed refs, or copy releases.

### Mirror Sync Patterns

Three field-tested rules guide `soro`:

1. Push refs safely without losing mirror history.
   Archive force-pushed tips under `diverged/<ref>/<stamp>`.
2. Store each GitHub repo's fixed `repo_id`.
   Follow renames automatically, and pause deleted upstreams while keeping the mirror.
3. Set up new private mirrors before the first push.
   Create the private repo, disable Actions, set `mirror=true`, and check rulesets.

## Crate Survey

| Area | Chosen Crate | Rejected Crates and Why |
|:--|:--|:--|
| Config files | [ctl-input][ctl-core] `0.9.0-rc.26` | Raw YAML crates lack spans; `ctl-input` reads YAML, TOML, JSON, and JSON with comments (`jsonc`). |
| Pure-Rust Git | [ctl-git][ctl-core] `0.9.0-rc.26` + [gix][gix] | `git2` links C libs; `ctl-git` already ships `gix` helpers and HTTP push with ref leases. |
| Forge APIs | [ctl-forge][ctl-core] `0.9.0-rc.26` | `octocrab` is heavy; `ctl-forge` has feature-gated GitHub REST and typed `cynic` GraphQL. |
| Struct derives | [bok][bok] `0.0.5` | `bon`, `typed-builder`, `strum`, `getset` pull `syn 2` or `darling` and fail `cargo-deny`. |
| Library errors | [thiserror][thiserror] `2.x` | `snafu` pulls `syn 2`; `anyhow` loses typed matches in libraries. |
| CLI and errors | [ctl-core][ctl-core] `0.9.0-rc.26` | `miette`, `ariadne`, `color-eyre` pull `syn 2` or extra color stacks. |
| Daemon | [unixd][unixd] `0.1.0-rc.3` | Hand-rolled sockets race; `unixd` has `flock`, `0700`/`0600` sockets, `peer_cred`, and cache. |
| Ref globs | [globset][globset] | Hand-written globs miss edge cases; `globset` matches GitHub Actions patterns fast. |
| Async runtime | [tokio][tokio] (isolated) | `ctl-forge` and `unixd` already run on `tokio`. |
| Test mocks | [wiremock][wiremock] + [ctl-fixture][ctl-core] + [insta][insta] + [rstest][rstest] | Hand-rolled `TcpListener` parsers and raw `fs::write` setup are brittle. |

## Concurrency Model

Syncing twenty repos spends over 95 percent of wall time waiting on the network.
Serial checks pay one round trip per repo while CPU cores sit idle.

Even on a two-core host, six to eight parallel probes cut a twenty-repo check to three round trips.
`soro` splits work into two pools:

- **Network pool:** `clamp(cores * 2, 6, 16)` with a per-host cap (default `6`) for forge rate limits.
- **Local pool:** `available_parallelism()` (`max(1, cores - 1)` in daemon mode) for pack work, checkouts, and tasks.

## Pure-Rust Git Scope

`gix` and `ctl-git` handle ref probes, pack fetch, ancestry checks, and HTTP push with ref leases.
Local worktree checkouts and `.gitmodules` sync run in Rust with safe atomic writes.

HTTPS with `ctl-forge` tokens is the fast default and pools HTTP/2 connections.
SSH-only remotes (`git@host:...`) stay behind an explicit opt-in transport adapter.

[bok]: https://github.com/victor-software-house/bok
[ctl-core]: https://github.com/victor-software-house/ctl-core
[gita]: https://github.com/nosarthur/gita
[gix]: https://github.com/GitoxideLabs/gitoxide
[globset]: https://github.com/BurntSushi/ripgrep
[insta]: https://github.com/mitsuhiko/insta
[mani]: https://github.com/alajmo/mani
[meta-repo]: https://github.com/mateodelnorte/meta
[myrepos]: https://myrepos.branchable.com/
[rstest]: https://github.com/la10736/rstest
[thiserror]: https://github.com/dtolnay/thiserror
[tokio]: https://github.com/tokio-rs/tokio
[unixd]: https://github.com/victor-software-house/unixd
[wiremock]: https://github.com/LukeMathWalker/wiremock-rs
