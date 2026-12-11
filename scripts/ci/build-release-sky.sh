#!/usr/bin/env bash
#
# Build the released Linux `sky` binary (#409). The release `build` job runs it
# for the two Linux legs, and `gate-reproducible-build` runs it again from a
# checkout at another path and requires the same bytes.
#
#   build-release-sky.sh <rust-target>.<glibc> <out-file>
#
# What makes two builds the same bytes:
#
# - SKY_GIT_REV is empty (rust/crates/sky/build.rs): no commit, no dirty flag,
#   no time is embedded; `sky --version` prints `sky v<version>` alone.
# - --remap-path-prefix maps the checkout, CARGO_HOME and RUSTUP_HOME to fixed
#   names, so no path of the build machine reaches the panic messages or the
#   DWARF debug information (the release profile keeps `debug = 1`).
# - The toolchain is pinned (rust/rust-toolchain.toml), the crates by
#   Cargo.lock (--locked), zig and cargo-zigbuild by version and hash
#   (scripts/ci/install-zigbuild.sh). The embedded assets are fingerprinted by
#   content (rust/crates/ffi/build.rs). lld writes the build id from the
#   content.
#
# The cargo target directory is inside the checkout, so it is remapped too.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: build-release-sky.sh <rust-target>.<glibc> <out-file>" >&2; exit 2; }
target="$1"
out="$2"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"

export SKY_GIT_REV=""
export RUSTFLAGS="--remap-path-prefix=$ROOT=/build/sky --remap-path-prefix=$cargo_home=/build/cargo --remap-path-prefix=$rustup_home=/build/rustup"
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR

cd "$ROOT/rust"
echo "building $target from $ROOT"
report="$(mktemp)"
cargo zigbuild --release --locked -p sky --target "$target" --message-format=json > "$report"
# The executable path comes from cargo's own JSON report (a hardcoded target
# path can name an older file, scripts/lib/cargo-target.sh).
src=$(tr ',' '\n' < "$report" | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | grep -v '^null$' | tail -1)
rm -f "$report"
if [ -z "$src" ] || [ ! -f "$src" ]; then
  echo "::error::cargo zigbuild reported no sky executable (got '${src:-<empty>}')" >&2
  exit 1
fi
mkdir -p "$(dirname "$out")"
cp -f "$src" "$out"
chmod +x "$out"
echo "$(sha256sum "$out" | cut -d' ' -f1)  $out"
