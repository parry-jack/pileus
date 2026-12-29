#!/usr/bin/env bash
# Builds the published files:
#   ci/build.sh licences      licenses/rust-crates.txt, the licences of the crates compiled into a wheel
#   ci/build.sh source DIR    the crate and the Python source package
#   ci/build.sh wheel DIR     the wheel for this system, with the licences if they were generated before
set -euo pipefail
what=$1
if [ $# -gt 1 ]; then
  mkdir -p "$2"
  out=$(cd "$2" && pwd)
fi
cd "$(dirname "$0")/.."

# Git on Windows checks out symbolic links as small text files. Replace them with the actual licences.
if [ "${OS:-}" = Windows_NT ]; then
  git ls-files --stage | while read -r mode _ _ link; do
    if [ "$mode" = 120000 ] && [ -f "$link" ] && [ ! -L "$link" ] && [ "$(wc -c < "$link")" -lt 200 ]; then
      target=$(dirname "$link")/$(cat "$link")
      rm "$link"
      cp -R "$target" "$link"
    fi
  done
fi

# Build tools at the versions pinned in uv.lock.
tool() { uv run --project bindings/python --locked --only-group build "$@"; }

case $what in
licences)
  cargo-about generate --locked --fail --manifest-path bindings/python/Cargo.toml --output-file licenses/rust-crates.txt about.hbs
  ;;
source)
  cargo package --package pileus --locked
  cp "${CARGO_TARGET_DIR:-target}"/package/pileus-*.crate "$out"
  tool maturin sdist --manifest-path bindings/python/Cargo.toml --out "$out"
  ;;
wheel)
  # Keep paths of the build machine out of the wheel.
  remap="--remap-path-prefix=$(rustc --print sysroot)=/rust"
  for pair in "${CARGO_HOME:-$HOME/.cargo}=/cargo" "$PWD=/pileus"; do
    folder=${pair%=*}
    if command -v cygpath > /dev/null; then folder=$(cygpath --windows "$folder"); fi
    remap="$remap --remap-path-prefix=$folder=${pair##*=}"
  done
  export RUSTFLAGS="${RUSTFLAGS:-} $remap"
  flags=()
  # Zig links against an older glibc, so the wheel also runs on older systems.
  if [ "$(uname -s)" = Linux ]; then flags=(--zig --compatibility manylinux_2_28); fi
  tool maturin build --release --locked --manifest-path bindings/python/Cargo.toml --out "$out" ${flags[@]+"${flags[@]}"}
  ;;
*)
  echo "unknown command: $what" >&2
  exit 2
  ;;
esac
