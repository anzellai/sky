#!/usr/bin/env bash
# Offline contract test of scripts/ci/await-run-artifact.sh, with a stub `gh`
# (GH=<stub>) that answers from a script of replies, one per call.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cat >"$tmp/gh" <<'STUB'
#!/usr/bin/env bash
# Replies: lines "artifacts N" and "jobs STATE", consumed by kind in order.
kind=jobs
case "$*" in *"/artifacts?"*) kind=artifacts ;; *"/runs/"*"/jobs?"*) echo 7; exit 0 ;; esac
n=$(cat "$STUB_DIR/$kind.n" 2>/dev/null || echo 0)
n=$((n + 1)); echo "$n" >"$STUB_DIR/$kind.n"
line=$(grep "^$kind " "$STUB_DIR/replies" | sed -n "${n}p")
[ -n "$line" ] || line=$(grep "^$kind " "$STUB_DIR/replies" | tail -1)
echo "${line#* }"
STUB
chmod +x "$tmp/gh"
fails=0
case_() { # case_ <name> <want-exit> <minutes> <replies...>; FLAG=--or-none, WANT_FOUND=true|false|""
    local name="$1" want="$2" minutes="$3"; shift 3
    rm -f "$tmp"/*.n "$tmp/output"; printf '%s\n' "$@" >"$tmp/replies"
    set +e
    STUB_DIR="$tmp" GH="$tmp/gh" AWAIT_QUEUED_MAX_MIN="${AWAIT_QUEUED_MAX_MIN:-20}" AWAIT_SLEEP=0 AWAIT_SHORT_SLEEP=0 \
        GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=1 GITHUB_OUTPUT="$tmp/output" \
        bash "$HERE/await-run-artifact.sh" ${FLAG:-} "${ART:-reuse-proofs}" "$minutes" >"$tmp/out" 2>&1
    got=$?
    set -e
    out=$(cat "$tmp/output" 2>/dev/null || true)
    wantout="${WANT_FOUND:+found=$WANT_FOUND}"
    if [ "$got" = "$want" ] && [ "$out" = "$wantout" ]; then echo "ok   $name"; else echo "FAIL $name: exit $got, want $want; output '$out', want '$wantout'"; cat "$tmp/out"; fails=$((fails + 1)); fi
}
# The case the script exists for: the uploader is still running at the first
# poll (this once died on an unbound `deadline` under `set -u`).
WANT_FOUND=true case_ "running-then-ready" 0 10 "artifacts 0" "artifacts 1" "jobs in_progress/null"
WANT_FOUND=true case_ "ready-at-once" 0 10 "artifacts 1"
WANT_FOUND=true case_ "queued-then-ready" 0 10 "artifacts 0" "artifacts 0" "artifacts 1" "jobs queued/null" "jobs in_progress/null"
case_ "uploader-failed" 1 10 "artifacts 0" "jobs completed/failure"
case_ "green-earlier-attempt-no-artifact" 1 10 "artifacts 0" "jobs completed/success"
case_ "state-unreadable-times-out" 1 0 "artifacts ?" "jobs "
# A uploader stuck in the queue is bounded too (AWAIT_QUEUED_MAX_MIN=0).
AWAIT_QUEUED_MAX_MIN=0 case_ "queued-forever-is-bounded" 1 10 "artifacts 0" "jobs queued/null"
# --or-none: a queued uploader past the bound lets the job go on without the
# artifact (found=false), so waiters do not hold runners the uploader needs.
# A finished uploader with no artifact still fails, and a found one says so.
AWAIT_QUEUED_MAX_MIN=0 FLAG=--or-none WANT_FOUND=false case_ "or-none-queued-goes-on" 0 10 "artifacts 0" "jobs queued/null"
FLAG=--or-none WANT_FOUND=false case_ "or-none-state-unreadable-goes-on" 0 0 "artifacts ?" "jobs "
FLAG=--or-none WANT_FOUND=true case_ "or-none-ready" 0 10 "artifacts 0" "artifacts 1" "jobs queued/null"
FLAG=--or-none case_ "or-none-uploader-failed" 1 10 "artifacts 0" "jobs completed/failure"
grep -q "is completed/failure, and there is no artifact" "$tmp/out" || { echo "FAIL or-none-uploader-failed: not the uploader error"; fails=$((fails + 1)); }
# --after-job: an artifact that exists while the named job still runs (an
# earlier attempt's copy) is not used; only a green finished job's counts.
FLAG=--after-job ART=sky-linux-x64 WANT_FOUND=true case_ "after-job-ignores-an-earlier-copy" 0 10 "artifacts 1" "jobs in_progress/null" "jobs in_progress/null" "jobs completed/success"
n=$(cat "$tmp/jobs.n" 2>/dev/null || echo 0); [ "$n" -ge 3 ] || { echo "FAIL after-job-ignores-an-earlier-copy: returned before the job finished ($n job calls)"; fails=$((fails + 1)); }
FLAG=--after-job ART=sky-linux-x64 case_ "after-job-red-leg-fails" 1 10 "artifacts 1" "jobs completed/failure"
FLAG=--after-job ART=sky-linux-x64 case_ "after-job-green-leg-no-artifact-fails" 1 10 "artifacts 0" "jobs completed/success"
# --or-none is accepted only as the first argument and is not a name.
FLAG=--or-none WANT_FOUND=true case_ "or-none-is-not-the-name" 0 10 "artifacts 1"
grep -q "'reuse-proofs' is ready" "$tmp/out" || { echo "FAIL or-none-is-not-the-name"; fails=$((fails + 1)); }
[ "$fails" -eq 0 ] && echo "await-run-artifact: all cases pass"
exit "$fails"
