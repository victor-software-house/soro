# Mirror Sync and Forge Spec

## ADDED Requirements

### Requirement: Batched GitHub GraphQL probes

`soro-forge` MUST batch GitHub repo probes in chunked GraphQL calls via `ctl-forge` `cynic`.
Each probe MUST fetch `databaseId`, `nameWithOwner`, default branch, tracked refs, and release summaries.

#### Scenario: Probe twenty unchanged GitHub repos

- **WHEN** a catalog syncs twenty unchanged GitHub repos
- **THEN** `soro-forge` reads their live state in batched GraphQL calls and makes zero write calls

### Requirement: Rename and delete tracking by `repo_id`

`soro-forge` MUST save each GitHub repo's fixed `repo_id` in `catalog.lock`.
On 404, it MUST look up `repo_id` to follow renames automatically.
If `repo_id` is gone, it MUST pause sync as `upstream-deleted` and keep the mirror.

#### Scenario: Upstream repo renamed

- **WHEN** an upstream moves to a new owner or name with the same `repo_id`
- **THEN** `soro-forge` updates the URL in `catalog.lock` and continues additive sync

#### Scenario: Upstream repo deleted

- **WHEN** an upstream returns 404 and its `repo_id` no longer resolves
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
