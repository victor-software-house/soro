#!/usr/bin/env bash
#MISE description="Build each workspace crate and feature set with no warnings"
#MISE env={CARGO_TARGET_DIR = "target/features"}
set -euo pipefail

run_check() {
  local pkg="$1"
  shift
  echo "checking $pkg $*"
  RUSTFLAGS="-D warnings" cargo check --locked --all-targets -p "$pkg" "$@"
}

run_check soro-core --no-default-features
run_check soro-core --all-features

run_check soro-git --no-default-features
run_check soro-git --no-default-features --features push
run_check soro-git --all-features

run_check soro-forge --no-default-features
run_check soro-forge --no-default-features --features github
run_check soro-forge --all-features

run_check soro-daemon --no-default-features
run_check soro-daemon --no-default-features --features client
run_check soro-daemon --no-default-features --features server
run_check soro-daemon --all-features

run_check soro-sdk --no-default-features
run_check soro-sdk --no-default-features --features git
run_check soro-sdk --no-default-features --features forge
run_check soro-sdk --no-default-features --features daemon
run_check soro-sdk --no-default-features --features tasks
run_check soro-sdk --no-default-features --features forkctl
run_check soro-sdk --all-features

run_check soro --all-features
