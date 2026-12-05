#!/usr/bin/env bash
#
# scripts/prod-defaults-e2e.sh — the defaults a deployment gets when nobody
# configured anything (v0.33.0 P15a2).
#
# Builds three apps and starts each one bound to 0.0.0.0 (SKY_HOST), with ENV
# unset and no console, admin or session secret set: the shape of a container
# someone deployed without reading the Production gate.
#
#   * a Sky.Live app (examples/09-live-counter, --target web)
#   * an HTTP API server (rust/crates/sky/tests/fixtures/prod-defaults-api:
#     Server.listen with a Server.api route)
#   * a Sky.Spa backend that signs sessions
#     (rust/crates/sky/tests/fixtures/spa-session-revocation, --target web:app)
#
# For the Sky.Live app and the API server: /_sky/healthz answers 200, and the
# console (/_sky/console, /_sky/console/api/overview) and /_sky/metrics answer
# 401, because a console reachable off this machine needs a login whatever
# ENV says (consoleMustGate, runtime-go/rt/observability.go). On the API
# server a cross-site POST that carries a cookie to the Server.api route is
# refused with 403, and a same-origin one passes. The Sky.Spa backend must
# refuse to start: it has no SKY_SPA_SESSION_SECRET, ENV is not set and it
# listens off this machine, so it may not mint a development key
# (spaDevKeyRefusal, runtime-go/rt/spa_session_secret.go).
#
# Proven to FAIL with consoleMustGate forced to false (the console and
# metrics answer 200) and with spaDevKeyRefusal returning nil (the backend
# starts).
#
# Prereqs (all fail loudly): a fresh sky-out/sky, go, curl.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKY="$ROOT/sky-out/sky"
if [ ! -x "$SKY" ]; then
  echo "prod-defaults-e2e: $SKY not found — run ./scripts/build.sh first." >&2
  exit 1
fi
source "$ROOT/scripts/lib/fresh-compiler.sh"
require_fresh_compiler "$SKY" "$ROOT"
source "$ROOT/scripts/lib/with-timeout.sh"
source "$ROOT/scripts/lib/require-tool.sh"
# SKY_LIVE_TESTS=skip is the one opt-out; it skips the whole gate, loudly.
require_tool go "install Go 1.26+ (https://go.dev/dl/)" || exit 0
require_tool curl "install curl" || exit 0

source "$ROOT/scripts/lib/gate-build-cache.sh"
_gc_compiler_hash "$SKY" >/dev/null
TMP="$(gate_e2e_dir "$ROOT" prod-defaults)"
BASE_PORT="${PROD_DEFAULTS_E2E_PORT:-9590}"
rm -rf "$TMP"
mkdir -p "$TMP"

stage() { # stage <name> <source-dir>
  rm -rf "$TMP/$1"
  mkdir -p "$TMP/$1"
  cp -Rf "$2/." "$TMP/$1/"
  rm -rf "$TMP/$1/.skyapp" "$TMP/$1/sky-out" "$TMP/$1/.skycache" "$TMP/$1/.skydata"
}

stage live "$ROOT/examples/09-live-counter"
stage api "$ROOT/rust/crates/sky/tests/fixtures/prod-defaults-api"
stage spa "$ROOT/rust/crates/sky/tests/fixtures/spa-session-revocation"

echo "==> building the Sky.Live app (--target web)"
with_timeout 1200 bash "$ROOT/scripts/lib/gate-build-cache.sh" build "$SKY" "$TMP/live" \
  --clean --artefact .skyapp/web -- build --target web src/Main.sky
echo "==> building the API server"
with_timeout 1200 bash "$ROOT/scripts/lib/gate-build-cache.sh" build "$SKY" "$TMP/api" \
  --clean --artefact sky-out -- build src/Main.sky
echo "==> building the Sky.Spa app (--target web:app)"
with_timeout 1200 bash "$ROOT/scripts/lib/gate-build-cache.sh" build "$SKY" "$TMP/spa" \
  --clean --artefact .split -- build --target web:app src/Main.sky

LIVE_BIN="$TMP/live/.skyapp/web/sky-out/app"
API_BIN="$TMP/api/sky-out/app"
SPA_BIN="$TMP/spa/.split/backend/sky-out/app"
for bin in "$LIVE_BIN" "$API_BIN" "$SPA_BIN"; do
  [ -x "$bin" ] || { echo "prod-defaults-e2e: app not built at $bin" >&2; exit 1; }
done

# The PIDs this script started, and only those, are stopped on exit.
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do
    [ -n "$p" ] && kill "$p" 2>/dev/null || true
  done
}
trap cleanup EXIT

