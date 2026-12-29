#!/usr/bin/env bash
# Runs all tests and writes their number and coverage to a folder: ci/coverage.sh DIR
set -euo pipefail
mkdir -p "$1"
out=$(cd "$1" && pwd)
cd "$(dirname "$0")/.."

# The instrumented module writes profiles to the working directory, so `maturin develop` must rebuild it afterwards.
trap 'rm -f bindings/python/python/pileus/_core.abi3.so' EXIT

# Instrumented builds go to their own folder, because such programs write profiles wherever they run.
export CARGO_TARGET_DIR=$PWD/target/coverage
eval "$(cargo llvm-cov show-env --sh)"
cargo llvm-cov clean --workspace
cargo test --workspace --locked 2>&1 | tee "$out/rust-tests.txt"
(
  cd bindings/python
  uv sync --locked --no-install-project --group test --group build
  uv run --no-sync maturin develop --locked
  uv run --no-sync pytest --cov=pileus --cov-branch --cov-report="json:$out/python-coverage.json" --junit-xml="$out/python-tests.xml"
)
# Tests that kill a Python process can leave incomplete profiles. Ignore them.
cargo llvm-cov report --failure-mode all --json --summary-only --ignore-filename-regex 'crates/fake-icloud/' \
  --output-path "$out/rust-coverage.json"
python3 ci/report.py "$out"
