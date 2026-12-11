#!/usr/bin/env bash
#
# Install the pinned zig and cargo-zigbuild that the Linux release legs link
# with (the glibc floor, SKY_GLIBC_FLOOR in release.yml). zig comes from its
# PyPI wheel (the files.pythonhosted.org CDN), checked against the SHA-256
# below; cargo-zigbuild by exact crate version with its own Cargo.lock. Used
# by the release `build` job and `gate-reproducible-build`, so both link with
# the same tools.
#
#   install-zigbuild.sh <install-dir>
#
# Puts zig on PATH through $GITHUB_PATH when it is set.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: install-zigbuild.sh <install-dir>" >&2; exit 2; }
CARGO_ZIGBUILD_VERSION='0.23.4'
case "$(uname -m)" in
  x86_64)
    wheel_url='https://files.pythonhosted.org/packages/db/81/f9f5c7fd68d80b8edff2a641a1c95ac4125356387d298374227040b8e1e8/ziglang-0.15.2-py3-none-manylinux_2_12_x86_64.manylinux2010_x86_64.musllinux_1_1_x86_64.whl'
    wheel_sha256='806316453d1ede7174ed3fefb8e5348154629089c3bb5fe812dfd0e172fac130'
    ;;
  aarch64)
    wheel_url='https://files.pythonhosted.org/packages/53/7d/8c277208250ffa72f12a10f52dfc1d45850f08244093065b40c5f4628260/ziglang-0.15.2-py3-none-manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64.whl'
    wheel_sha256='edc0aa60ec964a4cf462d40f68d7de242ddf37fd9a80f2afaee6397059463230'
    ;;
  *)
    echo "::error::no pinned zig for $(uname -m)" >&2
    exit 1
    ;;
esac
dir="$1/zig-0.15.2"
mkdir -p "$dir"
curl -fsSL --retry 5 --retry-all-errors -o "$dir/zig.whl" "$wheel_url"
echo "$wheel_sha256  $dir/zig.whl" | sha256sum -c -
(cd "$dir" && unzip -q zig.whl 'ziglang/*' && rm -f zig.whl)
chmod +x "$dir/ziglang/zig"
if [ -n "${GITHUB_PATH:-}" ]; then
  echo "$dir/ziglang" >> "$GITHUB_PATH"
fi
"$dir/ziglang/zig" version
cargo install --locked "cargo-zigbuild@${CARGO_ZIGBUILD_VERSION}"
command -v cargo-zigbuild
