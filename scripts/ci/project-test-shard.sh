#!/usr/bin/env bash
#
# Run one shard of `cargo test -p project` (the macOS behaviour jobs).
#
#   scripts/ci/project-test-shard.sh <1|2>        run the shard (from rust/)
#   scripts/ci/project-test-shard.sh --list <1|2> print its cargo arguments
#
# WHY
# ---
# `macos-behaviour` ran the whole `cargo test -p project` in one job and took
# 21 min 47 s against its 22 min timeout (it was cancelled once). Measured in
# rust-ci run 51833268807 (job 160246774050): test compile 272 s, test run
# 589 s, of which three targets are 400 s:
#
#   generic_def_typed_emit       224 s
#   the lib unit tests (--lib)   134 s
#   typecheck_gate                42 s
#   spa_split_copied_codec_types  40 s
#   69 other targets             149 s in total
#
# Shard 1 runs HEAVY (306 s, three test binaries to link). Shard 2 runs the
# lib tests, the doc tests and EVERY other `tests/*.rs` target (283 s, the
# remaining binaries). Shard 2's list is computed from the directory, never
# written down, so a new test file is in shard 2 the moment it exists: no test
# can fall between the shards. `--check` proves the two shards partition the
# targets.
set -euo pipefail

HEAVY=(generic_def_typed_emit typecheck_gate spa_split_copied_codec_types)

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tests_dir="$here/../../rust/crates/project/tests"

all_targets() {
  local f
  for f in "$tests_dir"/*.rs; do
    basename "$f" .rs
  done
}

is_heavy() {
  local t="$1" h
  for h in "${HEAVY[@]}"; do
    [ "$t" = "$h" ] && return 0
  done
  return 1
}

shard_args() {
  local shard="$1" t
  case "$shard" in
    1)
      for t in "${HEAVY[@]}"; do
        [ -f "$tests_dir/$t.rs" ] || { echo "project-test-shard: $t.rs is gone; update HEAVY" >&2; exit 2; }
        printf -- '--test\n%s\n' "$t"
      done
      ;;
    2)
      printf -- '--lib\n'
      while IFS= read -r t; do
        is_heavy "$t" || printf -- '--test\n%s\n' "$t"
      done < <(all_targets)
      ;;
    *)
      echo "usage: $0 [--list] <1|2>" >&2
      exit 2
      ;;
  esac
}

case "${1:-}" in
  --list)
    shard_args "${2:-}"
    ;;
  --check)
    # Every tests/*.rs target is in exactly one shard.
    covered="$( { shard_args 1; shard_args 2; } | grep -v -- '^--' | sort)"
    want="$(all_targets | sort)"
    if [ "$covered" != "$want" ] || [ -n "$( { shard_args 1; shard_args 2; } | grep -v -- '^--' | sort | uniq -d)" ]; then
      echo "project-test-shard: the shards do not partition tests/*.rs" >&2
      diff <(printf '%s\n' "$want") <(printf '%s\n' "$covered") >&2 || true
      exit 1
    fi
    echo "project-test-shard: $(printf '%s\n' "$want" | wc -l | tr -d ' ') targets, each in one shard"
    ;;
  1 | 2)
    args=()
    while IFS= read -r a; do args+=("$a"); done < <(shard_args "$1")
    if [ "$1" = 2 ]; then
      # The doc tests run in their own invocation: `--doc` cannot be mixed
      # with other target selectors.
      cargo test -p project --locked "${args[@]}"
      cargo test -p project --locked --doc
    else
      cargo test -p project --locked "${args[@]}"
    fi
    ;;
  *)
    echo "usage: $0 [--list|--check] <1|2>" >&2
    exit 2
    ;;
esac
