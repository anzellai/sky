#!/usr/bin/env bash
# scripts/ci/check-runner-speed.sh — the slow-runner guard before a build-speed
# measure (#500). It times the bench's reference workload once and exits 3
# (SLOW-RUNNER) when this runner is more than `max_runner_slowdown` times
# slower than the budget's reference, so a runner too slow to finish the
# measure in its job timeout fails in a minute, with that reason, before the
# release build. The measure itself (scripts/bench-build.sh --budget) applies
# the same check to every reference it times.
#
# Usage: scripts/ci/check-runner-speed.sh [budget.json]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
exec bash "$ROOT/scripts/bench-build.sh" --check-runner --budget "${1:-$ROOT/docs/perf/build-budget.json}"
