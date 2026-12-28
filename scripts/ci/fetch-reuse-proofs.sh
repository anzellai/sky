#!/usr/bin/env bash
# Download the falsifier proof ledgers that earlier release checks of this
# repository recorded, as CANDIDATES for `harness --verify-falsifiers --reuse
# --reuse-from <dir>`. A candidate proves nothing by where it came from: the
# harness carries a record only when its full input digest (the gate's own
# inputs, the shared verdict tree, the environment and the toolchain) equals
# this checkout's exactly (`decide_reuse`, harness/mod.rs).
#
# Used by every release job that proves gates, on a dispatched check only. A
# tag run and a cold dispatch never call it (`workflows_parse::
# the_tag_run_proves_every_gate_cold`), and the nightly never reuses.
#
# What it reads: the last $SKY_REUSE_RUNS (default 12) COMPLETED runs of
# release.yml in this repository (never a fork: a fork cannot dispatch
# release.yml, and runs whose head repository is another one are skipped),
# not this run. Of each, only artifacts named `falsifier-proofs-*` (one JSON
# ledger each), never a binary. It writes `<dir>/<run>-<artifact>/*.json`.
#
# It never fails the job: no candidates means every gate is proven in this
# run, which is the safe direction. Each download is bounded.
#
# Usage: fetch-reuse-proofs.sh <dir>   (needs GH_TOKEN with actions: read)
set -uo pipefail
out="${1:?usage: fetch-reuse-proofs.sh <dir>}"
repo="${GITHUB_REPOSITORY:?}"
this_run="${GITHUB_RUN_ID:-0}"
runs="${SKY_REUSE_RUNS:-12}"
mkdir -p "$out"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../lib/with-timeout.sh
source "$ROOT/scripts/lib/with-timeout.sh"

list=$(with_timeout 60 gh api "repos/$repo/actions/workflows/release.yml/runs?status=completed&per_page=$runs" \
    --jq ".workflow_runs[] | select(.id != $this_run) | select(.head_repository.full_name == \"$repo\") | .id" 2>/dev/null) || {
    echo "fetch-reuse-proofs: cannot list release runs; no candidates (every gate is proven here)"
    exit 0
}
# One "<run> <id> <name>" line per candidate artifact, then 16 downloads at once.
jobs_file="$out/.list"
: >"$jobs_file"
for run in $list; do
    with_timeout 30 gh api "repos/$repo/actions/runs/$run/artifacts?per_page=100" \
        --jq ".artifacts[] | select(.expired == false) | select(.name | startswith(\"falsifier-proofs-\")) | \"$run \\(.id) \\(.name)\"" \
        >>"$jobs_file" 2>/dev/null || true
done
fetch_one() {
    run="$1" id="$2" name="$3"
    case "$name" in *[!A-Za-z0-9._-]*) return 0 ;; esac
    dir="$OUT/$run-$name"
    mkdir -p "$dir"
    if with_timeout 30 gh api "repos/$REPO/actions/artifacts/$id/zip" >"$dir/a.zip" 2>/dev/null; then
        unzip -q -o "$dir/a.zip" '*.json' -d "$dir" 2>/dev/null || true
    fi
    rm -f "$dir/a.zip"
}
export OUT="$out" REPO="$repo"
# The workers are fresh shells: they get the shim and the worker by export.
export -f with_timeout _sky_with_timeout_resolve _sky_with_timeout_which fetch_one
export _SKY_WITH_TIMEOUT_PERL_PROG SKY_WITH_TIMEOUT_KILL_AFTER
xargs -P 16 -L 1 bash -c 'fetch_one "$@"' _ <"$jobs_file" || true
n=$(find "$out" -name '*.json' -type f | wc -l | tr -d ' ')
rm -f "$jobs_file"
echo "fetch-reuse-proofs: $n candidate ledger(s) from earlier release checks in $out"
exit 0
