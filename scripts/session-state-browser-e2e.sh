#!/usr/bin/env bash
#
# scripts/session-state-browser-e2e.sh — browser e2e for Std.Session (#374):
# the server session state never reaches the browser's storage.
#
# Builds rust/crates/sky/tests/fixtures/spa-session-state-e2e with
# --target web:app and drives it in real browsers
# (scripts/session-state-browser-verify.mjs): a canary item goes into the
# session state, the page runs, reloads and saves its model, and the canary
# must not be in localStorage, sessionStorage, document.cookie, the page or
# any response body the browser received.
#
# Browsers: SKY_E2E_BROWSERS (default "chromium,webkit"); SKY_E2E_CHANNEL=chrome
# uses Google Chrome; SKY_E2E_HEADED=1 runs them headed.
#
# Prereqs (all fail loudly): a fresh sky-out/sky, go, node + playwright.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKY="$ROOT/sky-out/sky"
if [ ! -x "$SKY" ]; then
  echo "session-state-browser-e2e: $SKY not found — run ./scripts/build.sh first." >&2
  exit 1
fi
source "$ROOT/scripts/lib/fresh-compiler.sh"
require_fresh_compiler "$SKY" "$ROOT"
source "$ROOT/scripts/lib/with-timeout.sh"
source "$ROOT/scripts/lib/require-tool.sh"
require_tool node "install Node.js 20+"
require_tool go "install Go 1.26+"

source "$ROOT/scripts/lib/gate-build-cache.sh"
_gc_compiler_hash "$SKY" >/dev/null
TMP="$(gate_e2e_dir "$ROOT" session-state-browser-e2e)"
rm -rf "$TMP"
mkdir -p "$TMP/app"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-session-state-e2e/." "$TMP/app/"

echo "==> building fixture spa-session-state-e2e (--target web:app)"
(cd "$TMP/app" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build.log" 2>&1 \
  || { cat "$TMP/build.log" >&2; echo "session-state-browser-e2e: web:app build failed" >&2; exit 1; }
SPA="$TMP/app/.skyapp/web-app/.split/backend/sky-out/app"
[ -x "$SPA" ] || { echo "session-state-browser-e2e: backend not built at $SPA" >&2; exit 1; }

echo "==> driving the app in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 600 node "$ROOT/scripts/session-state-browser-verify.mjs" "$SPA" --port "${SESSION_STATE_E2E_PORT:-9393}"

echo "session-state-browser-e2e: PASS — the session state never reached the browser."
rm -rf "$TMP"
