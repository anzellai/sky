#!/usr/bin/env bash
#
# Assert the T1 tier budget (docs/ci-test-architecture-v2.md §8.2).
#
# WHY PER-JOB `timeout-minutes` IS NOT ENOUGH
# -------------------------------------------
# `timeout-minutes` bounds ONE job. It cannot bound a TIER: two sequential jobs
# at 13.5 min each both pass their own timeout and produce a 26-minute "15-minute
# tier". The tier is a property of the GRAPH, so only a fan-in job can assert it.
#
# THE FORMULA (§8.2)
#     tier = max( setup + max(elapsed of jobs that `needs: setup`),
#                 max(elapsed of jobs that do NOT) )
#     tier <= ceiling * (1 + grace)
#
# `setup` is serialised in front of the jobs that depend on it, so it is
# additive for those; they then run concurrently, so only the slowest counts.
# Jobs that do NOT depend on `setup` (a different-OS runner with its own cache,
# a service-container job with no Rust build) start immediately alongside it, so
# charging them `setup + elapsed` would overstate the tier and could fail a
# budget that was actually met. SETUP_INDEPENDENT_JOBS names them.
#
# JOB ELAPSED, NOT WALL CLOCK. GitHub's job `started_at` is when the job began
# EXECUTING and `created_at` is when it was queued. Queue time is a function of
# runner availability, not of this repository's test design, and §8.2 is explicit
# that it must not be charged to the budget. So this uses
# `completed_at - started_at` per job.
#
# CHECKOUT IS NOT CHARGED (#523). Each job's `actions/checkout` step (REST step
# name `Run actions/checkout@<sha>`) is a fetch from GitHub's git service, not
# work this repository controls: the same shallow fetch takes a few seconds in
# most runs and once took 406 s (rust-ci run 52306583132, `repro-2`) and failed
# a commit whose own work was inside the ceiling. Like queue time, it is
# subtracted from the job's elapsed, up to CHECKOUT_MAX_SECONDS per job (the
# workflow sets it; there is no default): time past that bound is charged, so a checkout that grows slow for
# this repository's own reasons still turns the budget red. It is never
# silent: a checkout over CHECKOUT_WARN_SECONDS (also required) is named in a
# ::warning::, and every job prints its checkout time beside its charged time.
# Only the unnamed `uses: actions/checkout@<pinned sha>` step of this
# repository counts; workflows_parse.rs refuses a step NAMED like it and a
# checkout of another repository or with LFS.
#
# Input: the run's jobs as GitHub's REST payload
# (`GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs`) on stdin or in $1.
# Env: T1_CEILING_SECONDS, T1_GRACE_PERCENT, SETUP_JOB_NAME (default "setup").
#      CHECKOUT_MAX_SECONDS, CHECKOUT_WARN_SECONDS — required, whole seconds.
#      IGNORE_JOBS — space-separated job names excluded from max() (the fan-in
#      job itself, which is still running and has no completed_at).
#      SETUP_INDEPENDENT_JOBS — space-separated jobs that do not `needs: setup`.
#      COLD_JOBS — one `name<TAB>go-cache-key` line per job whose Go cache
#      restore was not an exact key hit (see COLD BELOW). Empty = all warm.
#      T1_COLD_CEILING_SECONDS — the ceiling for those jobs; required when
#      COLD_JOBS is not empty.
#      CHAIN_JOBS — space-separated `before>after` pairs: `after` waits for
#      `before` (`needs:`), so the tier pays both. Each pair is a chain of
#      elapsed(before) + the slowest leg of `after`, held to the same ceiling.
#      (build-tests>test-sky: the sky test archive, then its slices.)
#
# MATRIX LEGS. A matrix job's legs report as `name (leg)`. A name in any list
# above matches its legs too, so `test-sky` names `test-sky (1)` ... .
#
# COLD JOBS. Only main saves a cache. A branch that changes runtime-go/go.mod,
# go.sum or the Go version restores an older entry by prefix and recompiles
# every Go package, so its run cannot meet the warm ceiling — and main cannot
# warm the new key, because a merge needs ci-green first. A job that reports a
# cold restore is therefore budgeted against T1_COLD_CEILING_SECONDS (measured,
# see rust-ci.yml), and named in a ::warning:: so the condition is never
# silent. Every other job, setup included, stays on the warm ceiling: one cold
# job does not loosen the budget of a warm one. The cold set comes from each
# job's own `go-cache` output (the restore step's `cache-hit`), not from
# anything this script infers.
set -euo pipefail

