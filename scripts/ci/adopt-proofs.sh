#!/usr/bin/env bash
# Lay the proofs a release run took into the tree, by hand.
#
#   scripts/ci/adopt-proofs.sh <run-id>
#
# A release run's `suite-verdict` job checks every gate's falsifier proof from
# the proofs of that same run (`xtask harness --assemble`), and uploads the
# merged result as the `falsifier-proofs-merged` artifact: the committed
# docs/coverage/falsifier-proofs.json with that run's proofs laid over it, and
# the coverage ledger regenerated over them. A tag run opens the pull request
# itself (release.yml `record-proofs`). For a dispatched run, this script
# downloads the artifact into docs/coverage/ so you can review and commit it.
# The release never reads the committed ledger; it is kept for local
# incremental `--verify-falsifiers` runs and for `coverage-ledger`.
set -euo pipefail

if [ $# -ne 1 ] || ! [[ "$1" =~ ^[0-9]+$ ]]; then
  echo "usage: $0 <release-run-id>" >&2
  exit 2
fi
run_id="$1"
repo="${SKY_REPO:-anzellai/sky}"
root="$(git rev-parse --show-toplevel)"
work="$(mktemp -d "${TMPDIR:-/tmp}/sky-adopt-proofs.XXXXXX")"
trap 'rm -f "$work"/* 2>/dev/null; rmdir "$work" 2>/dev/null || true' EXIT

gh run download "$run_id" -R "$repo" -n falsifier-proofs-merged -D "$work"
for f in falsifier-proofs.json ledger.json ledger.md; do
  if [ ! -f "$work/$f" ]; then
    echo "adopt-proofs: the artifact of run $run_id has no $f" >&2
    exit 1
  fi
done
cp -f "$work/falsifier-proofs.json" "$work/ledger.json" "$work/ledger.md" "$root/docs/coverage/"
git -C "$root" diff --stat -- docs/coverage
echo "adopt-proofs: review the diff, then commit as \"chore(coverage): record the run $run_id falsifier proofs\""
