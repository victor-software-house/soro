# `tasks-hooks-and-forkctl` Specification

## Purpose

Specify the parallel sync runner, task fan-out, lifecycle hooks, catalog checks, and optional `forkctl` lag checks.

## Requirements

### Requirement: Two-pool parallel runner

`soro-sdk` MUST cap network work with a semaphore defaulting to `clamp(cores * 2, 6, 16)` and a per-host cap (default `6`).
Local CPU, checkout, and task work MUST run under a local semaphore defaulting to `available_parallelism()`.

#### Scenario: Enforce per-host cap

- **WHEN** a catalog syncs twenty repos on one host with default settings
- **THEN** at most six network calls hit that host at once while local checkouts respect the local pool

### Requirement: Task runner and ad-hoc commands

`soro-sdk` MUST run named `tasks` (`soro run <task>`) and ad-hoc commands (`soro exec <cmd>`) across picked repos.
It MUST return structured exit codes, stdout, stderr, and durations per repo.

#### Scenario: Run a named task on a target

- **WHEN** a user runs `soro run status --target core`
- **THEN** `soro-sdk` runs only in `core` repos, skips missing dirs when `ignore_missing` is true, and reports structured results

### Requirement: Unified child launcher and hooks

All task, hook (`post_clone`, `post_sync`, `pre_commit`, `pre_push`), and `forkctl` child processes MUST run through one launcher.
The launcher MUST pass explicit argv, filtered env, process group isolation, a deadline, and reaping.

#### Scenario: Task hits its timeout

- **WHEN** a task or hook runs past its timeout
- **THEN** the launcher kills the child process group, reaps it, and returns a timeout error with argv and stderr

### Requirement: Typed integrity checks

`soro-sdk` checks MUST be pure functions returning typed `CatalogFinding` values instead of pushing into shared buffers.
Checks MUST cover schema validity, lock drift, `.gitmodules` parity, dirty trees, mirror setup, and pre-push freshness.

#### Scenario: Pre-push hook catches stale mirror

- **WHEN** a `pre_push` hook runs `soro sync --check` and an upstream branch is ahead
- **THEN** `soro sync --check` emits a `MirrorBehind` finding and exits non-zero

### Requirement: Optional `forkctl` lag check

When a repo sets `fork:` and feature `forkctl` is enabled, `soro-sdk` MUST call `forkctl --format json`.
It MUST report how far the fork lags its mirror in `soro status` and `soro check` without copying StGit logic.

#### Scenario: Show fork behind mirror

- **WHEN** a catalog entry links a `forkctl` fork whose base lags the synced mirror tip
- **THEN** `soro status` shows the lag count and state in both pretty and JSON output
