#!/usr/bin/env bash
#
# Install the Linux desktop development headers that a cgo GUI example needs
# to build, then prove each one is there.
#
# examples/11-fyne-stopwatch builds Fyne, which builds GLFW 3.4 with both its
# X11 and its Wayland back ends and links OpenGL. On a runner without these
# headers its build stops at
#   ./glfw/src/wl_platform.h: fatal error: wayland-client-core.h: No such file
# and the emit-diff gate fails the project ("a project neither compiler builds
# is not a match"). The gate measures the example; it does not skip it. So the
# job installs the headers first.
#
# Each package and the pkg-config modules it provides (go-gl/glfw v3.4
# build.go links -lGL, -lX11 -lXrandr -lXxf86vm -lXi -lXcursor -lXinerama,
# -lwayland-client -lwayland-cursor -lwayland-egl and -lxkbcommon):
#   libgl1-mesa-dev   gl
#   xorg-dev          x11 xrandr xxf86vm xi xcursor xinerama
#   libwayland-dev    wayland-client wayland-cursor wayland-egl
#   libxkbcommon-dev  xkbcommon
# rust/crates/xtask/src/emit_diff.rs (DESKTOP_PKG_CONFIG) checks the same
# modules before it builds a Fyne project, and fails naming this script when
# one is missing. Keep the two lists equal; a test in emit_diff.rs reads this
# file.
#
# A module that is still missing after the install FAILS the job with an
# ::error:: naming its package. It never skips.
#
# Usage: bash scripts/ci/install-desktop-build-deps.sh
set -euo pipefail

PACKAGES=(pkg-config libgl1-mesa-dev xorg-dev libwayland-dev libxkbcommon-dev)
# module:package
MODULES=(
  gl:libgl1-mesa-dev
  x11:xorg-dev xrandr:xorg-dev xxf86vm:xorg-dev xi:xorg-dev xcursor:xorg-dev xinerama:xorg-dev
  wayland-client:libwayland-dev wayland-cursor:libwayland-dev wayland-egl:libwayland-dev
  xkbcommon:libxkbcommon-dev
)

if [ "$(uname -s)" != Linux ]; then
  echo "install-desktop-build-deps: not Linux ($(uname -s)): nothing to install"
  exit 0
fi

SUDO=()
[ "$(id -u)" -eq 0 ] || SUDO=(sudo)
"${SUDO[@]}" apt-get update -qq
"${SUDO[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${PACKAGES[@]}"

missing=0
for m in "${MODULES[@]}"; do
  mod="${m%%:*}"
  pkg="${m#*:}"
  if pkg-config --exists "$mod"; then
    echo "$mod: $(pkg-config --modversion "$mod")"
  else
    echo "::error::pkg-config module '$mod' is missing after the install: apt-get install $pkg" >&2
    missing=1
  fi
done
exit "$missing"
