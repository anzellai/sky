#!/usr/bin/env bash
#
# Run the untrusted-input decoder fuzz targets of the Go runtime (v0.33.0
# P15a1, runtime-go/rt/fuzz_*_test.go) for a fixed time each.
#
# USAGE
#   fuzz-targets.sh K/N [<fuzztime>]        shard K of N, each target for <fuzztime>
#   fuzz-targets.sh --only <Target> [<fuzztime>]
#   fuzz-targets.sh --list                  the targets, one per line
#
# <fuzztime> defaults to SKY_FUZZ_TIME, else 60s. The release and the nightly
# run the SAME command and differ only in SKY_FUZZ_TIME (60s, 10m), so
# workflows_parse.rs can check the nightly runs nothing the release does not.
#
# Every commit runs each target's seeds (f.Add plus testdata/fuzz/<Target>/)
# under the ordinary `go test ./rt/...`. This script is the time-bounded
# search: the release runs it for 60 s per target in three shards (gate-fuzz-1
# .. gate-fuzz-3 in .github/workflows/release.yml) and the nightly for 10 min
# per target (nightly-sweep.yml). The targets are sorted by name and dealt
# round-robin, so the shards are disjoint and their union is every target. A
# shard with no target FAILS: an empty run would report success.
#
# A target that finds a crash writes the input to
# runtime-go/rt/testdata/fuzz/<Target>/ and this script exits 1 after the
# other targets ran. Commit that file with the fix: it is a seed from then on.
#
# SKY_FUZZ_TAGS adds build tags. `skyfuzzcanary` builds FuzzCanaryDecoder, a
# decoder with a planted crash (rt/fuzz_canary_test.go): with it, the run must
# go red, which is how the gate is proven able to fail.
#
# SKY_FUZZ_PARALLEL sets the fuzz workers per target (default 2).
#
# -fuzzminimizetime is 200 runs (Go's default is 60 s): an interesting input from
# the archive targets (a whole xlsx) took the default's full minute to
# minimise, which spent a 60 s target's whole budget on one input.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../lib/with-timeout.sh
source "$ROOT/scripts/lib/with-timeout.sh"
# shellcheck source=../lib/require-tool.sh
source "$ROOT/scripts/lib/require-tool.sh"
require_tool go "install Go (https://go.dev/dl/); the fuzz targets are Go tests"

TAGS="${SKY_FUZZ_TAGS:-}"
PARALLEL="${SKY_FUZZ_PARALLEL:-2}"

usage() {
  echo "usage: $0 K/N [<fuzztime>] | --only <Target> [<fuzztime>] | --list" >&2
  exit 2
}

list_targets() {
  (cd "$ROOT/runtime-go" && go test -tags "$TAGS" -list '^Fuzz' ./rt/) | grep '^Fuzz' | LC_ALL=C sort
}

# seconds <fuzztime> -> whole seconds (accepts 30s, 10m, 1h).
seconds() {
  case "$1" in
    *s) echo "${1%s}" ;;
    *m) echo $(( ${1%m} * 60 )) ;;
    *h) echo $(( ${1%h} * 3600 )) ;;
    *) usage ;;
  esac
}

[ $# -ge 1 ] || usage
case "$1" in
  --list)
    list_targets
    exit 0
    ;;
  --only)
    [ $# -eq 2 ] || [ $# -eq 3 ] || usage
    selected="$2"
    fuzztime="${3:-${SKY_FUZZ_TIME:-60s}}"
    ;;
  */*)
    [ $# -eq 1 ] || [ $# -eq 2 ] || usage
    k="${1%/*}"
    n="${1#*/}"
    case "$k$n" in *[!0-9]*|'') usage ;; esac
    if [ "$n" -lt 1 ] || [ "$k" -lt 1 ] || [ "$k" -gt "$n" ]; then
      echo "fuzz-targets: shard $1 is out of range (want 1 <= K <= N)" >&2
      exit 2
    fi
    fuzztime="${2:-${SKY_FUZZ_TIME:-60s}}"
    selected="$(list_targets | awk -v k="$k" -v n="$n" '(NR - 1) % n == k - 1')"
    ;;
  *) usage ;;
esac

secs="$(seconds "$fuzztime")"
if [ -z "$selected" ]; then
  echo "fuzz-targets: no target selected; an empty run proves nothing" >&2
  exit 1
fi

# run_target <target> <log>: one time-bounded search, its output also in <log>.
run_target() {
  # The outer bound is the fuzz time plus the compile and the seed run; a run
  # past it is a hang, not a search.
  (cd "$ROOT/runtime-go" && with_timeout "$((secs + 600))" \
      go test -tags "$TAGS" -count=1 -run '^$' -fuzz "^${1}\$" -fuzztime "$fuzztime" \
        -fuzzminimizetime 200x -parallel "$PARALLEL" ./rt/) 2>&1 | tee "$2"
  return "${PIPESTATUS[0]}"
}

# corpus_files <target>: the saved inputs of a target, one per line.
corpus_files() {
  local dir="$ROOT/runtime-go/rt/testdata/fuzz/$1"
  [ -d "$dir" ] && (cd "$dir" && LC_ALL=C ls) || true
}

log="$(mktemp)"
trap 'rm -f "$log"' EXIT
failed=()
for target in $selected; do
  echo "==> $target for $fuzztime"
  before="$(corpus_files "$target")"
  if run_target "$target" "$log"; then
    continue
  fi
  # Go's fuzz coordinator can fail a search at the end of -fuzztime with only
  # "context deadline exceeded" when a worker is slow to stop on a loaded
  # runner. That is a shutdown race, not a finding: Go saves no input for it.
  # Only that exact shape (no new saved input, the failure names nothing
  # else) runs the target once more, and the second run is the verdict. A
  # crash, a hang or any other failure saves an input or names it, and fails.
  after="$(corpus_files "$target")"
  if [ "$before" = "$after" ] \
      && grep -qx '    context deadline exceeded' "$log" \
      && ! grep -qE 'Failing input written|panic:|fuzzing process hung|_test\.go:[0-9]+:' "$log"; then
    echo "==> $target: the search ended with Go's shutdown race (no input saved); running it once more"
    if run_target "$target" "$log"; then
      continue
    fi
  fi
  failed+=("$target")
done

if [ "${#failed[@]}" -gt 0 ]; then
  echo "fuzz-targets: ${#failed[@]} target(s) failed: ${failed[*]}" >&2
  echo "fuzz-targets: the crashing inputs are under runtime-go/rt/testdata/fuzz/<Target>/" >&2
  exit 1
fi
echo "fuzz-targets: $(echo "$selected" | wc -w | tr -d ' ') target(s) ran for $fuzztime each, none failed"
