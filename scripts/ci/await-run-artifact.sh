#!/usr/bin/env bash
# Wait until an artifact of THIS workflow run exists, then return.
#
# Why: a release job that proves gates reads the `reuse-proofs` artifact. With `needs: reuse-proofs` the job is created only when that job
# ends, so it joins the end of the runner queue behind every job created at
# minute 0. In release run 52210917791 the proving jobs were created at 0.7 min
# and started at 6.6 to 11.3 min (gate-emit-diff ran 8.8 to 19.6, the
# on-device leg 2.8 to 19.9), which set the run's wall time. Without the
# `needs`, the job starts with the others, does its own set-up (2 to 4 min),
# and waits here, usually not at all: reuse-proofs takes under a minute.
#
# It reads only this run's artifact list and job list. It fails, loudly and
# with the reason, when the artifact does not appear in the bound: the job's
# next step (actions/download-artifact) needs it.
#
# It also stops at once when the job that uploads the artifact (<job>, by
# default `reuse-proofs`) has finished without it (failed, cancelled or
# skipped, or succeeded in an earlier attempt of a re-run), so a failed
# reuse-proofs does not hold every proving job for the whole bound.
#
# Usage: await-run-artifact.sh <artifact-name> [<minutes>] [<job>]
#        (needs GH_TOKEN with actions: read, GITHUB_REPOSITORY, GITHUB_RUN_ID)
set -euo pipefail
name="${1:?usage: await-run-artifact.sh <artifact-name> [<minutes>]}"
minutes="${2:-10}"
job="${3:-reuse-proofs}"
repo="${GITHUB_REPOSITORY:?}"
run="${GITHUB_RUN_ID:?}"
case "$name" in *[!A-Za-z0-9._-]*) echo "await-run-artifact: bad name '$name'" >&2; exit 2 ;; esac
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../lib/with-timeout.sh
source "$ROOT/scripts/lib/with-timeout.sh"

# The request budget: GITHUB_TOKEN allows about 1,000 API requests an hour per
# repository, shared by every run. About 24 release jobs may wait here at once.
# In the usual case each makes one call: the job's own set-up (2 to 4 min)
# outlasts reuse-proofs (under a minute). Otherwise the uploader's job id is
# looked up once (the run's job list, 2 pages), and then each poll is two
# calls: the artifact and that one job. Polls are 30 to 39 s apart while the
# uploader runs and 90 to 99 s while it is still queued. The whole wait is
# bounded: <minutes> once the uploader runs (or its state cannot be read), 20
# min more while it is queued. Worst case per check: about 24 x (2 + 2 x 13)
# = 670 calls, once.
artifact_count() {
    with_timeout 30 "${GH:-gh}" api "repos/$repo/actions/runs/$run/artifacts?name=$name&per_page=1" --jq '.total_count' 2>/dev/null || echo "?"
}
job_id() {
    with_timeout 30 "${GH:-gh}" api --paginate "repos/$repo/actions/runs/$run/jobs?filter=latest&per_page=100" \
        --jq ".jobs[] | select(.name == \"$job\") | .id" 2>/dev/null | head -1 || true
}
job_state() { # job_state <id>
    with_timeout 30 "${GH:-gh}" api "repos/$repo/actions/jobs/$1" --jq '"\(.status)/\(.conclusion)"' 2>/dev/null || true
}
start=$(date +%s)
deadline=$((start + minutes * 60))
queued_until=$((start + ${AWAIT_QUEUED_MAX_MIN:-20} * 60))
id=""
while :; do
    n=$(artifact_count)
    if [ "$n" != "?" ] && [ "$n" -gt 0 ] 2>/dev/null; then
        echo "await-run-artifact: '$name' is ready (waited $(($(date +%s) - start)) s)"
        exit 0
    fi
    [ -n "$id" ] || id=$(job_id)
    state=""
    [ -z "$id" ] || state=$(job_state "$id")
    case "$state" in
        completed/*)
            # The uploader is done. One more look, then fail at once.
            sleep "${AWAIT_SHORT_SLEEP:-5}"
            n=$(artifact_count)
            if [ "$n" != "?" ] && [ "$n" -gt 0 ] 2>/dev/null; then echo "await-run-artifact: '$name' is ready"; exit 0; fi
            echo "::error::await-run-artifact: job '$job' of run $run is $state, and there is no artifact '$name'; see its log." >&2
            exit 1 ;;
        queued/* | waiting/* | pending/*)
            # No runner yet: wait slowly, up to the queued bound.
            if [ "$(date +%s)" -ge "$queued_until" ]; then
                echo "::error::await-run-artifact: job '$job' of run $run is still $state after ${AWAIT_QUEUED_MAX_MIN:-20} min; no artifact '$name'." >&2
                exit 1
            fi
            deadline=$(($(date +%s) + minutes * 60))
            sleep "${AWAIT_SLEEP:-$((90 + RANDOM % 10))}"
            continue ;;
    esac
    if [ "$(date +%s)" -ge "$deadline" ]; then
        echo "::error::await-run-artifact: run $run has no artifact '$name' after $minutes min (job '$job': ${state:-not found}, last answer: $n); see its log." >&2
        exit 1
    fi
    sleep "${AWAIT_SLEEP:-$((30 + RANDOM % 10))}"
done
