#!/usr/bin/env bash
#
# Every exception to a supply-chain scanner carries a reason and an expiry
# date, and this fails once a date has passed (v0.32.6, P1a).
#
#   osv-scanner.toml   [[IgnoredVulns]]: `id`, `reason`, `effectiveUntil` (a
#                      date; the older spelling `ignoreUntil` is read too).
#                      govulncheck reads the same list.
#   rust/deny.toml     [advisories] ignore: tables `{ id, reason }` whose reason
#                      starts `expires YYYY-MM-DD:`. A bare id string has no
#                      reason or date and fails.
#
# An entry with no reason, no date, an unreadable date, or a date before today
# (UTC) fails the check. Renewing an entry is a reviewed change: write the new
# date and say why the exception still holds.
#
# Usage: advisory-expiry-check.sh [--osv FILE] [--deny FILE] [--today YYYY-MM-DD]
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OSV="$ROOT/osv-scanner.toml"
DENY="$ROOT/rust/deny.toml"
TODAY="$(date -u +%Y-%m-%d)"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --osv) OSV="$2"; shift 2 ;;
    --deny) DENY="$2"; shift 2 ;;
    --today) TODAY="$2"; shift 2 ;;
    *) echo "advisory-expiry-check.sh: unknown argument $1" >&2; exit 2 ;;
  esac
done

# tomllib needs Python 3.11 or newer. Stock macOS python3 is 3.9, so pick the
# first interpreter that has it, and fail naming the need if none does.
PY_BIN=""
for cand in "${PYTHON:-}" python3 python3.13 python3.12 python3.11 /opt/homebrew/bin/python3; do
  [ -n "$cand" ] || continue
  if command -v "$cand" >/dev/null 2>&1 && "$cand" -I -c 'import tomllib' >/dev/null 2>&1; then
    PY_BIN="$cand"; break
  fi
done
if [ -z "$PY_BIN" ]; then
  echo "advisory-expiry-check.sh: needs Python 3.11 or newer (tomllib); set PYTHON to one" >&2
  exit 1
fi
"$PY_BIN" -I - "$OSV" "$DENY" "$TODAY" <<'PY'
import datetime, re, sys, tomllib
osv_path, deny_path, today_s = sys.argv[1:4]
today = datetime.date.fromisoformat(today_s)
bad, n = [], 0

def as_date(v):
    if isinstance(v, datetime.datetime):
        return v.date()
    if isinstance(v, datetime.date):
        return v
    if isinstance(v, str):
        return datetime.date.fromisoformat(v[:10])
    raise ValueError(repr(v))

with open(osv_path, "rb") as f:
    osv = tomllib.load(f)
for e in osv.get("IgnoredVulns", []):
    n += 1
    vid = e.get("id", "<no id>")
    if not str(e.get("reason", "")).strip():
        bad.append("%s: %s has no reason" % (osv_path, vid))
    until = e.get("effectiveUntil", e.get("ignoreUntil"))
    if until is None:
        bad.append("%s: %s has no effectiveUntil date" % (osv_path, vid))
        continue
    try:
        d = as_date(until)
    except ValueError:
        bad.append("%s: %s has an unreadable effectiveUntil" % (osv_path, vid))
        continue
    if d < today:
        bad.append("%s: %s expired on %s" % (osv_path, vid, d))

with open(deny_path, "rb") as f:
    deny = tomllib.load(f)
for e in deny.get("advisories", {}).get("ignore", []):
    n += 1
    if not isinstance(e, dict):
        bad.append("%s: %r has no reason or expiry (write { id, reason = \"expires YYYY-MM-DD: ...\" })" % (deny_path, e))
        continue
    vid = e.get("id", e.get("crate", "<no id>"))
    m = re.match(r"\s*expires (\d{4}-\d{2}-\d{2}):\s*\S", str(e.get("reason", "")))
    if not m:
        bad.append("%s: %s reason does not start `expires YYYY-MM-DD: <why>`" % (deny_path, vid))
        continue
    d = datetime.date.fromisoformat(m.group(1))
    if d < today:
        bad.append("%s: %s expired on %s" % (deny_path, vid, d))

if bad:
    for b in bad:
        print("::error::advisory-expiry-check: " + b)
    sys.exit(1)
print("advisory-expiry-check: %d exception(s), each with a reason and a date on or after %s" % (n, today))
PY
