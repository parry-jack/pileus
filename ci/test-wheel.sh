#!/usr/bin/env bash
# Installs a wheel in a clean environment and tests it: ci/test-wheel.sh DIR 3.12
set -euo pipefail
wheel=$(cd "$1" && pwd)
cd "$(dirname "$0")/../bindings/python"
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
if [ "${OS:-}" = Windows_NT ]; then python=$home/venv/Scripts/python.exe; else python=$home/venv/bin/python; fi

uv export --quiet --locked --only-group test --output-file "$home/needed.txt"
uv venv --quiet --python "$2" "$home/venv"
uv pip install --quiet --python "$python" --require-hashes --requirement "$home/needed.txt"
uv pip install --quiet --python "$python" --no-index --no-deps "$wheel"/*.whl
"$python" -c 'import pileus; print("testing", pileus.__file__)'
"$python" -m pytest
