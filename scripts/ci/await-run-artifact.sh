#!/usr/bin/env bash
# Wait until an artifact of THIS workflow run exists, then return.
#
# Why: a release job that proves gates reads the `reuse-proofs-<attempt>`
# artifact. With `needs: reuse-proofs` the job is created only when that job
# ends, so it joins the end of the runner queue behind every job created at
# minute 0. In release run 52210917791 the proving jobs were created at 0.7 min
# and started at 6.6 to 11.3 min (gate-emit-diff ran 8.8 to 19.6, the
# on-device leg 2.8 to 19.9), which set the run's wall time. Without the
# `needs`, the job starts with the others, does its own set-up (2 to 4 min),
# and waits here, usually not at all: reuse-proofs takes under a minute.
#
# It reads only this run's artifact list (one API call every 5 s). It fails,
# loudly and with the reason, when the artifact does not appear in the bound:
# the job's next step (actions/download-artifact) needs it.
#
# Usage: await-run-artifact.sh <artifact-name> [<minutes>]
#        (needs GH_TOKEN with actions: read, GITHUB_REPOSITORY, GITHUB_RUN_ID)
set -euo pipefail
name="${1:?usage: await-run-artifact.sh <artifact-name> [<minutes>]}"
minutes="${2:-20}"
repo="${GITHUB_REPOSITORY:?}"
run="${GITHUB_RUN_ID:?}"
case "$name" in *[!A-Za-z0-9._-]*) echo "await-run-artifact: bad name '$name'" >&2; exit 2 ;; esac
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../lib/with-timeout.sh
source "$ROOT/scripts/lib/with-timeout.sh"

deadline=$(($(date +%s) + minutes * 60))
waited=0
while :; do
    n=$(with_timeout 30 gh api "repos/$repo/actions/runs/$run/artifacts?name=$name&per_page=1" --jq '.total_count' 2>/dev/null || echo "?")
    if [ "$n" != "?" ] && [ "$n" -gt 0 ] 2>/dev/null; then
        echo "await-run-artifact: '$name' is ready (waited ${waited} s)"
        exit 0
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
        echo "::error::await-run-artifact: run $run has no artifact '$name' after $minutes min (last answer: $n). The job that uploads it did not finish; see its log." >&2
        exit 1
    fi
    sleep 5
    waited=$((waited + 5))
done
