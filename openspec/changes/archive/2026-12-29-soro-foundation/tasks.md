# Tasks: `soro` Foundation Delivery

## Phase 0: Workspace, Release Config, and Specs

- [x] 0.1 Land foundation specs, research, and design in the first pull request.
  Verify: `mise run verify:static`, `openspec validate --all --strict`, and CI `Verify` plus `Template` pass.
  Evidence (2026-12-29 UTC): merged via [PR 1][soro#1] at [fda865d][commit-fda865d].
  [CI][run-52466468269], [PR verify][run-52466290163], and [Template][run-52466290174] passed with zero open review threads.
- [x] 0.2 Scaffold all six crates (`soro-core`, `soro-git`, `soro-forge`, `soro-daemon`, `soro-sdk`, `soro`) with `cargo-deny` `wrappers` bans and feature sets.
  Verify: `mise run verify:static`, `mise run lint:patterns`, and CI `verify:features` pass across every crate.
  Evidence (2026-12-29 UTC): merged via [PR 2][soro#2] at [016a48b][commit-016a48b].
  [CI][run-52470051101], [PR verify][run-52469409316] (`verify:features` and `verify:coverage`), and [Template][run-52469409292] passed cleanly.

## Phase 1: `soro-core` (Manifest, Lockfile, and Planner)

- [x] 1.1 Add multi-format catalog loading via [ctl-input][ctl-core], `import` graph resolution, and [bok][bok] `Defaults`.
  Verify: `rstest`, `ctl-fixture`, and `insta` tests cover YAML, TOML, JSON, JSON with comments, three-level imports, cycles, and duplicate keys.
  Evidence (2026-12-29 UTC): [PR 3][soro#3] at [a690cb6][commit-a690cb6]; [CI][run-52477188359] and [PR verify][run-52476590265] passed.
- [x] 1.2 Add mirror name templates, `tags_expr` boolean filter parsing, and `globset` branch, tag, and asset matchers.
  Verify: `rstest` cases prove variable substitution, boolean precedence, and glob rules.
  Evidence (2026-12-29 UTC): merged via [PR 3][soro#3] at [a690cb6][commit-a690cb6] with [patterns.rs][core-patterns-test] passing under [CI][run-52477188359].
- [x] 1.3 Add fixed `catalog.lock` output (`summary` and `full` modes) and the pure sync planner.
  Verify: `insta` snapshots lock every `SyncPlan` case: fast-forward, archive diverged, deleted ref, moved tag, rename follow, and deleted upstream.
  Evidence (2026-12-29 UTC): merged via [PR 3][soro#3] at [a690cb6][commit-a690cb6] with six reviewed `insta` snapshots in [lock_and_plan.rs][core-plan-test] verified by [CI][run-52477188359].

## Phase 2: `soro-git` and `soro-forge`

- [x] 2.1 Add pure-Rust HTTP `info/refs`, `gix` pack fetch, ancestry checks, and `ctl-git::push` ref-lease pushes in `soro-git`.
  Verify: Local `wiremock` and bare-repo tests prove fast-forward, divergence archiving, and lease conflicts.
  Evidence (2026-12-29 UTC): merged via [PR 4][soro#4] ([02da4ed][commit-02da4ed]).
  [Merge CI][run-52491662351] and [PR CI][run-52490848259] passed `soro-git` tests.
- [x] 2.2 Add `clone`, `submodule` (with `.gitmodules` sync), `bare`, and `remote` checkouts in `soro-git`.
  Verify: Tests check fresh checkouts, submodule gitlinks, and keeping dirty trees safe.
  Evidence (2026-12-29 UTC): merged via [PR 4][soro#4] ([02da4ed][commit-02da4ed]) and [PR 10][soro#10] ([70fa0ad][commit-70fa0ad]).
  [Merge CI][run-52491662351] and [PR 10 CI][run-52516087716] passed.
- [x] 2.3 Add batched GitHub GraphQL probes, `repo_id` rename and delete handling, mirror setup (`mirror=true`, Actions off, ruleset check), and release copy in `soro-forge`.
  Verify: `wiremock` suites with synthetic `acme/demo` data check no-op probes, mirror setup, renames, deletions, and asset sync.
  Evidence (2026-12-29 UTC): merged via [PR 4][soro#4] ([02da4ed][commit-02da4ed]); [Merge CI][run-52491662351] passed `soro-forge` suites.

## Phase 3: `soro-sdk` (Runner, Tasks, Hooks, Checks, `forkctl`)

- [x] 3.1 Add the two-pool parallel runner (network pool, per-host cap, local pool) and atomic `lock` and `sync` flows.
  Verify: Tests check bounded concurrency, stable lock output, and zero writes on no-op sync.
  Evidence (2026-12-29 UTC): [PR 6][soro#6] ([35ab528][commit-35ab528]), [PR 10][soro#10] ([70fa0ad][commit-70fa0ad]); [CI][run-52506478505] and [PR 10 CI][run-52516087716] passed.
- [x] 3.2 Add `run` and `exec` task fan-out, hooks (`post_clone`, `post_sync`, `pre_commit`, `pre_push`), and one child launcher.
  Verify: Hermetic tests check argv and env isolation, process-group timeouts, error capture, and `ignore_missing`.
  Evidence (2026-12-29 UTC): merged via [PR 6][soro#6] at [35ab528][commit-35ab528] and [PR 10][soro#10] at [70fa0ad][commit-70fa0ad] adding bounded truncation flags.
  [Stack CI][run-52506478505] and [PR 10 CI][run-52516087716] passed.
- [x] 3.3 Add typed `CatalogFinding` checks and optional `forkctl` JSON lag checks.
  Verify: `rstest` and `insta` snapshots check every finding and `forkctl` lag report.
  Evidence (2026-12-29 UTC): merged via [PR 6][soro#6] at [35ab528][commit-35ab528] and [PR 10][soro#10] at [70fa0ad][commit-70fa0ad] surfacing live probe failures.
  [Stack CI][run-52506478505] and [PR 10 CI][run-52516087716] passed.

## Phase 4: `soro-daemon` (`unixd` Service)

- [x] 4.1 Add `soro-daemon` over [unixd][unixd] with `flock`, `0700`/`0600` private socket plus `peer_cred`, capped frames, and warm refresh cache.
  Verify: Tests prove single-instance locks, peer checks, frame caps, graceful drain, and zero idle CPU ticks.
  Evidence (2026-12-29 UTC): merged via [PR 7][soro#7] at [2d51b17][commit-2d51b17].
  [Stack CI][run-52506478505] passed all `soro-daemon` integration tests.
- [x] 4.2 Add `launchd` and `systemd` unit rendering and `daemon` control verbs (`start`, `stop`, `status`, `install`, `uninstall`).
  Verify: `insta` snapshots lock rendered plist and systemd unit files with burst limits and log paths.
  Evidence (2026-12-29 UTC): merged via [PR 7][soro#7] at [2d51b17][commit-2d51b17] with reviewed `insta` unit snapshots verified in [Stack CI][run-52506478505].

## Phase 5: `soro` CLI, Errors, Skills, and `0.0.0` Release

- [x] 5.1 Add all CLI commands on [ctl-core][ctl-core] with `SORO_*` env bindings, `#[derive(ctl_core::Diagnostic)]` errors, and `skill!` plus `describe` guides.
  Verify: End-to-end `insta` snapshots lock `pretty`, `json`, `tsv`, `markdown`, error output, `skill --stub`, and `describe`.
  Evidence (2026-12-29 UTC): merged via [PR 9][soro#9] at [ef9a83a][commit-ef9a83a].
  [Stack CI][run-52506478505] and [PR 9 CI][run-52505691395] passed all CLI snapshot and feature checks.
- [x] 5.2 Add `.config/ver.toml`, `.config/packslip.toml`, `.github/workflows/release.yml`, and `mise.release.toml`, bootstrap all six crates at `0.0.0`, and verify OIDC trust plus signed archives.
  Verify: `ver check registry trust` passes for all six crates and GitHub Release `v0.0.0` ships all three signed platform archives.
  Evidence (2026-12-29 UTC): [v0.0.0][release-v0.0.0] ([run][run-52512736250]) set trust; [PR 11][soro#11] ([ad8ec3b][commit-ad8ec3b]) and [v0.0.1][release-v0.0.1] ([run][run-52519447572]) shipped [soro][crates-soro] `0.0.1`.

## Phase 6: Real-World Checks

- [x] 6.1 Test `soro` end-to-end against real workspace manifests and mirror catalogs, and register `soro` in workspace inventory.
  Verify: Catalog check, dry-run sync, and task fan-out pass with no regressions.
  Evidence (2026-12-29 UTC): signed [v0.0.1][release-v0.0.1] passed `codesign`, `list`, `lock`, `check`, `sync --dry-run`, `run`, `exec`, and mirror dry-run; registered in workspace inventory.

[bok]: https://github.com/victor-software-house/bok
[commit-016a48b]: https://github.com/victor-software-house/soro/commit/016a48be2570d0aa16795a9dff41bf93a926eb5e
[commit-02da4ed]: https://github.com/victor-software-house/soro/commit/02da4edbf440a4b574320dbe91f8005a041689c1
[commit-2d51b17]: https://github.com/victor-software-house/soro/commit/2d51b1739c254d0308d15103bee1588ac8944e6c
[commit-35ab528]: https://github.com/victor-software-house/soro/commit/35ab5281b16df0b6efb048f085085172b7b1861e
[commit-70fa0ad]: https://github.com/victor-software-house/soro/commit/70fa0ad885194bcc9835ecbf9256d898850e1a9e
[commit-a690cb6]: https://github.com/victor-software-house/soro/commit/a690cb688ef41a89b1ab61bed8311ecb29da9612
[commit-ad8ec3b]: https://github.com/victor-software-house/soro/commit/ad8ec3be1724b3405a24e2f5fc6596aec7395a0d
[commit-ef9a83a]: https://github.com/victor-software-house/soro/commit/ef9a83a26c4d6aced62bf5b5ead6898dcdb4a3d1
[commit-fda865d]: https://github.com/victor-software-house/soro/commit/fda865df88722d02f4f5c66d03c70a98af021454
[core-patterns-test]: ../../../../crates/core/tests/it/patterns.rs
[core-plan-test]: ../../../../crates/core/tests/it/lock_and_plan.rs
[crates-soro]: https://crates.io/crates/soro
[ctl-core]: https://github.com/victor-software-house/ctl-core
[release-v0.0.0]: https://github.com/victor-software-house/soro/releases/tag/v0.0.0
[release-v0.0.1]: https://github.com/victor-software-house/soro/releases/tag/v0.0.1
[run-52466290163]: https://github.com/victor-software-house/soro/actions/runs/52466290163
[run-52466290174]: https://github.com/victor-software-house/soro/actions/runs/52466290174
[run-52466468269]: https://github.com/victor-software-house/soro/actions/runs/52466468269
[run-52469409292]: https://github.com/victor-software-house/soro/actions/runs/52469409292
[run-52469409316]: https://github.com/victor-software-house/soro/actions/runs/52469409316
[run-52470051101]: https://github.com/victor-software-house/soro/actions/runs/52470051101
[run-52476590265]: https://github.com/victor-software-house/soro/actions/runs/52476590265
[run-52477188359]: https://github.com/victor-software-house/soro/actions/runs/52477188359
[run-52490848259]: https://github.com/victor-software-house/soro/actions/runs/52490848259
[run-52491662351]: https://github.com/victor-software-house/soro/actions/runs/52491662351
[run-52505691395]: https://github.com/victor-software-house/soro/actions/runs/52505691395
[run-52506478505]: https://github.com/victor-software-house/soro/actions/runs/52506478505
[run-52512736250]: https://github.com/victor-software-house/soro/actions/runs/52512736250
[run-52516087716]: https://github.com/victor-software-house/soro/actions/runs/52516087716
[run-52519447572]: https://github.com/victor-software-house/soro/actions/runs/52519447572
[soro#1]: https://github.com/victor-software-house/soro/pull/1
[soro#10]: https://github.com/victor-software-house/soro/pull/10
[soro#11]: https://github.com/victor-software-house/soro/pull/11
[soro#2]: https://github.com/victor-software-house/soro/pull/2
[soro#3]: https://github.com/victor-software-house/soro/pull/3
[soro#4]: https://github.com/victor-software-house/soro/pull/4
[soro#6]: https://github.com/victor-software-house/soro/pull/6
[soro#7]: https://github.com/victor-software-house/soro/pull/7
[soro#9]: https://github.com/victor-software-house/soro/pull/9
[unixd]: https://github.com/victor-software-house/unixd
