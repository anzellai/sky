#!/usr/bin/env bash
#
# scripts/spa-deep-recursion-e2e.sh — browser e2e for the stack byte guard
# (v0.33.0 C4) in a compiled Sky.Spa client: a deep non-tail recursion in
# update, a deep view render, == and Json.Encode.encode of a deep value each
# end as the classified RecursionLimit reported by the client's panic net
# (spaReportPanic), never the JS engine's RangeError or a dead tab (see
# scripts/spa-deep-recursion-verify.mjs).
#
# Builds the spa-deep-recursion fixture (--target web:app) and drives the real
# wasm client in headless Chromium, WebKit and Firefox (SKY_E2E_BROWSERS
# narrows the list).
#
# Prereqs (all fail loudly): a fresh sky-out/sky, node + playwright.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKY="$ROOT/sky-out/sky"
if [ ! -x "$SKY" ]; then
  echo "spa-deep-recursion-e2e: $SKY not found — run ./scripts/build.sh first." >&2
  exit 1
fi
# Every Node verifier runs under a bound: a verifier that never ends (a
# launched browser keeps Node alive) must fail here, not hang the CI job.
source "$ROOT/scripts/lib/with-timeout.sh"
source "$ROOT/scripts/lib/fresh-compiler.sh"
require_fresh_compiler "$SKY" "$ROOT"
source "$ROOT/scripts/lib/require-tool.sh"
require_tool node "install Node.js 20+ (and 'npm ci' for playwright)"

# A stable fixture directory, emptied first: the shared gate build cache
# (scripts/lib/gate-build-cache.sh) keys on the project path.
source "$ROOT/scripts/lib/gate-build-cache.sh"
FX="$(gate_e2e_dir "$ROOT" spa-deep-recursion)"
[ ! -e "$FX" ] || rm -r "$FX"
mkdir -p "$FX"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-deep-recursion/." "$FX/"

echo "==> building the deep-recursion fixture (--target web:app)"
gate_cached_build "$SKY" "$FX" --clean --artefact .skyapp/web-app -- build --target web:app src/Main.sky

APP="$FX/.skyapp/web-app/.split/backend/sky-out/app"
[ -x "$APP" ] || { echo "spa-deep-recursion-e2e: backend app not built at $APP" >&2; exit 1; }

echo "==> driving the wasm client (update, view, ==, Json.encode past the budget)"
with_timeout 600 node "$ROOT/scripts/spa-deep-recursion-verify.mjs" "$APP" --port "${PORT:-9013}"

echo "spa-deep-recursion-e2e: PASS — every deep recursion is the classified RecursionLimit and the tab lives."
rm -r "$FX"
