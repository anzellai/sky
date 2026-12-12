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
# - The C and assembly that zig compiles at link time get the same mapping
#   (CCC_OVERRIDE_OPTIONS, below). zig builds the glibc start files and
#   libunwind for the target itself, with the linker's working directory
#   (rust/ in the checkout) as DW_AT_comp_dir and its own lib/ directory in
#   DW_AT_name. --remap-path-prefix is a rustc flag and never reaches them, and
#   neither do CFLAGS or a -C link-arg (zig passes neither to those files).
#   Release run 48781804221 failed gate-reproducible-build on exactly this: the
#   rebuilt binary was 80 bytes longer, five comp_dir strings each carrying
#   the extra `second-checkout/`. clang's driver reads CCC_OVERRIDE_OPTIONS in
#   every clang zig runs (`#` silences its notes), so it covers the files zig
#   builds and the C a build script compiles (psm, stacker). A fresh zig cache
#   per build keeps a cached start file compiled elsewhere out of the binary.
#
# The cargo target directory is inside the checkout, so it is remapped too.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: build-release-sky.sh <rust-target>.<glibc> <out-file>" >&2; exit 2; }
target="$1"
out="$2"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"
zig_bin="$(command -v zig || true)"
[ -n "$zig_bin" ] || { echo "::error::zig is not on PATH: run scripts/ci/install-zigbuild.sh first" >&2; exit 1; }
zig_dir="$(cd "$(dirname "$zig_bin")" && pwd -P)"

# CCC_OVERRIDE_OPTIONS splits on spaces, so a mapped path may not hold one.
for p in "$ROOT" "$cargo_home" "$zig_dir"; do
  case "$p" in
    *" "*) echo "::error::build-release-sky.sh: '$p' contains a space; the C path mapping cannot name it" >&2; exit 1 ;;
  esac
done

export SKY_GIT_REV=""
export RUSTFLAGS="--remap-path-prefix=$ROOT=/build/sky --remap-path-prefix=$cargo_home=/build/cargo --remap-path-prefix=$rustup_home=/build/rustup"
export CCC_OVERRIDE_OPTIONS="# +-fdebug-compilation-dir=/build/sky/rust +-ffile-prefix-map=$ROOT=/build/sky +-ffile-prefix-map=$cargo_home=/build/cargo +-ffile-prefix-map=$zig_dir=/build/zig"
ZIG_GLOBAL_CACHE_DIR="$(mktemp -d)"
export ZIG_GLOBAL_CACHE_DIR
trap 'rm -rf "$ZIG_GLOBAL_CACHE_DIR"' EXIT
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
