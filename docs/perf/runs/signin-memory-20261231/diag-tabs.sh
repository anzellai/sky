#!/usr/bin/env bash
# Per-tab breakdown of a Sky.Live (--target web) app: live heap after a forced
# GC (the leak probe) with 0 and with N signed-in tabs, and the heap profile
# by allocation site. Dev mode (the probe is never mounted in production).
# Usage: diag-tabs.sh <label> <app binary> [extra env...]
set -euo pipefail
LABEL="$1"; BIN="$2"; shift 2
CMP="${CMP:?the comparison checkout (tools/, sky-app/)}"
HERE="${HERE:-$PWD}"
TABS="${TABS:-20}"
dir="$HERE/diag-$LABEL"; rm -rf "$dir" 2>/dev/null || true; mkdir -p "$dir"
[ -n "${DB_FROM:-}" ] && cp -f "$DB_FROM"/taskboard.db* "$dir/"
TOK="$(openssl rand -hex 32)"
cold=$(env "$@" ENV=development SKY_CONSOLE_AUTH=off SKY_LEAK_PROBE_TOKEN="$TOK" SKY_HOST=127.0.0.1 SKY_LIVE_PORT=8121 PORT=8121 TASKBOARD_SECRET="$(openssl rand -hex 32)" \
  node "$CMP/tools/coldstart.mjs" http://127.0.0.1:8121/ "$dir/server.log" "$dir" -- "$BIN")
pid=$(node -e "console.log(JSON.parse(process.argv[1]).pid)" "$cold"); sleep 3
probe() { curl -s -H "Authorization: Bearer $TOK" "http://127.0.0.1:8121/_sky/leak-probe$1"; }
probe "" > "$dir/probe0.json"; rss0=$(ps -o rss= -p "$pid")
rm -f "$dir/hold"; HOLD_FILE="$dir/hold" node "$CMP/tools/live-wasm.mjs" http://127.0.0.1:8121 "$TABS" "d$LABEL$RANDOM" > "$dir/live.json" 2>"$dir/live.err" & lp=$!
while [ ! -f "$dir/hold" ] && kill -0 "$lp" 2>/dev/null; do sleep 0.3; done
sleep 1; rssN=$(ps -o rss= -p "$pid")
probe "?heap=1" > "$dir/probeN.json"; rssNgc=$(ps -o rss= -p "$pid")
rm -f "$dir/hold"; wait "$lp" || true
kill "$pid"; while kill -0 "$pid" 2>/dev/null; do sleep 0.1; done
node - "$dir" "$TABS" "$rss0" "$rssN" "$rssNgc" <<'JS'
const fs = require("fs"); const [dir, tabs, rss0, rssN, rssNgc] = process.argv.slice(2);
const p0 = JSON.parse(fs.readFileSync(dir + "/probe0.json")), pN = JSON.parse(fs.readFileSync(dir + "/probeN.json"));
const mb = (b) => +(b / 1048576).toFixed(2);
// Heap profile (debug=1): "inuse_objects: inuse_bytes [alloc_objects: alloc_bytes] @ ..." then "#\t0x.. func+0x.. file:line" frames.
const cats = { "session model": /Main_|RecordUpdate|Codec|decode|Decode|liveInitSession|initModel|Board_|Data_|Api_/, "kept view tree": /VNode|vnode|render|Render|Ui_|Html_|diff|Diff|layout|Layout|element/i, "SSE / connection buffers": /bufio|net\/http|sse|SSE|tls|conn|Conn/, "session store copy": /store|Store|snapshot|Snapshot|gob|json\.Marshal|encode|Encode/ };
const sums = {}; let total = 0;
const lines = pN.heap.split("\n"); let cur = null;
const flush = () => { if (!cur) return; total += cur.bytes; let c = "other"; for (const f of cur.frames) { const hit = Object.entries(cats).find(([, re]) => re.test(f)); if (hit) { c = hit[0]; break; } } sums[c] = (sums[c] || 0) + cur.bytes; (cur.top = cur.frames.slice(0, 3).join(" < ")); tops.push(cur); };
const tops = [];
for (const l of lines) {
  const m = l.match(/^(\d+): (\d+) \[/); if (m) { flush(); cur = { bytes: Number(m[2]), frames: [] }; continue; }
  const f = l.match(/^#\s+0x[0-9a-f]+\s+(\S+)/); if (f && cur) cur.frames.push(f[1].replace(/^sky-app\/rt\./, "rt."));
}
flush();
const perTab = (pN.heapAlloc ?? pN.HeapAlloc ?? 0) - (p0.heapAlloc ?? p0.HeapAlloc ?? 0);
const out = { tabs: Number(tabs), rss0_mb: mb(rss0 * 1024), rss_tabs_mb: mb(rssN * 1024), rss_tabs_after_gc_mb: mb(rssNgc * 1024),
  per_tab_rss_mb: mb((rssN - rss0) * 1024 / tabs), live_heap0_mb: mb(p0.heapAlloc ?? p0.HeapAlloc), live_heap_tabs_mb: mb(pN.heapAlloc ?? pN.HeapAlloc),
  per_tab_live_heap_mb: mb(perTab / tabs), profile_inuse_mb: mb(total),
  per_tab_by_part_mb: Object.fromEntries(Object.entries(sums).map(([k, v]) => [k, mb(v / tabs)])),
  top_sites: tops.sort((a, b) => b.bytes - a.bytes).slice(0, 12).map((t) => [mb(t.bytes), t.top]) };
fs.writeFileSync(dir + "/breakdown.json", JSON.stringify(out, null, 1)); console.log(JSON.stringify(out, null, 1));
JS