ceiling="${T1_CEILING_SECONDS:?T1_CEILING_SECONDS required}"
grace="${T1_GRACE_PERCENT:-0}"
setup_name="${SETUP_JOB_NAME:-setup}"
ignore="${IGNORE_JOBS:-ci-green}"
independent="${SETUP_INDEPENDENT_JOBS:-}"
# macOS jobs get their OWN ceiling, not the Linux T1 one. GitHub's macOS runners
# vary 2-3x for identical work (a determinism shard measured 690s and 1534s in
# the SAME run), so charging their wall time to the Linux latency budget makes
# the release flap on runner speed — which §8.2 already excludes as "runner
# availability, not test design" (it drops queue time for the same reason). They
# stay REQUIRED correctness gates with their own per-job `timeout-minutes` as the
# runaway backstop; this ceiling only fails a GENUINE macOS slowdown (well past
# the observed variance), never a slow-runner outlier. Empty = no macOS jobs.
macos_jobs="${MACOS_JOBS:-}"
macos_ceiling="${MACOS_CEILING_SECONDS:-0}"
macos_grace="${MACOS_GRACE_PERCENT:-0}"

cold_ceiling="${T1_COLD_CEILING_SECONDS:-}"
cold_rows="${COLD_JOBS:-}"
cold_names=""
while IFS=$'\t' read -r cname ckey; do
  [ -n "$cname" ] || continue
  cold_names="$cold_names $cname"
done <<< "$cold_rows"
if [ -n "$cold_names" ]; then
  if [ -z "$cold_ceiling" ]; then
    echo "::error::tier budget: COLD_JOBS names${cold_names} but T1_COLD_CEILING_SECONDS is not set — refusing to guess a ceiling" >&2
    exit 1
  fi
  if [ "$cold_ceiling" -le "$ceiling" ]; then
    echo "::error::tier budget: T1_COLD_CEILING_SECONDS (${cold_ceiling}) must be above T1_CEILING_SECONDS (${ceiling})" >&2
    exit 1
  fi
fi

payload="${1:-}"
if [ -n "$payload" ] && [ -f "$payload" ]; then
  json=$(cat "$payload")
else
  json=$(cat)
fi

# Both checkout bounds are required. A workflow that forgets one must fail
# here, not run on a bound nobody chose: a silent default of 600 s left out
# twice the time rust-ci.yml allows (300 s).
checkout_warn="${CHECKOUT_WARN_SECONDS:-}"
checkout_max="${CHECKOUT_MAX_SECONDS:-}"
for pair in "CHECKOUT_MAX_SECONDS=$checkout_max" "CHECKOUT_WARN_SECONDS=$checkout_warn"; do
  key="${pair%%=*}"
  val="${pair#*=}"
  if [ -z "$val" ]; then
    echo "::error::tier budget: ${key} is not set — the workflow must set it; refusing to guess a bound (#523)" >&2
    exit 1
  fi
  case "$val" in
    *[!0-9]*)
      echo "::error::tier budget: ${key} must be a whole number of seconds, got '${val}'" >&2
      exit 1
      ;;
  esac
done

