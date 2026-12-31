#!/usr/bin/env bash
# The Sky part of sky-compare/measure.sh (same load.mjs, the same live tabs,
# the same RSS sampling), for one target and one sky binary.
# Run it under the heavy lock (it builds): lockf -k heavy.lock measure-sky.sh ...
# Usage: measure-sky.sh <label> <target web|web:app> <sky-binary> [extra env...]
set -euo pipefail
LABEL="$1"; TARGET="$2"; SKYBIN="$3"; shift 3
CMP="${CMP:?the comparison checkout (tools/, sky-app/)}"
HERE="${HERE:-$PWD}"
RUNS="${RUNS:-3}"; USERS="${USERS:-50}"; TABS="${TABS:-20}"
LOCK="${LOCK:-/tmp/heavy.lock}"
export GOTOOLCHAIN=go1.27.5
SECRET="$(openssl rand -hex 32)"
APPDIR="$HERE/app-${APP_LABEL:-$LABEL}"; mkdir -p "$APPDIR"
if [ -z "${SKIP_BUILD:-}" ]; then
SRC="${APP_SRC:-$CMP/sky-app}"
rsync -a --delete --exclude sky-out --exclude .skyapp --exclude '*.db*' --exclude .split --exclude run "$SRC/" "$APPDIR/"
(cd "$APPDIR" && "$SKYBIN" build --target "$TARGET" src/Main.sky > "$HERE/build-$LABEL.log" 2>&1)
fi
case "$TARGET" in
  web) BIN="$APPDIR/.skyapp/web/sky-out/app" ;;
  *) BIN="$APPDIR/.skyapp/web-app/.split/backend/sky-out/app" ;;
