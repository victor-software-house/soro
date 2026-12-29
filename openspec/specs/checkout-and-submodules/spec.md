# checkout-and-submodules Specification

## Purpose

Specify pure-Rust Git transport, ref-lease pushes, local checkout modes, and `.gitmodules` sync for `soro`.

## Requirements

### Requirement: Pure-Rust ref probes and pack fetch

`soro-git` MUST probe refs over HTTP `info/refs` and fetch packs with `gix`.
Default HTTPS remotes MUST run without calling an external `git` binary.

#### Scenario: Probe unchanged HTTPS repo

- **WHEN** `soro-git` checks an HTTPS repo whose refs match the lockfile and mirror
- **THEN** it finishes with one ref probe and transfers zero pack bytes

### Requirement: Safe HTTP push with ref leases

`soro-git` MUST push mirror updates through `ctl-git::push` with exact old commit-hash leases and host allowlists.
Concurrent remote changes MUST never be overwritten.

#### Scenario: Ref lease fails on race

- **WHEN** a mirror ref moves between probe and push
- **THEN** the push fails with a typed lease error instead of overwriting the ref

### Requirement: Four checkout modes

`soro-git` MUST support `clone`, `submodule`, `bare`, and `remote` modes per repo, using the catalog default when unset.
Dirty local trees MUST be kept intact and never reset during sync.

#### Scenario: Update submodule while keeping dirty clone safe

- **WHEN** a sync runs on one `submodule` entry and one dirty `clone` entry
- **THEN** `soro-git` updates `.gitmodules` and the gitlink while leaving the dirty clone intact

### Requirement: `.gitmodules` parity and opt-in SSH

In `submodule` mode, `soro-git` MUST align `.gitmodules` with manifest paths and URLs and flag drift in `soro check`.
SSH remotes (`git@host:...`) MUST stay behind an explicit opt-in flag while HTTPS stays the default.

#### Scenario: Flag missing `.gitmodules` entry

- **WHEN** a `submodule` repo in the manifest is missing from `.gitmodules`
- **THEN** `soro check` emits a typed submodule-drift finding with the repo key and path
