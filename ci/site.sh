#!/usr/bin/env bash
# Builds the documentation into site/: ci/site.sh [REPORT]. REPORT is the output of ci/coverage.sh, for the badges and
# the page about tests.
set -euo pipefail
if [ $# -gt 0 ]; then report=$(cd "$1" && pwd); fi
cd "$(dirname "$0")/.."
python3 ci/pages.py ${report:+"$report"}
uv run --project bindings/python --locked --only-group docs zensical build --clean --strict
python3 ci/pages.py --check site
