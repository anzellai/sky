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
#   signed   scripts/spa-memory-fixture.mjs --arms 300 --fields 400 --signin:
#            measured again after a sign-in that sends the whole 401-field
#            model, so the client builds a record codec of 401 `Codec.field`
#            steps (#547 round 2). Sky 0.35.4 kept every intermediate builder
#            of that codec alive: 57 MB after sign-in. Now 19.5 MB.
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
# The signed client: 11.5 MB after hydration and 19.5 MB after sign-in
# (Chromium and WebKit, v0.35.5); Sky 0.35.4 used 12 and 57 MB. The limits are
# about 1.4 times the measured values, well under the 57 MB of the old code.
SIGNED_MAX_MB=16
SIGNED_IN_MAX_MB=28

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

SIGNED="$(gate_e2e_dir "$ROOT" spa-memory-signed)"
rm -rf "$SIGNED"
with_timeout 120 node "$ROOT/scripts/spa-memory-fixture.mjs" "$SIGNED" --arms 300 --fields 400 --signin
build signed "$SIGNED"
SIGNED_APP="$APP"

for browser in chromium webkit; do
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$COUNTER_APP" \
        --browser "$browser" --label counter --max-mb "$COUNTER_MAX_MB"
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$WIDE_APP" \
        --browser "$browser" --label wide --max-mb "$WIDE_MAX_MB" --interact
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$LARGE_APP" \
        --browser "$browser" --label large --max-mb "$LARGE_MAX_MB" --interact
    with_timeout 300 node "$ROOT/scripts/spa-memory-verify.mjs" "$SIGNED_APP" \
        --browser "$browser" --label signed --max-mb "$SIGNED_MAX_MB" --interact \
        --signin --max-signed-in-mb "$SIGNED_IN_MAX_MB"
done
echo "spa-memory: PASS, counter <= ${COUNTER_MAX_MB} MB, wide <= ${WIDE_MAX_MB} MB, large <= ${LARGE_MAX_MB} MB, signed <= ${SIGNED_MAX_MB} MB and <= ${SIGNED_IN_MAX_MB} MB after sign-in, in Chromium and WebKit"
