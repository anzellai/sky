#!/usr/bin/env bash
#
# scripts/spa-rpc-order-e2e.sh — browser e2e: the Sky.Spa (web:app) client runs
# every Msg's `update` once, in arrival order, with its Cmds, as Sky.Live does,
# and runs independent server RPCs together.
#
# Builds rust/crates/sky/tests/fixtures/spa-rpc-order twice (--target web:app
# and the Sky.Live web target) and drives both in the same browsers under
# SKY_CSP=strict (scripts/spa-rpc-order-verify.mjs):
#
#   seal   a client arm that spends a single-use Noise state during a server
#          RPC runs once (the old client re-ran it after the RPC and failed:
#          "this state value was already used")
#   timer  a timer that starts a call only when none runs keeps calling (the
#          old client re-ran the ticks after the result without their Cmds and
#          stalled with busy = True)
#   pair   two server Msgs are in flight together (one delay, not two)
#
# A wire stage drives the same web:app backend (scripts/spa-wire-verify.mjs):
# every /_rpc/ request from the client carries X-Sky-Wire; a header-less
# replay takes the legacy path; a 409 + X-Sky-Status: reload reloads the tab
# once, the 30 s guard stops a second reload, and the "not sent" notice shows.
#
# A signed-values stage builds rust/crates/sky/tests/fixtures/spa-signed
# (--target web:app) and checks (scripts/spa-signed-verify.mjs) that a signed
# value the client stores from the init RPC and from a task result passes the
# server's tag check on every later call, also after a full reload, and that
# a value the server never sent is refused 400 (v0.33.0). A witness stage
# builds rust/crates/sky/tests/fixtures/spa-idor and checks
# (scripts/spa-idor-verify.mjs) that the wasm client's Delete of an own note
# carries a membership witness and passes, and that the same request with
# another user's id, with or without the witness, is refused 400. A push
# stage builds rust/crates/sky/tests/fixtures/spa-push-counter and checks
# (scripts/spa-push-verify.mjs) that a page that got its count from a topic
# push sends it back with the push frame's tag and is not refused (v0.33.0
# P3).
#
# A second stage builds rust/crates/sky/tests/fixtures/spa-handled-err
# (--target web:app) and checks the client's error reports
# (scripts/spa-handled-err-verify.mjs): a client-local perform's Err the app
# handles reaches its Msg with no RPC and NO console error; a server RPC that
# fails with no App.withRpcError keeps the model and logs the loud
# "RPC failed" line exactly once.
#
# A third stage builds rust/crates/sky/tests/fixtures/spa-click-routing
# (--target web:app) and checks (scripts/spa-click-routing-verify.mjs): one
# click runs exactly one element's Msg even when its render re-binds an
# ancestor on the event's path; a link to an App.api route, a /_sky/ path or a
# path with no client route is a full navigation; Std.Analytics identity and
# consent are per visitor on the Spa backend.
#
# A fourth stage builds rust/crates/sky/tests/fixtures/spa-async-arms twice
# (--target web:app and Sky.Live) and checks (scripts/spa-async-arms-verify.mjs)
# that a server arm whose model write runs in the client (through a helper, a
# `case`, an `if`) shows that write while its server call runs, as Sky.Live
# does: the app's model call is held by the script until it releases it, so
# the selection, the busy label and typed text are read while the request is
# known to be pending. A `Cmd.none` branch sends no request; a hold arm is the
# negative control.
#
# A fifth stage builds rust/crates/sky/tests/fixtures/spa-typing-hold (a
# Std.App app) twice, --target web:app (Sky.Spa) and --target web (Sky.Live,
# also what tablet and desktop serve), and checks
# (scripts/spa-typing-hold-verify.mjs), with every server answer held 900 ms
# (/_rpc, /_sky/event): a word typed (160 ms between keys) into a Std.Ui
# input and into a Std.Html input while a debounced server search runs ends
# whole with the caret at its end, and the model ends equal to the box
# (v0.29.0); on Sky.Spa an input Msg the split lists as hold-free
# (Spa.withHoldFree) shows at once while a hold runs.
#
# A sixth stage builds rust/crates/sky/tests/fixtures/spa-early-submit twice,
# --target web:app (Sky.Spa) and --target web (Sky.Live), and checks
# (scripts/spa-early-submit-verify.mjs) that a form submitted before the page
# is live never ends on the CSRF 403 JSON page (v0.29.1): the Spa SSR page
# carries the `__sky_csrf` field from the first visit; with the wasm held,
# typed text and Enter are held and replayed once hydrated (update runs once);
# with no JavaScript, or the CSRF cookie gone, a native POST answers 303 to the
# same URL; an App.api form POST is reached and a form POST to /_rpc is still
# refused. On Sky.Live an early Enter answers 303 and ends on the page.
#
# Browsers: SKY_E2E_BROWSERS (default "chromium,webkit"); SKY_E2E_CHANNEL=chrome
# uses Google Chrome; SKY_E2E_HEADED=1 runs them headed.
#
# Prereqs (all fail loudly): a fresh sky-out/sky, go, node + playwright.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKY="$ROOT/sky-out/sky"
if [ ! -x "$SKY" ]; then
  echo "spa-rpc-order-e2e: $SKY not found — run ./scripts/build.sh first." >&2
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
TMP="$(gate_e2e_dir "$ROOT" spa-rpc-order-e2e)"
rm -rf "$TMP"
mkdir -p "$TMP/app"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-rpc-order/." "$TMP/app/"

