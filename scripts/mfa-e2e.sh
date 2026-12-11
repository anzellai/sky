#!/usr/bin/env bash
#
# scripts/mfa-e2e.sh — browser e2e for Std.Auth.Totp and Std.Auth.Passkey
# (#411). Builds rust/crates/sky/tests/fixtures/mfa-e2e as a Sky.Live app
# (--target web) and as a Sky.Spa app (--target web:app), and signs in with
# each factor in Chromium (scripts/mfa-e2e-verify.mjs): TOTP with codes
# computed from the shown secret, a passkey with a virtual authenticator.
#
# Prereqs (all fail loudly): a fresh sky-out/sky, go, node + playwright.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKY="$ROOT/sky-out/sky"
if [ ! -x "$SKY" ]; then
  echo "mfa-e2e: $SKY not found — run ./scripts/build.sh first." >&2
  exit 1
fi
source "$ROOT/scripts/lib/fresh-compiler.sh"
require_fresh_compiler "$SKY" "$ROOT"
source "$ROOT/scripts/lib/with-timeout.sh"
source "$ROOT/scripts/lib/require-tool.sh"
require_tool node "install Node.js 20+ (and 'npm ci' for playwright)"
require_tool go "install Go 1.26+ (https://go.dev/dl/)"

source "$ROOT/scripts/lib/gate-build-cache.sh"
# The fixture names these two origins in its relying party.
LIVE_PORT=9580
SPA_PORT=9582

stage() { # stage <name>
  local dir
  dir="$(gate_e2e_dir "$ROOT" "mfa-$1")"
  rm -rf "$dir"
  mkdir -p "$dir"
  cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/mfa-e2e/." "$dir/"
  printf '%s\n' "$dir"
}

LIVE_DIR="$(stage web)"
echo "==> building the mfa-e2e fixture (--target web)"
with_timeout 1200 bash "$ROOT/scripts/lib/gate-build-cache.sh" build "$SKY" "$LIVE_DIR" \
  --clean --artefact .skyapp/web -- build --target web src/Main.sky
LIVE_APP="$LIVE_DIR/.skyapp/web/sky-out/app"

SPA_DIR="$(stage web-app)"
echo "==> building the mfa-e2e fixture (--target web:app)"
with_timeout 1200 bash "$ROOT/scripts/lib/gate-build-cache.sh" build "$SKY" "$SPA_DIR" \
  --clean --artefact .skyapp/web-app -- build --target web:app src/Main.sky
SPA_BACKEND="$SPA_DIR/.skyapp/web-app/.split/backend"
SPA_APP="$SPA_BACKEND/sky-out/app"

for bin in "$LIVE_APP" "$SPA_APP"; do
  [ -x "$bin" ] || { echo "mfa-e2e: app not built at $bin" >&2; exit 1; }
done

rc=0
echo "==> Sky.Live (--target web)"
with_timeout 300 node "$ROOT/scripts/mfa-e2e-verify.mjs" "$LIVE_APP" \
  --port "$LIVE_PORT" --mode live --cwd "$LIVE_DIR" || rc=1
echo "==> Sky.Spa (--target web:app, from the split backend)"
with_timeout 300 node "$ROOT/scripts/mfa-e2e-verify.mjs" "$SPA_APP" \
  --port "$SPA_PORT" --mode spa --cwd "$SPA_BACKEND" || rc=1

if [ "$rc" -ne 0 ]; then
  echo "mfa-e2e: FAIL" >&2
  exit 1
fi
echo "mfa-e2e: PASS — TOTP and a passkey sign in on Sky.Live and Sky.Spa."
rm -rf "$LIVE_DIR" "$SPA_DIR"