# name<TAB>charged_seconds<TAB>checkout_seconds for every job that actually
# ran to completion. charged = elapsed - min(checkout, CHECKOUT_MAX_SECONDS).
rows=$(printf '%s' "$json" | jq -r --argjson cmax "$checkout_max" '
  def secs(a; b): (b | fromdateiso8601) - (a | fromdateiso8601);
  .jobs[]
  | select(.started_at != null and .completed_at != null)
  | ([ (.steps // [])[]
       | select((.name // "") | startswith("Run actions/checkout@"))
       | select(.started_at != null and .completed_at != null)
       | secs(.started_at; .completed_at) ] | add // 0) as $co
  | ([ $co, $cmax ] | min) as $free
  | [ .name, (secs(.started_at; .completed_at) - $free), $co ]
  | @tsv
')

if [ -z "$rows" ]; then
  echo "::error::tier budget: no completed jobs in the payload — cannot establish a verdict" >&2
  exit 1
fi

setup_elapsed=""
dep_max=0;   dep_name="(none)"
indep_max=0; indep_name="(none)"
cdep_max=0;   cdep_name="(none)"
cindep_max=0; cindep_name="(none)"
macos_max=0; macos_name="(none)"

is_in() { # is_in <needle> <space-separated haystack>; a matrix leg `x (k)` is x
  local n="$1" h="$2" x
  # shellcheck disable=SC2086
  for x in $h; do
    [ "$n" = "$x" ] && return 0
    case "$n" in "$x ("*")") return 0 ;; esac
  done
  return 1
}

echo "── per-job elapsed (completed_at - started_at - checkout) ──"
while IFS=$'\t' read -r name secs co; do
  [ -n "$name" ] || continue
  printf '  %-28s %6ss  (checkout %ss, up to %ss not charged)\n' "$name" "$secs" "${co:-0}" "$checkout_max"
  if [ "${co:-0}" -gt "$checkout_warn" ]; then
    echo "::warning::${name}: actions/checkout took ${co}s (over ${checkout_warn}s); a fetch from GitHub's git service, up to ${checkout_max}s of it not charged to the tier budget (#523)" >&2
  fi
  is_in "$name" "$ignore" && continue
  if is_in "$name" "$macos_jobs"; then
    # macOS jobs are budgeted separately (see macos_ceiling below), never
    # charged to the Linux dependent/independent tier total.
    if [ "$secs" -gt "$macos_max" ]; then macos_max="$secs"; macos_name="$name"; fi
  elif [ "$name" = "$setup_name" ]; then
    setup_elapsed="$secs"
  elif is_in "$name" "$cold_names"; then
    # Budgeted against the cold ceiling below, never the warm one.
    if is_in "$name" "$independent"; then
      if [ "$secs" -gt "$cindep_max" ]; then cindep_max="$secs"; cindep_name="$name"; fi
    else
      if [ "$secs" -gt "$cdep_max" ]; then cdep_max="$secs"; cdep_name="$name"; fi
    fi
  elif is_in "$name" "$independent"; then
    if [ "$secs" -gt "$indep_max" ]; then indep_max="$secs"; indep_name="$name"; fi
  else
    if [ "$secs" -gt "$dep_max" ]; then dep_max="$secs"; dep_name="$name"; fi
  fi
done <<< "$rows"

if [ -z "$setup_elapsed" ]; then
  # A missing `setup` is a graph change, not a pass. Refuse to guess.
  echo "::error::tier budget: no '${setup_name}' job in the run — the budget formula assumes it is the serialised root" >&2
  exit 1
fi

chain=$(( setup_elapsed + dep_max ))
total="$chain"
if [ "$indep_max" -gt "$total" ]; then total="$indep_max"; fi

# CHAIN_JOBS: `before>after` pairs, each charged as one path.
chain_label=""
for pair in ${CHAIN_JOBS:-}; do
  before="${pair%%>*}"; after="${pair#*>}"
  b_secs=0; a_secs=0; seen_b=0
  while IFS=$'\t' read -r name secs _co; do
    [ -n "$name" ] || continue
    if [ "$name" = "$before" ]; then b_secs="$secs"; seen_b=1; fi
    if is_in "$name" "$after" && [ "$secs" -gt "$a_secs" ]; then a_secs="$secs"; fi
  done <<< "$rows"
  [ "$seen_b" = 1 ] || continue
  c=$(( b_secs + a_secs ))
  echo "  chain ${before} ${b_secs}s + slowest ${after} ${a_secs}s = ${c}s"
  if [ "$c" -gt "$total" ]; then total="$c"; chain_label=" (chain ${before}>${after})"; fi
done
allowed=$(( ceiling + (ceiling * grace / 100) ))

echo
echo "  setup                                 ${setup_elapsed}s"
echo "  + slowest setup-dependent (${dep_name})  ${dep_max}s"
echo "  = dependent chain                     ${chain}s"
echo "  slowest setup-independent (${indep_name})  ${indep_max}s"
echo "  --------------------------------------------"
echo "  tier total (max of the two)           ${total}s"
echo "  ceiling ${ceiling}s + ${grace}% grace = ${allowed}s"
echo

fail=0
if [ "$total" -gt "$allowed" ]; then
  echo "::error::T1 TIER BUDGET EXCEEDED${chain_label}: ${total}s > ${allowed}s (chain: setup ${setup_elapsed}s + ${dep_name} ${dep_max}s; independent: ${indep_name} ${indep_max}s)." >&2
  echo "::error::Fix the critical path. Do NOT raise T1_CEILING_SECONDS — that is the silent budget drift this gate exists to catch." >&2
  fail=1
else
  echo "T1 tier budget OK: ${total}s <= ${allowed}s"
fi

# Cold jobs (see COLD JOBS above): loud, and held to their own measured ceiling.
if [ -n "$cold_names" ]; then
  echo
  while IFS=$'\t' read -r cname ckey; do
    [ -n "$cname" ] || continue
    echo "::warning::COLD: Go cache key ${ckey:-(unknown)} not on main — ${cname} recompiled the Go packages and is held to the cold ceiling, not the warm one"
  done <<< "$cold_rows"
  cchain=$(( setup_elapsed + cdep_max ))
  ctotal="$cchain"
  if [ "$cindep_max" -gt "$ctotal" ]; then ctotal="$cindep_max"; fi
  cold_allowed=$(( cold_ceiling + (cold_ceiling * grace / 100) ))
  echo "  COLD: slowest setup-dependent (${cdep_name})  ${cdep_max}s, chain ${cchain}s"
  echo "  COLD: slowest setup-independent (${cindep_name})  ${cindep_max}s"
  echo "  COLD: tier total                      ${ctotal}s"
  echo "  COLD: ceiling ${cold_ceiling}s + ${grace}% grace = ${cold_allowed}s"
  if [ "$ctotal" -gt "$cold_allowed" ]; then
    echo "::error::T1 COLD TIER BUDGET EXCEEDED: ${ctotal}s > ${cold_allowed}s (chain: setup ${setup_elapsed}s + ${cdep_name} ${cdep_max}s; independent: ${cindep_name} ${cindep_max}s)." >&2
    echo "::error::A cache-cold run is slower than the measured cold ceiling allows. Find what grew. Raise T1_COLD_CEILING_SECONDS only from a new measured cold run, with its run id." >&2
    fail=1
  else
    echo "T1 cold tier budget OK: ${ctotal}s <= ${cold_allowed}s (COLD run; the warm ceiling still applied to every warm job)"
  fi
fi

# macOS jobs, budgeted separately (see macos_jobs comment). Only enforced when a
# ceiling is configured AND at least one macOS job ran.
if [ -n "$macos_jobs" ] && [ "$macos_ceiling" -gt 0 ] && [ "$macos_name" != "(none)" ]; then
  macos_allowed=$(( macos_ceiling + (macos_ceiling * macos_grace / 100) ))
  echo
  echo "  slowest macOS job (${macos_name})        ${macos_max}s"
  echo "  macOS ceiling ${macos_ceiling}s + ${macos_grace}% grace = ${macos_allowed}s"
  if [ "$macos_max" -gt "$macos_allowed" ]; then
    echo "::error::MACOS TIER BUDGET EXCEEDED: ${macos_max}s > ${macos_allowed}s (${macos_name})." >&2
    echo "::error::This ceiling clears normal macOS runner variance, so a breach is a REAL macOS slowdown — fix it. If GitHub's macOS runners have genuinely regressed fleet-wide, raise MACOS_CEILING_SECONDS with a dated note, never the Linux T1 ceiling." >&2
    fail=1
  else
    echo "macOS tier budget OK: ${macos_max}s <= ${macos_allowed}s"
  fi
fi

exit "$fail"