# start <name> <binary> <port>: the app bound to all interfaces, ENV unset,
# nothing about the console, metrics or sessions configured. Variables are
# removed by name (`env -u`); the environment is never printed.
start() {
  local name="$1" bin="$2" port="$3"
  local dir="$TMP/$name"
  mkdir -p "$dir/data"
  (
    cd "$dir"
    exec env -u ENV -u SKY_ENV -u SKY_CONSOLE_AUTH -u SKY_CONSOLE_TOKEN -u SKY_ADMIN_TOKEN \
      -u SKY_METRICS_TOKEN -u SKY_CONSOLE_TOKEN_SECRET -u SKY_SPA_SESSION_SECRET \
      -u SKY_PUBLIC_URL -u SKY_TRUSTED_PROXIES -u SKY_ALLOWED_HOSTS \
      SKY_HOST=0.0.0.0 PORT="$port" SKY_LIVE_PORT="$port" PROD_DEFAULTS_PORT="$port" \
      SKY_DATA_DIR="$dir/data" SKY_DB_PATH="$dir/data/app.db" SKY_LIVE_STORE=memory \
      "$bin" >"$dir/server.log" 2>&1
  ) &
  PIDS+=("$!")
}

# wait_up <name> <port>: /_sky/healthz answers 200 within 60 s.
wait_up() {
  local name="$1" port="$2" i
  for i in $(seq 1 120); do
    if [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$port/_sky/healthz" || true)" = 200 ]; then
      return 0
    fi
    sleep 0.5
  done
  echo "prod-defaults-e2e: $name did not answer /_sky/healthz on port $port; its log:" >&2
  tail -40 "$TMP/$name/server.log" >&2
  return 1
}

rc=0
expect() { # expect <label> <want-status> <curl args...>
  local label="$1" want="$2"
  shift 2
  local got
  got="$(curl -s -o /dev/null -w '%{http_code}' "$@" || true)"
  if [ "$got" = "$want" ]; then
    echo "  ok    $label: $got"
  else
    echo "  FAIL  $label: $got, want $want" >&2
    rc=1
  fi
}

check_gated() { # check_gated <name> <port>
  local name="$1" port="$2" url="http://127.0.0.1:$2"
  echo "==> $name on 0.0.0.0:$port, ENV unset"
  expect "$name /_sky/healthz" 200 "$url/_sky/healthz"
  expect "$name /_sky/metrics" 401 "$url/_sky/metrics"
  expect "$name /_sky/console" 401 "$url/_sky/console"
  expect "$name /_sky/console/api/overview" 401 "$url/_sky/console/api/overview"
  expect "$name /_sky/metrics with a wrong bearer" 401 -H "Authorization: Bearer not-the-token" "$url/_sky/metrics"
}

LIVE_PORT="$BASE_PORT"
API_PORT=$((BASE_PORT + 1))
SPA_PORT=$((BASE_PORT + 2))

start live "$LIVE_BIN" "$LIVE_PORT"
start api "$API_BIN" "$API_PORT"
wait_up live "$LIVE_PORT" || rc=1
wait_up api "$API_PORT" || rc=1
check_gated live "$LIVE_PORT"
check_gated api "$API_PORT"
API="http://127.0.0.1:$API_PORT"
expect "api cross-site POST with a cookie" 403 -X POST -H "Content-Type: application/json" \
  -H "Cookie: session=abc" -H "Origin: https://evil.example" -H "Sec-Fetch-Site: cross-site" \
  --data '{}' "$API/api/save"
expect "api same-origin POST with a cookie" 200 -X POST -H "Content-Type: application/json" \
  -H "Cookie: session=abc" -H "Origin: $API" -H "Sec-Fetch-Site: same-origin" \
  --data '{}' "$API/api/save"

echo "==> Sky.Spa backend on 0.0.0.0:$SPA_PORT, ENV unset, no SKY_SPA_SESSION_SECRET"
start spa "$SPA_BIN" "$SPA_PORT"
SPA_PID="${PIDS[${#PIDS[@]}-1]}"
exited=""
for i in $(seq 1 120); do
  if ! kill -0 "$SPA_PID" 2>/dev/null; then
    exited=1
    break
  fi
  if [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$SPA_PORT/" || true)" != 000 ]; then
    break
  fi
  sleep 0.5
done
if [ -n "$exited" ]; then
  status=0
  wait "$SPA_PID" || status=$?
  if [ "$status" -ne 0 ] && grep -q "SKY_SPA_SESSION_SECRET" "$TMP/spa/server.log"; then
    echo "  ok    the Sky.Spa backend refused to start (exit $status) and named SKY_SPA_SESSION_SECRET"
  else
    echo "  FAIL  the Sky.Spa backend exited $status without naming SKY_SPA_SESSION_SECRET; its log:" >&2
    tail -20 "$TMP/spa/server.log" >&2
    rc=1
  fi
else
  echo "  FAIL  the Sky.Spa backend started (it answered on port $SPA_PORT) with no session secret, ENV unset, off loopback" >&2
  tail -20 "$TMP/spa/server.log" >&2
  rc=1
fi

if [ "$rc" -ne 0 ]; then
  echo "prod-defaults-e2e: FAIL — an app deployed with no configuration did not get the v0.33.0 defaults (see above)." >&2
  exit 1
fi
echo "prod-defaults-e2e: PASS — with ENV unset on 0.0.0.0 the console and metrics need a login, a cross-site cookie POST to an API route is refused, and a Sky.Spa backend with no session secret does not start."
rm -rf "$TMP"