esac
[ -x "$BIN" ] || { echo "no binary for $TARGET"; ls -R "$APPDIR" | head -40; exit 1; }
echo "binary: $BIN"
# A Sky.Spa backend serves its client from ../frontend/dist, relative to its
# working directory (each run's raw dir under $HERE).
[ "$TARGET" = web ] || ln -sfn "$APPDIR/.skyapp/web-app/.split/frontend" "$HERE/frontend"
OUT="$HERE/$LABEL.jsonl"; : > "$OUT"
rss_kb() { local total=0 p; for p in "$1" $(pgrep -P "$1" || true); do total=$((total + $(ps -o rss= -p "$p" 2>/dev/null || echo 0))); done; echo "$total"; }
start() { env "$@" ENV=production SKY_CONSOLE_AUTH=off SKY_HOST=127.0.0.1 SKY_LIVE_PORT=8101 PORT=8101 TASKBOARD_SECRET="$SECRET" \
  node "$CMP/tools/coldstart.mjs" http://127.0.0.1:8101/ "$dir/server.log" "$dir" -- "$BIN"; }
# macOS: ps RSS keeps pages a process has returned (MADV_FREE_REUSABLE); the
# kernel's phys_footprint does not. Reported beside RSS, in KB.
fp_kb() { footprint -p "$1" 2>/dev/null | awk '/phys_footprint:/ {v=$2; u=$3; if (u=="KB") print v; else if (u=="MB") print v*1024; else if (u=="GB") print v*1048576; exit}'; }
pid_of() { node -e "console.log(JSON.parse(process.argv[1]).pid)" "$1"; }
for run in $(seq 1 "$RUNS"); do
  dir="$HERE/raw-$LABEL-$run"; rm -rf "$dir" 2>/dev/null || true; mkdir -p "$dir"
  pid=$(pid_of "$(start "$@")"); sleep 3; idle=$(rss_kb "$pid")
  ( peak=0; while kill -0 "$pid" 2>/dev/null; do r=$(rss_kb "$pid"); [ "$r" -gt "$peak" ] && peak=$r && echo "$peak" >| "$dir/peak"; sleep 0.1; done ) & sampler=$!
  node "$CMP/tools/load.mjs" http://127.0.0.1:8101 "$USERS" "$LABEL$run" > "$dir/load.json"
  kill "$sampler" 2>/dev/null || true; wait "$sampler" 2>/dev/null || true
  sleep 1; after=$(rss_kb "$pid"); afterfp=$(fp_kb "$pid"); sleep 14; after15=$(rss_kb "$pid"); after15fp=$(fp_kb "$pid"); peak=$(cat "$dir/peak" 2>/dev/null || echo 0)
  kill "$pid"; while kill -0 "$pid" 2>/dev/null; do sleep 0.1; done
  pid=$(pid_of "$(start "$@")"); sleep 3; idle2=$(rss_kb "$pid"); idle2fp=$(fp_kb "$pid")
  rm -f "$dir/hold"; HOLD_FILE="$dir/hold" node "$CMP/tools/live-wasm.mjs" http://127.0.0.1:8101 "$TABS" "$LABEL$run" > "$dir/live.json" & lp=$!
  while [ ! -f "$dir/hold" ] && kill -0 "$lp" 2>/dev/null; do sleep 0.3; done
  sleep 1; tabs_rss=$(rss_kb "$pid"); tabsfp=$(fp_kb "$pid"); idle2fp=${idle2fp:-0}; rm -f "$dir/hold"; wait "$lp" || true
  kill "$pid"; while kill -0 "$pid" 2>/dev/null; do sleep 0.1; done
  echo "{\"run\":$run,\"idle_kb\":$idle,\"peak_kb\":$peak,\"after_load_kb\":$after,\"after_load_15s_kb\":$after15,\"idle_before_tabs_kb\":$idle2,\"tabs_kb\":$tabs_rss,\"after_load_fp_kb\":${afterfp:-0},\"after_load_15s_fp_kb\":${after15fp:-0},\"idle_before_tabs_fp_kb\":${idle2fp:-0},\"tabs_fp_kb\":${tabsfp:-0},\"load\":$(cat "$dir/load.json"),\"live\":$(cat "$dir/live.json")}" >> "$OUT"
  echo "run $run done"; sleep 2
done
node -e '
const rows=require("fs").readFileSync(process.argv[1],"utf8").trim().split("\n").map(JSON.parse);
const med=(f)=>{const s=rows.map(f).sort((a,b)=>a-b);return s[Math.floor(s.length/2)];};
const mb=(k)=>+(k/1024).toFixed(1);
const tabs=Number(process.argv[2]);
console.log(JSON.stringify({label:process.argv[3],idle_mb:mb(med(r=>r.idle_kb)),peak_mb:mb(med(r=>r.peak_kb)),after_load_mb:mb(med(r=>r.after_load_kb)),after_load_15s_mb:mb(med(r=>r.after_load_15s_kb)),tabs_mb:mb(med(r=>r.tabs_kb)),after_load_fp_mb:mb(med(r=>r.after_load_fp_kb||0)),after_load_15s_fp_mb:mb(med(r=>r.after_load_15s_fp_kb||0)),tabs_fp_mb:mb(med(r=>r.tabs_fp_kb||0)),per_tab_fp_mb:+(med(r=>((r.tabs_fp_kb||0)-(r.idle_before_tabs_fp_kb||0))/tabs)/1024).toFixed(2),per_tab_mb:+(med(r=>(r.tabs_kb-r.idle_before_tabs_kb)/tabs)/1024).toFixed(2),signup_p95_ms:med(r=>r.load.latency_ms.signup.p95),failed:rows.reduce((a,r)=>a+(r.load.errors??0),0),all_seen:rows.every(r=>r.live.all_seen),wasm_mb_per_tab:med(r=>r.live.wasm_mb_per_tab??0),js_heap_mb_per_tab:med(r=>r.live.js_heap_mb_per_tab??0)}));
' "$OUT" "$TABS" "$LABEL" | tee "$HERE/$LABEL.summary.json"
