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
case_() { # case_ <name> <want-exit> <minutes> <replies...>
    local name="$1" want="$2" minutes="$3"; shift 3
    rm -f "$tmp"/*.n; printf '%s\n' "$@" >"$tmp/replies"
    set +e
    STUB_DIR="$tmp" GH="$tmp/gh" AWAIT_QUEUED_MAX_MIN="${AWAIT_QUEUED_MAX_MIN:-20}" AWAIT_SLEEP=0 AWAIT_SHORT_SLEEP=0 \
        GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=1 \
        bash "$HERE/await-run-artifact.sh" reuse-proofs "$minutes" >"$tmp/out" 2>&1
    got=$?
    set -e
    if [ "$got" = "$want" ]; then echo "ok   $name"; else echo "FAIL $name: exit $got, want $want"; cat "$tmp/out"; fails=$((fails + 1)); fi
}
# The case the script exists for: the uploader is still running at the first
# poll (this once died on an unbound `deadline` under `set -u`).
case_ "running-then-ready" 0 10 "artifacts 0" "artifacts 1" "jobs in_progress/null"
case_ "ready-at-once" 0 10 "artifacts 1"
case_ "queued-then-ready" 0 10 "artifacts 0" "artifacts 0" "artifacts 1" "jobs queued/null" "jobs in_progress/null"
case_ "uploader-failed" 1 10 "artifacts 0" "jobs completed/failure"
case_ "green-earlier-attempt-no-artifact" 1 10 "artifacts 0" "jobs completed/success"
case_ "state-unreadable-times-out" 1 0 "artifacts ?" "jobs "
# A uploader stuck in the queue is bounded too (AWAIT_QUEUED_MAX_MIN=0).
AWAIT_QUEUED_MAX_MIN=0 case_ "queued-forever-is-bounded" 1 10 "artifacts 0" "jobs queued/null"
[ "$fails" -eq 0 ] && echo "await-run-artifact: all cases pass"
exit "$fails"
