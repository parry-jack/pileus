#!/usr/bin/env bash
# Compares both public APIs with the last release. A breaking change needs an exclamation mark in its title.
set -euo pipefail
cd "$(dirname "$0")/.."
if ! last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2> /dev/null); then
  echo "No previous release to compare with"
  exit 0
fi
if git log --format=%s "$last..HEAD" | { cat; echo "${TITLE:-}"; } | python3 -c '
import sys
sys.path.insert(0, "ci")
from title import breaks
sys.exit(0 if any(breaks(line.rstrip("\n")) for line in sys.stdin) else 1)'; then
  echo "A change since $last is marked as breaking"
  exit 0
fi
cargo-semver-checks semver-checks --package pileus --baseline-rev "$last" --release-type minor
uv run --project bindings/python --locked --only-group docs griffe check pileus --search bindings/python/python --against "$last"
