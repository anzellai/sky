#!/usr/bin/env bash
#
# Keep the evidence of a crash in a CI test run.
#
# WHY THIS EXISTS
# ---------------
# The rt race run (`go-test-shard.sh ... -race`) in rust-ci
# `integration-postgres` (shard 1) once died with a segmentation fault during
# the embedded PostgreSQL cluster init, and the log held no Go trace: nothing
# said which process faulted or where. This script makes the next one leave
# evidence. It does not change what runs or how; it only keeps what a crash
# would otherwise throw away.
#
#   crash-evidence.sh setup <dir>
#       Before the tests. Make <dir>, and point kernel core dumps at it
#       (core.<exe>.<pid>.<time>), so a crashing Go test binary or a crashing
#       child (initdb, postgres) leaves a core. The test step itself sets
#       GOTRACEBACK=crash (a fatal Go signal prints every goroutine, then
#       aborts and dumps core) and GO_TEST_SHARD_LOG_DIR=<dir> (go-test-shard.sh
#       raises the core size limit and keeps each package's full output).
#
#   crash-evidence.sh collect <dir> <package> [go test flags...]
#       After a failure. Add the kernel log lines about the fault (which
#       process, which address), the list of cores, and the test binary of
#       <package> built with the same flags, without which a core of it
#       cannot be read. The workflow uploads <dir> as an artifact.
#
# Neither command fails the job: evidence collection must never turn a green
# run red, nor hide the real failure behind its own.
set -uo pipefail

usage() {
  echo "usage: $0 setup <dir> | collect <dir> <package> [go test flags...]" >&2
  exit 2
}

[ "$#" -ge 2 ] || usage
cmd="$1"
dir="$2"
shift 2

case "$cmd" in
  setup)
    mkdir -p "$dir"
    if [ "$(uname -s)" = "Linux" ]; then
      # The runner's default pattern pipes cores to apport, which drops them
      # for a binary outside a package. A plain path keeps them.
      if sudo -n sysctl -w "kernel.core_pattern=$dir/core.%e.%p.%t" >/dev/null 2>&1; then
        echo "crash-evidence: cores go to $dir"
      else
        echo "crash-evidence: could not set kernel.core_pattern; cores may not be kept"
      fi
    else
      echo "crash-evidence: core capture is set up on Linux only; full test output is still kept"
    fi
    ;;
  collect)
    [ "$#" -ge 1 ] || usage
    pkg="$1"
    shift
    mkdir -p "$dir"
    {
      echo "== kernel log: faults and kills =="
      sudo -n dmesg 2>/dev/null | grep -Ei 'segfault|general protection|traps:|killed process|out of memory' | tail -n 200 \
        || echo "(dmesg not readable)"
      echo
      echo "== cores =="
      ls -l "$dir"/core.* 2>/dev/null || echo "(no core file)"
    } > "$dir/crash-summary.txt"
    # The test binary, so a core of it can be read (`dlv core` / `gdb`).
    if go test "$@" -c -o "$dir/$(basename "$pkg").test" "$pkg" > "$dir/test-binary-build.log" 2>&1; then
      echo "crash-evidence: kept the $pkg test binary"
    else
      echo "crash-evidence: could not build the $pkg test binary (see test-binary-build.log)"
    fi
    cat "$dir/crash-summary.txt"
    ;;
  *)
    usage
    ;;
esac
exit 0
