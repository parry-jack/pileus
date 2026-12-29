#!/usr/bin/env bash
# Publishes the tested crate from DIR on crates.io: ci/publish-crate.sh DIR. If the version is already published, it
# must be identical.
set -euo pipefail
crate=$(cd "$1" && ls "$PWD"/pileus-*.crate)
cd "$(dirname "$0")/.."
version=$(PYTHONPATH=ci python3 -c 'import version; print(version.current())')
wanted=$(sha256sum "$crate" | cut -d ' ' -f 1)

published() {
  # The index returns 404 if the crate has no versions.
  curl --silent --show-error --location --write-out '\n%{http_code}' https://index.crates.io/pi/le/pileus > "$answer"
  case $(tail -n 1 "$answer") in
  200) sed '$d' "$answer" | jq --raw-output --arg version "$version" 'select(.vers == $version) | .cksum' ;;
  404) ;;
  *) echo "The crates.io index is unavailable" >&2 && return 1 ;;
  esac
}
answer=$(mktemp)
trap 'rm -f "$answer"' EXIT

there=$(published)
if [ -z "$there" ]; then
  # It was already built and tested. Verifying again would run build scripts of dependencies while the token is
  # accessible.
  cargo publish --package pileus --locked --no-verify
  there=$(published)
fi
if [ "$there" != "$wanted" ]; then
  echo "crates.io has ${there:-no such version}, but the tested crate is $wanted" >&2
  exit 1
fi
echo "$version is on crates.io"
