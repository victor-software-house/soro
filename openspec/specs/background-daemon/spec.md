# background-daemon Specification

## Purpose

Specify the local Unix socket daemon, warm refresh cache, and `launchd` plus `systemd` service units for `soro`.

## Requirements

### Requirement: Single-instance lock and private socket

`soro-daemon` MUST use `unixd` for an inode-checked `flock` lock and a `0600` Unix socket inside a verified `0700` dir.
It MUST never change process-wide `umask` and MUST check `peer_cred` euid before reading bytes.

#### Scenario: Guard stale socket and check peer euid

- **WHEN** `soro-daemon` starts beside a dead socket and a client connects
- **THEN** it unlinks the stale socket only after `flock` and refused connect, accepts same-user peers, and drops wrong-user peers without reply

### Requirement: Capped frames and graceful drain

Every socket frame MUST be capped before allocation (default `16 MiB`, set by `daemon.max_frame_bytes`) with phase timeouts.
On `SIGTERM`, `SIGINT`, `stop`, or idle timeout, `soro-daemon` MUST stop accepting and drain active calls under a hard deadline.

#### Scenario: Reject oversized frame before buffering

- **WHEN** a client sends a frame header over `max_frame_bytes`
- **THEN** `soro-daemon` rejects the frame at once without allocating the payload size

### Requirement: Zero idle CPU and warm cache

While idle or between scheduled refresh ticks, `soro-daemon` MUST use zero polling CPU ticks.
Background refreshes MUST populate `unixd-cache` so `soro status` and `pre_push` checks read warm state fast.

#### Scenario: Read warm state from daemon cache

- **WHEN** `soro status` runs while `soro-daemon` has fresh cached ref state for the catalog
- **THEN** `soro status` answers from cache without cold probes, while `--no-daemon` or `--refresh` skips cache

### Requirement: Service units for macOS and Linux

`soro-daemon` MUST render `launchd` plists (with stdout and stderr log paths) and `systemd` user units (`StartLimitBurst=100`, `TriggerLimitBurst=200`).
`soro daemon install` and `uninstall` MUST manage those units cleanly.

#### Scenario: Preview launchd and systemd units

- **WHEN** a user runs `soro daemon install --dry-run`
- **THEN** `soro-daemon` prints the rendered plist or unit with log paths and burst limits set
