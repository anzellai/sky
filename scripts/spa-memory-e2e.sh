#!/usr/bin/env bash
# Sky.Spa wasm memory after hydration (#547): the smallest client and two
# public large clients stay under a stated limit in Chromium and WebKit.
#
#   counter  rust/crates/sky/tests/fixtures/spa-memory-counter — the runtime's
#            own base.
#   wide     scripts/spa-memory-fixture.mjs --arms 1500 --lets 8: a long
#            `update` whose Go function had a stack-map table that grew with
#            the square of its size (48 MB of wasm memory before the fix, 19
#            after).
#   large    scripts/spa-memory-fixture.mjs (2,500 arms): before the fix its
#            wasm client did not build at all ("function too big: exceeds
#            65536 blocks"); after it, 25 MB.
#
# Each large client is also driven: a record update, a TCO jump arm and a
# table lookup must still give the right values through the outlined arms.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKY="$ROOT/sky-out/sky"
source "$ROOT/scripts/lib/fresh-compiler.sh"
source "$ROOT/scripts/lib/require-tool.sh"
source "$ROOT/scripts/lib/with-timeout.sh"
source "$ROOT/scripts/lib/gate-build-cache.sh"
require_fresh_compiler "$SKY" "$ROOT"
require_tool node "install Node.js and the repository Playwright dependencies"

# The limits, in MB of wasm linear memory after hydration plus 3 s. About
# 1.5 times the measured value, and under what the code before the fix used.
COUNTER_MAX_MB=12
WIDE_MAX_MB=32
LARGE_MAX_MB=40

build() { # <name> <fixture-dir>
    gate_cached_build "$SKY" "$2" --clean --artefact .skyapp/web-app -- build --target web:app src/Main.sky
    APP="$2/.skyapp/web-app/.split/backend/sky-out/app"
    [ -x "$APP" ] || { echo "spa-memory: $1 backend missing" >&2; exit 1; }
}

COUNTER="$(gate_e2e_dir "$ROOT" spa-memory-counter)"
rm -rf "$COUNTER"
mkdir -p "$COUNTER"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-memory-counter/." "$COUNTER/"
build counter "$COUNTER"
COUNTER_APP="$APP"

WIDE="$(gate_e2e_dir "$ROOT" spa-memory-wide)"
rm -rf "$WIDE"
with_timeout 120 node "$ROOT/scripts/spa-memory-fixture.mjs" "$WIDE" --arms 1500 --lets 8
build wide "$WIDE"
WIDE_APP="$APP"

LARGE="$(gate_e2e_dir "$ROOT" spa-memory-large)"
rm -rf "$LARGE"
with_timeout 120 node "$ROOT/scripts/spa-memory-fixture.mjs" "$LARGE"
build large "$LARGE"
LARGE_APP="$APP"

for browser in chromium webkit; do
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$COUNTER_APP" \
        --browser "$browser" --label counter --max-mb "$COUNTER_MAX_MB"
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$WIDE_APP" \
        --browser "$browser" --label wide --max-mb "$WIDE_MAX_MB" --interact
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$LARGE_APP" \
        --browser "$browser" --label large --max-mb "$LARGE_MAX_MB" --interact
done
echo "spa-memory: PASS, counter <= ${COUNTER_MAX_MB} MB, wide <= ${WIDE_MAX_MB} MB, large <= ${LARGE_MAX_MB} MB in Chromium and WebKit"