echo "==> building fixture spa-rpc-order (--target web:app)"
(cd "$TMP/app" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-spa.log" 2>&1 \
  || { cat "$TMP/build-spa.log" >&2; echo "spa-rpc-order-e2e: web:app build failed" >&2; exit 1; }
echo "==> building fixture spa-rpc-order (Sky.Live, --target web)"
(cd "$TMP/app" && with_timeout 1200 "$SKY" build --target web src/Main.sky) >"$TMP/build-live.log" 2>&1 \
  || { cat "$TMP/build-live.log" >&2; echo "spa-rpc-order-e2e: web build failed" >&2; exit 1; }
SPA="$TMP/app/.skyapp/web-app/.split/backend/sky-out/app"
LIVE="$TMP/app/.skyapp/web/sky-out/app"
[ -x "$SPA" ] || { echo "spa-rpc-order-e2e: backend not built at $SPA" >&2; exit 1; }
[ -x "$LIVE" ] || { echo "spa-rpc-order-e2e: Live app not built at $LIVE" >&2; exit 1; }

echo "==> driving both targets in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 600 node "$ROOT/scripts/spa-rpc-order-verify.mjs" "$SPA" "$LIVE" --port "${RPC_ORDER_PORT:-9361}"

echo "==> driving the wire handshake (X-Sky-Wire, legacy path, reload guard) in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-wire-verify.mjs" "$SPA" --port "${SPA_WIRE_PORT:-9367}"

mkdir -p "$TMP/signed"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-signed/." "$TMP/signed/"
echo "==> building fixture spa-signed (--target web:app)"
(cd "$TMP/signed" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-signed.log" 2>&1 \
  || { cat "$TMP/build-signed.log" >&2; echo "spa-rpc-order-e2e: spa-signed build failed" >&2; exit 1; }
SIGNED="$TMP/signed/.skyapp/web-app/.split/backend/sky-out/app"
[ -x "$SIGNED" ] || { echo "spa-rpc-order-e2e: backend not built at $SIGNED" >&2; exit 1; }
echo "==> driving signed values (seed, init RPC, task result, reload, forged) in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-signed-verify.mjs" "$SIGNED" --port "${SPA_SIGNED_PORT:-9364}"

mkdir -p "$TMP/idor"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-idor/." "$TMP/idor/"
echo "==> building fixture spa-idor (--target web:app)"
(cd "$TMP/idor" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-idor.log" 2>&1 \
  || { cat "$TMP/build-idor.log" >&2; echo "spa-rpc-order-e2e: spa-idor build failed" >&2; exit 1; }
IDOR="$TMP/idor/.skyapp/web-app/.split/backend/sky-out/app"
[ -x "$IDOR" ] || { echo "spa-rpc-order-e2e: backend not built at $IDOR" >&2; exit 1; }
echo "==> driving membership witnesses (own Delete passes, a forged id is refused) in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-idor-verify.mjs" "$IDOR" --port "${SPA_IDOR_PORT:-9368}"

mkdir -p "$TMP/push"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-push-counter/." "$TMP/push/"
echo "==> building fixture spa-push-counter (--target web:app)"
(cd "$TMP/push" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-push.log" 2>&1 \
  || { cat "$TMP/build-push.log" >&2; echo "spa-rpc-order-e2e: spa-push-counter build failed" >&2; exit 1; }
PUSH="$TMP/push/.split/backend/sky-out/app"
[ -x "$PUSH" ] || { echo "spa-rpc-order-e2e: backend not built at $PUSH" >&2; exit 1; }
echo "==> driving push tags (a pushed value is sent back with its tag) in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-push-verify.mjs" "$PUSH" --port "${SPA_PUSH_PORT:-9371}"

mkdir -p "$TMP/err"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-handled-err/." "$TMP/err/"
echo "==> building fixture spa-handled-err (--target web:app)"
(cd "$TMP/err" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-err.log" 2>&1 \
  || { cat "$TMP/build-err.log" >&2; echo "spa-rpc-order-e2e: spa-handled-err build failed" >&2; exit 1; }
ERR="$TMP/err/.skyapp/web-app/.split/backend/sky-out/app"
[ -x "$ERR" ] || { echo "spa-rpc-order-e2e: backend not built at $ERR" >&2; exit 1; }
echo "==> driving the error reports in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-handled-err-verify.mjs" "$ERR" --port "${HANDLED_ERR_PORT:-9363}"

mkdir -p "$TMP/click"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-click-routing/." "$TMP/click/"
echo "==> building fixture spa-click-routing (--target web:app)"
(cd "$TMP/click" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-click.log" 2>&1 \
  || { cat "$TMP/build-click.log" >&2; echo "spa-rpc-order-e2e: spa-click-routing build failed" >&2; exit 1; }
CLICK="$TMP/click/.skyapp/web-app/.split/backend/sky-out/app"
[ -x "$CLICK" ] || { echo "spa-rpc-order-e2e: backend not built at $CLICK" >&2; exit 1; }
echo "==> driving one-click dispatch, the link router and per-visitor analytics in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-click-routing-verify.mjs" "$CLICK" --port "${CLICK_ROUTING_PORT:-9365}"

mkdir -p "$TMP/async"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-async-arms/." "$TMP/async/"
echo "==> building fixture spa-async-arms (--target web:app)"
(cd "$TMP/async" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-async-spa.log" 2>&1 \
  || { cat "$TMP/build-async-spa.log" >&2; echo "spa-rpc-order-e2e: spa-async-arms web:app build failed" >&2; exit 1; }
echo "==> building fixture spa-async-arms (Sky.Live, --target web)"
(cd "$TMP/async" && with_timeout 1200 "$SKY" build --target web src/Main.sky) >"$TMP/build-async-live.log" 2>&1 \
  || { cat "$TMP/build-async-live.log" >&2; echo "spa-rpc-order-e2e: spa-async-arms web build failed" >&2; exit 1; }
ASYNC_SPA="$TMP/async/.skyapp/web-app/.split/backend/sky-out/app"
ASYNC_LIVE="$TMP/async/.skyapp/web/sky-out/app"
[ -x "$ASYNC_SPA" ] || { echo "spa-rpc-order-e2e: backend not built at $ASYNC_SPA" >&2; exit 1; }
[ -x "$ASYNC_LIVE" ] || { echo "spa-rpc-order-e2e: Live app not built at $ASYNC_LIVE" >&2; exit 1; }
echo "==> driving async arms against a held model call in a browser"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-async-arms-verify.mjs" "$ASYNC_SPA" "$ASYNC_LIVE" --port "${ASYNC_ARMS_PORT:-9385}"

mkdir -p "$TMP/typing"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-typing-hold/." "$TMP/typing/"
echo "==> building fixture spa-typing-hold (--target web:app)"
(cd "$TMP/typing" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-typing.log" 2>&1 \
  || { cat "$TMP/build-typing.log" >&2; echo "spa-rpc-order-e2e: spa-typing-hold build failed" >&2; exit 1; }
echo "==> building fixture spa-typing-hold (Sky.Live, --target web)"
(cd "$TMP/typing" && with_timeout 1200 "$SKY" build --target web src/Main.sky) >"$TMP/build-typing-live.log" 2>&1 \
  || { cat "$TMP/build-typing-live.log" >&2; echo "spa-rpc-order-e2e: spa-typing-hold web build failed" >&2; exit 1; }
TYPING="$TMP/typing/.skyapp/web-app/.split/backend/sky-out/app"
TYPING_LIVE="$TMP/typing/.skyapp/web/sky-out/app"
[ -x "$TYPING" ] || { echo "spa-rpc-order-e2e: backend not built at $TYPING" >&2; exit 1; }
[ -x "$TYPING_LIVE" ] || { echo "spa-rpc-order-e2e: Live app not built at $TYPING_LIVE" >&2; exit 1; }
echo "==> driving typing during a slow hold RPC in a browser (Sky.Spa)"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-typing-hold-verify.mjs" "$TYPING" --port "${TYPING_HOLD_PORT:-9389}"
echo "==> driving typing against slow event answers in a browser (Sky.Live)"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-typing-hold-verify.mjs" "$TYPING_LIVE" --port "${TYPING_HOLD_PORT:-9389}" --target live

mkdir -p "$TMP/early"
cp -Rf "$ROOT/rust/crates/sky/tests/fixtures/spa-early-submit/." "$TMP/early/"
echo "==> building fixture spa-early-submit (--target web:app)"
(cd "$TMP/early" && with_timeout 1200 "$SKY" build --target web:app src/Main.sky) >"$TMP/build-early.log" 2>&1 \
  || { cat "$TMP/build-early.log" >&2; echo "spa-rpc-order-e2e: spa-early-submit build failed" >&2; exit 1; }
echo "==> building fixture spa-early-submit (Sky.Live, --target web)"
(cd "$TMP/early" && with_timeout 1200 "$SKY" build --target web src/Main.sky) >"$TMP/build-early-live.log" 2>&1 \
  || { cat "$TMP/build-early-live.log" >&2; echo "spa-rpc-order-e2e: spa-early-submit web build failed" >&2; exit 1; }
EARLY="$TMP/early/.skyapp/web-app/.split/backend/sky-out/app"
EARLY_LIVE="$TMP/early/.skyapp/web/sky-out/app"
[ -x "$EARLY" ] || { echo "spa-rpc-order-e2e: backend not built at $EARLY" >&2; exit 1; }
[ -x "$EARLY_LIVE" ] || { echo "spa-rpc-order-e2e: Live app not built at $EARLY_LIVE" >&2; exit 1; }
echo "==> driving a form submitted before the page is live in a browser (Sky.Spa and Sky.Live)"
SKY_E2E_BROWSERS="${SKY_E2E_BROWSERS:-chromium,webkit}" \
  with_timeout 300 node "$ROOT/scripts/spa-early-submit-verify.mjs" "$EARLY" "$EARLY_LIVE" --port "${EARLY_SUBMIT_PORT:-9393}"

echo "spa-rpc-order-e2e: PASS — web:app runs each Msg once, in order, with its Cmds, as Sky.Live does;"
echo "  every RPC names its wire schema, a mismatch reloads once and says the action was not sent;"
echo "  a handled client Err logs nothing, an unhandled RPC failure logs once;"
echo "  one click runs one Msg, server paths are full navigations, analytics are per visitor;"
echo "  an async arm shows its write while its server call runs;"
echo "  typing against a slow server keeps every letter and the caret (Sky.Spa and Sky.Live);"
echo "  a form submitted before the page is live is held or answers 303, never a 403 JSON page."
rm -rf "$TMP"
