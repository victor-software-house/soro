# `mirror-sync-and-forge` Specification

## Purpose

Specify batched GitHub GraphQL probes, mirror provisioning, rename and delete tracking, and release asset sync.

## Requirements

### Requirement: Batched GitHub GraphQL probes

`soro-forge` MUST batch GitHub repo probes in chunked GraphQL calls via `ctl-forge` `cynic`.
Each probe MUST fetch `databaseId`, `nameWithOwner`, default branch, tracked refs, and release summaries.

#### Scenario: Probe twenty unchanged GitHub repos

- **WHEN** a catalog syncs twenty unchanged GitHub repos
- **THEN** `soro-forge` reads their live state in batched GraphQL calls and makes zero write calls

### Requirement: Rename and delete tracking by `repo_id`

`soro-forge` MUST save each GitHub repo's fixed `repo_id` in `catalog.lock`.
On every probe, it MUST check `databaseId` against locked `repo_id` and `nameWithOwner` against the locked URL.
A changed name with matching `repo_id` MUST follow the rename; a `repo_id` mismatch or 404 MUST query `repo_id` and never sync from a different repo.

#### Scenario: Upstream repo renamed

- **WHEN** an upstream moves to a new owner or name with the same `repo_id`
- **THEN** `soro-forge` sees the changed `nameWithOwner`, updates the URL in `catalog.lock`, and continues additive sync

#### Scenario: Upstream repo identity mismatch

- **WHEN** a probed `owner/name` returns a `databaseId` that differs from the locked `repo_id`
- **THEN** `soro-forge` refuses to sync from the mismatched repo, looks up the locked `repo_id`, and either follows its moved URL or pauses as `upstream-deleted`

#### Scenario: Upstream repo deleted

- **WHEN** an upstream returns 404 and its `repo_id` does not resolve
- **THEN** `soro-forge` marks the entry `upstream-deleted` under default `pause` policy and keeps the mirror

### Requirement: Automated private mirror setup

When a mirror does not exist, `soro-forge` MUST create it with the configured visibility.
It MUST disable Actions before the first push when `actions: disabled`, and set `custom_properties` such as `mirror=true`.
Ready mirrors in `catalog.lock` MUST skip write calls unless `--reconcile` runs.

#### Scenario: Set up a new private mirror

- **WHEN** a catalog adds a new mirrored repo and runs `soro sync`
- **THEN** `soro-forge` creates the private repo, disables Actions, sets `custom_properties`, updates `catalog.lock`, and pushes refs

### Requirement: Release and binary asset sync

When `mirror.releases.enabled` is true, `soro-forge` MUST copy missing releases and assets matching `mirror.releases.assets` up to `max_asset_bytes`.
Releases whose tag and asset digest already match the mirror MUST be skipped.

#### Scenario: Copy release with filtered assets

- **WHEN** a new release ships `.tar.gz` and `.sig` files and `assets` excludes `*.sig`
- **THEN** `soro-forge` creates the mirror release and uploads only the `.tar.gz` files
