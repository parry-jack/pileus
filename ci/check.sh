#!/usr/bin/env bash
# Runs all local checks in parallel and shows the output of those that fail.
set -euo pipefail
cd "$(dirname "$0")/.."
said=$(mktemp -d)
trap 'rm -rf "$said"' EXIT

run() {
  local name=$1
  shift
  if "$@" > "$said/$name" 2>&1; then
    echo "ok      $name"
  else
    { echo "FAILED  $name: $*"; tail -n 60 "$said/$name"; } | tee "$said/$name.failed"
  fi
}
python() { (cd bindings/python && run "$1" uv run --no-sync "${@:2}"); }

# Prerequisites of the other checks.
run build cargo test --workspace --quiet --no-run
run environment env -C bindings/python uv sync --locked --no-install-project --all-groups
run package env -C bindings/python uv run --no-sync maturin develop --quiet
cargo build --quiet --package fake-icloud
export FAKE_ICLOUD=$PWD/target/debug/fake-icloud

run format cargo fmt --all --check &
{ run clippy cargo clippy --workspace --all-targets --quiet -- -D warnings
  run rustdoc env RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --quiet; } &
{ run tests cargo test --workspace --quiet --tests
  run examples cargo test --workspace --quiet --doc; } &
python python-format ruff format --check . ../../ci &
python python-style ruff check . ../../ci &
python mypy mypy python tests/typical_use.py &
python pyright pyright &
python stubtest python -m mypy.stubtest pileus._core &
for part in 0 1 2; do
  files=()
  while read -r file; do files+=("$file"); done < <(cd bindings/python && find tests -name 'test_*.py' | sort | awk "NR % 3 == $part")
  python "python-tests-$part" pytest --quiet "${files[@]}" &
done
run scripts python3 -m unittest discover --quiet --start-directory ci &
run actions python3 ci/actions.py &
wait

! ls "$said"/*.failed > /dev/null 2>&1
