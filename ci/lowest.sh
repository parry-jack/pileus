#!/usr/bin/env bash
# Tests the crate with the lowest versions of its direct dependencies that Cargo.toml allows.
set -euo pipefail
cd "$(dirname "$0")/.."

cp Cargo.lock Cargo.lock.kept
trap 'mv Cargo.lock.kept Cargo.lock' EXIT
# The option is unstable, so enable unstable features for this command only.
RUSTC_BOOTSTRAP=1 cargo update --quiet -Z direct-minimal-versions
CARGO_TARGET_DIR=target/lowest cargo test --package pileus --lib --tests
