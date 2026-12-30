#!/usr/bin/env bash
# scripts/gates-for-change.sh — run the NARROWEST gates that prove a change.
#
# The local half of the gate policy (CLAUDE.md §0.2 / §0.2.1,
# docs/tooling/gate-harness.md "Which gates to run"):
#
#   * locally, per change: this script. It maps the paths changed against a
#     base (default origin/main; committed, staged, unstaged and untracked
#     files all count) to the gates that exercise them, prints the plan, and
#     runs it;
#   * at a merge to main or a release tag: the release workflow's FULL suite
#     (.github/workflows/release.yml), which must be green before the tag.
#     Nothing is deferred to the nightly, and this script is never a substitute
#     for that suite — it is how a change reaches it already green.
#   * in CI, per pull request: scripts/ci/ci-plan.py maps the same changed
#     paths to rust-ci job groups (docs only, the Linux jobs, the macOS jobs
#     for an Apple-specific path, and EVERYTHING for a path it does not know).
#
# Usage:
#   scripts/gates-for-change.sh [--base <ref>] [--dry-run] [--fail-fast]
#
#   --base <ref>   compare against <ref> (default origin/main, else main)
#   --dry-run      print the changed paths and the plan; run nothing
#   --fail-fast    stop at the first failing step
#
# Every step is time-bounded (scripts/lib/with-timeout.sh). A path no rule
# claims is reported as UNMAPPED: the plan says so rather than guessing, and
# the release suite is what covers it.
#
# Bash 3.2 compatible (stock macOS /bin/bash).

set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
source "$ROOT/scripts/lib/with-timeout.sh"

BASE=""
DRY=0
FAIL_FAST=0
while [ $# -gt 0 ]; do
    case "$1" in
        --base) BASE="${2:-}"; shift 2 ;;
        --base=*) BASE="${1#--base=}"; shift ;;
        --dry-run) DRY=1; shift ;;
        --fail-fast) FAIL_FAST=1; shift ;;
        -h | --help) sed -n '2,30p' "$0"; exit 0 ;;
        *) echo "gates-for-change: unknown option $1" >&2; exit 2 ;;
    esac
done

if [ -z "$BASE" ]; then
    if git rev-parse --verify -q origin/main >/dev/null; then
        BASE=origin/main
    else
        BASE=main
    fi
fi
MB="$(git merge-base "$BASE" HEAD 2>/dev/null)" || {
    echo "gates-for-change: no merge base between $BASE and HEAD" >&2
    exit 2
}

CHANGED="$(
    {
        git diff --name-only "$MB"
        git ls-files -o --exclude-standard
    } | LC_ALL=C sort -u
)"

# ---- the plan: ordered steps, deduplicated -------------------------------
# Steps are "<order> <label>|<command>"; the order key sorts the plan so the
# compiler is installed before anything that measures it.
PLAN=""
add() { # <order> <label> <command>
    local line="$1 $2|$3"
    case "
$PLAN
" in
        *"
$line
"*) return 0 ;;
    esac
    PLAN="$PLAN
$line"
}
UNMAPPED=""
SH_CHANGED=""

XTASK="cargo run --release -q -p xtask --manifest-path rust/Cargo.toml --"
HARNESS="$XTASK harness"
BUILD_SKY="./scripts/build.sh"
CHANGED_EXAMPLES=""

needs_compiler() {
    add 10 "install the compiler under test (scripts/build.sh)" "$BUILD_SKY"
}

spa_e2e() {
    add 60 "e2e: Sky.Spa large-model step cost and reference semantics" "scripts/spa-step-cost-e2e.sh"
    add 60 "e2e: Sky.Spa mixed-model step cost and reference semantics" "scripts/spa-step-cost-mixed-e2e.sh"
    add 60 "e2e: Sky.Spa typed Dict step cost and reference semantics" "scripts/spa-step-cost-dict-e2e.sh"
    add 60 "e2e: Sky.Spa tuple-list step cost and reference semantics" "scripts/spa-step-cost-tuple-e2e.sh"
    add 60 "e2e: Sky.Spa wasm memory after hydration (#547)" "scripts/spa-memory-e2e.sh"
    add 60 "e2e: Sky.Spa restore" "scripts/spa-restore-e2e.sh"
    add 60 "e2e: Sky.Spa stale handlers" "scripts/spa-stale-handler-e2e.sh"
    add 60 "e2e: Sky.Spa deep recursion is the classified RecursionLimit" "scripts/spa-deep-recursion-e2e.sh"
    add 60 "e2e: Sky.Spa RPC consistency" "scripts/spa-rpc-consistency-e2e.sh"
    add 60 "e2e: Sky.Spa examples" "scripts/spa-examples-e2e.sh"
    add 60 "e2e: Sky.Spa sign-out ends the signed session" "scripts/session-revocation-e2e.sh"
    add 60 "e2e: Std.Session state never reaches browser storage" "scripts/session-state-browser-e2e.sh"
    add 60 "e2e: Sky.Spa + Sky.Live DOM identity" "scripts/spa-vdom-identity-e2e.sh"
    add 60 "e2e: Std.Ui forms" "scripts/ui-forms-e2e.sh"
    add 60 "e2e: strict Content-Security-Policy" "scripts/csp-e2e.sh"
    add 50 "harness: spa-diff-fuzz" "$HARNESS --only spa-diff-fuzz"
    add 50 "harness: spa-forge (forged RPCs)" "$HARNESS --only spa-forge"
}

web_e2e() {
    add 60 "browser tier (verify-all-web)" "scripts/verify-all-web.sh"
    add 60 "e2e: Sky.Live client" "scripts/live-client-e2e.sh"
    add 60 "e2e: Sky.Spa + Sky.Live DOM identity" "scripts/spa-vdom-identity-e2e.sh"
    add 60 "e2e: widget islands (Sky.Live + Sky.Spa)" "scripts/islands-e2e.sh"
    add 60 "e2e: second factors, TOTP + passkey (Sky.Live + Sky.Spa)" "scripts/mfa-e2e.sh"
    add 60 "e2e: Sky.Live without cookies (header sessions)" "scripts/header-session-e2e.sh"
    add 60 "e2e: Std.Ui canvas, text wrapping + terminal (Sky.Live + Sky.Spa)" "scripts/ui-canvas-terminal-e2e.sh"
}

compiler_core() {
    needs_compiler
    add 40 "corpus gates: roundtrip / resolve / infer / reject / repro / stdlib-bodies" \
        "for g in roundtrip resolve infer reject repro stdlib-bodies; do $XTASK \$g || exit 1; done"
    add 45 "coerce-floor (runtime-narrowing floor)" "$XTASK coerce-floor"
    add 50 "harness T1: shared-world + corpus gates + ill-typed generator" \
        "$HARNESS --only shared-world,corpus-manifest,corpus-reject,corpus-emit-shape,illtyped"
    add 50 "harness T2: behavioural corpus (all four shard gates)" \
        "$HARNESS --tier t2 --only corpus-1,corpus-2,corpus-3,corpus-4"
    add 55 "codegen build + run of every example (build-run)" "$XTASK build-run --all --run"
    add 58 "example sweep (clean slate; unchanged examples reuse the gate build cache)" \
        "scripts/example-sweep.sh"
    add 58 "stdlib conformance" "scripts/conformance.sh"
}

while IFS= read -r f; do
    [ -n "$f" ] || continue
    # USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded from
    # CI in general (no CI job builds, trains, evaluates or runs it), so it is
    # skipped here by name.
    case "$f" in examples/76-ai-shell-command/*) continue ;; esac
    mapped=1
    case "$f" in
        *.rs) add 01 "rustfmt --check" "(cd rust && cargo fmt --all -- --check)" ;;
        *.go) add 01 "gofmt -l (must list nothing)" \
            "test -z \"\$(gofmt -l runtime-go tools 2>/dev/null)\"" ;;
        *.sh) [ -f "$f" ] && SH_CHANGED="$SH_CHANGED $f" ;;
        *.sky | *.skyi)
            add 01 "sky fmt --check over every tracked .sky/.skyi (sky-fmt-check)" \
                "$XTASK sky-fmt-check"
            case "$f" in
                sky-stdlib/* | sky-bundled/* | apps/* | examples/* | templates/*)
                    add 02 "fmt-clean (tracked .sky files are sky fmt-clean)" "$HARNESS --only fmt-clean" ;;
            esac ;;
    esac
    # The collection perf gate: an addition, not an alternative, to the
    # mapping below (a file here still maps to its own crate's gates).
    case "$f" in
        tests/perf/* | rust/crates/xtask/src/perf_gate.rs | runtime-go/rt/rt.go | \
            runtime-go/rt/list_block*.go | runtime-go/rt/dict_tree*.go | runtime-go/rt/array_trie*.go | \
            runtime-go/rt/perf_hook*.go | runtime-go/rt/kernel_twins*.go | \
            rust/crates/lower/src/lower.rs | rust/crates/lower/src/goty.rs | rust/crates/lower/src/kernel.rs)
            add 52 "collection perf gate (tests/perf: growth ratio + mallocs per element)" "$XTASK perf-gate" ;;
    esac
    # The memory and CPU leak gate (docs/tooling/leak-gate.md): its apps, its
    # driver, and the runtime surfaces whose goroutines, sockets and timers it
    # measures. An addition, like the perf gate above.
    case "$f" in
        tests/leak/* | rust/crates/xtask/src/leak_gate.rs | runtime-go/rt/leak_probe*.go | \
            runtime-go/rt/live*.go | runtime-go/rt/rt_server*.go | runtime-go/rt/periodic/* | \
            runtime-go/rt/observability*.go | runtime-go/rt/telemetry/*)
            add 53 "leak gate (six built apps: goroutines, fds, heap, idle CPU)" "$HARNESS --only leak-idle" ;;
    esac
    # The emitted-Go identity gate (docs/tooling/gate-harness.md, emit-diff):
    # a small local subset against the base compiler. The release job
    # gate-emit-diff runs every example and the large Sky.Spa app at 24 and 160.
    case "$f" in
        rust/crates/xtask/src/emit_diff.rs | rust/crates/ty/* | rust/crates/lower/* | rust/crates/codegen/*)
            # Both sizes of the large Sky.Spa app: the #547 outlining starts
            # only past a size threshold, so bench-spa-24 alone passed while
            # the release job's bench-spa-160 went red (run 52764848227).
            add 54 "emit-diff subset (two examples + the large Sky.Spa app at 24 and 160; Go identical to the base)" \
                "$XTASK emit-diff --only examples/01-hello-world,examples/09-live-counter,bench-spa-24,bench-spa-160" ;;
    esac
    case "$f" in
        rust/crates/syntax/* | rust/crates/hir/* | rust/crates/ty/* | rust/crates/lower/* | rust/crates/codegen/* | rust/crates/base/* | rust/crates/diagnostics/*)
            crate="${f#rust/crates/}"; crate="${crate%%/*}"
            add 20 "cargo test -p $crate" "(cd rust && cargo test -p $crate)"
            compiler_core ;;
        rust/crates/project/src/spa_*)
            add 20 "cargo test -p project" "(cd rust && cargo test -p project)"
            needs_compiler
            spa_e2e ;;
        rust/crates/project/*)
            add 20 "cargo test -p project" "(cd rust && cargo test -p project)"
            compiler_core ;;
        rust/crates/ffi/*)
            add 20 "cargo test -p ffi" "(cd rust && cargo test -p ffi)"
            needs_compiler
            add 58 "example sweep (FFI examples always rebuild)" "scripts/example-sweep.sh" ;;
        rust/crates/fmt/*)
            add 20 "cargo test -p fmt" "(cd rust && cargo test -p fmt)"
            add 40 "fmt gate (never drops a comment; idempotent)" "$XTASK fmt"
            add 40 "fmt-clean (tracked .sky files are sky fmt-clean)" "$HARNESS --only fmt-clean"
            add 40 "sky fmt --check over every tracked .sky/.skyi (sky-fmt-check)" "$XTASK sky-fmt-check" ;;
        rust/crates/sky-lsp/*)
            add 20 "cargo test -p sky-lsp" "(cd rust && cargo test -p sky-lsp)"
            add 50 "harness: lsp (Neovim editor parity)" "$HARNESS --only lsp" ;;
        rust/crates/sky/*)
            add 20 "cargo test -p sky" "(cd rust && cargo test -p sky)"
            needs_compiler
            add 50 "harness: verify-cli + cli-verbs" "$HARNESS --only verify-cli,cli-verbs"
            # config-surface.json cites main.rs line numbers: a main.rs edit
            # that moves lines makes it stale (rust-ci config-gates).
            add 40 "config-surface --check (sky.toml / env readers by line)" "$XTASK config-surface --check" ;;
        rust/crates/xtask/src/harness/*)
            add 20 "cargo test -p xtask" "(cd rust && cargo test -p xtask)" ;;
        rust/crates/xtask/src/corpus/*)
            add 20 "cargo test -p xtask" "(cd rust && cargo test -p xtask)"
            add 50 "harness: corpus gates" \
                "$HARNESS --only corpus-manifest,corpus-reject,corpus-emit-shape" ;;
        rust/crates/xtask/*)
            add 20 "cargo test -p xtask" "(cd rust && cargo test -p xtask)" ;;
        rust/crates/*)
            crate="${f#rust/crates/}"; crate="${crate%%/*}"
            add 20 "cargo test -p $crate" "(cd rust && cargo test -p $crate)" ;;
        rust/Cargo.toml | rust/Cargo.lock | rust/rust-toolchain.toml)
            add 20 "cargo test --workspace" "(cd rust && cargo test --workspace)"
            needs_compiler ;;
        runtime-go/rt/auth_passkey* | runtime-go/rt/passkey_*)
            add 20 "go test -tags sky_passkey (Std.Auth.Passkey)" \
                "(cd runtime-go && go test -count=1 -tags sky_passkey -run 'Passkey|WebAuthn' ./rt)"
            add 20 "go test ./rt/... (-p 1)" "(cd runtime-go && go test -p 1 -count=1 ./rt/...)"
            needs_compiler
            web_e2e ;;
        runtime-go/rt/i18n/* | runtime-go/rt/i18n_* | runtime-go/rt/codec_i18n*)
            # Std.I18n: every CLDR locale (sky_cldr_all), the js/wasm parity
            # test, the race detector; then the runtime as a whole.
            add 20 "go test -race -tags sky_cldr_all ./rt/i18n/..." \
                "(cd runtime-go && go test -race -tags sky_cldr_all -count=1 ./rt/i18n/...)"
            add 20 "go test ./rt/... (-p 1)" "(cd runtime-go && go test -p 1 -count=1 ./rt/...)"
            needs_compiler
            web_e2e ;;
        tools/cldr-gen/*)
            # The CLDR generator: a regeneration matches the committed tables.
            add 20 "go test ./tools/cldr-gen (CLDR tables regenerate byte for byte)" \
                "(cd tools/cldr-gen && go test -count=1 ./...)"
            add 20 "go test -race -tags sky_cldr_all ./rt/i18n/..." \
                "(cd runtime-go && go test -race -tags sky_cldr_all -count=1 ./rt/i18n/...)" ;;
        runtime-go/rt/spa* | runtime-go/rt/*wasm*)
            add 20 "go test ./rt/... (-p 1)" "(cd runtime-go && go test -p 1 -count=1 ./rt/...)"
            needs_compiler
            spa_e2e
            web_e2e ;;
        runtime-go/*)
            add 20 "go test ./rt/... (-p 1)" "(cd runtime-go && go test -p 1 -count=1 ./rt/...)"
            add 21 "runtime stack guards (tools/stackguard-lint)" \
                "(cd tools/stackguard-lint && go run . ../../runtime-go)"
            needs_compiler
            web_e2e
            add 58 "stdlib conformance" "scripts/conformance.sh" ;;
        sky-stdlib/Std/Ui.sky | sky-stdlib/Std/Ui/*)
            add 15 "every stdlib body type-checks (stdlib-bodies)" "$XTASK stdlib-bodies"
            # Std.Ui renders in the browser: the canvas / text / terminal e2e
            # is the gate that sees the markup a browser keeps.
            needs_compiler
            add 58 "stdlib conformance" "scripts/conformance.sh"
            add 50 "harness: sky-suites" "$HARNESS --only sky-suites"
            add 60 "e2e: Std.Ui canvas, text wrapping + terminal (Sky.Live + Sky.Spa)" "scripts/ui-canvas-terminal-e2e.sh"
            add 62 "live-docs examples" "scripts/doc-examples.sh" ;;
        sky-stdlib/*)
            add 15 "every stdlib body type-checks (stdlib-bodies)" "$XTASK stdlib-bodies"
            needs_compiler
            add 58 "stdlib conformance" "scripts/conformance.sh"
            add 50 "harness: sky-suites" "$HARNESS --only sky-suites"
            add 62 "live-docs examples" "scripts/doc-examples.sh" ;;
        tests/conformance/*)
            needs_compiler
            add 58 "stdlib conformance" "scripts/conformance.sh" ;;
        tests/*)
            needs_compiler
            add 50 "harness: sky-suites" "$HARNESS --only sky-suites" ;;
        examples/*)
            ex="${f#examples/}"; ex="${ex%%/*}"
            case " $CHANGED_EXAMPLES " in *" $ex "*) ;; *) CHANGED_EXAMPLES="$CHANGED_EXAMPLES $ex" ;; esac
            needs_compiler
            add 40 "roundtrip (examples are its corpus)" "$XTASK roundtrip"
            add 58 "example sweep (clean slate; unchanged examples reuse the gate build cache)" \
                "scripts/example-sweep.sh" ;;
        apps/ledger/*)
            needs_compiler
            add 50 "harness: apps-ledger" "$HARNESS --only apps-ledger" ;;
        apps/dispatch/*)
            needs_compiler
            add 50 "harness: apps-dispatch + destructive" \
                "$HARNESS --only apps-dispatch,apps-dispatch-destructive" ;;
        apps/relay/*)
            needs_compiler
            add 50 "harness: apps-relay" "$HARNESS --only apps-relay" ;;
        apps/fieldbook/*)
            needs_compiler
            add 50 "harness: apps-fieldbook" "$HARNESS --only apps-fieldbook" ;;
        sky-bundled/*)
            needs_compiler
            add 50 "harness: apps-bundled" "$HARNESS --only apps-bundled" ;;
        corpus/*)
            add 50 "harness: corpus-manifest" "$HARNESS --only corpus-manifest" ;;
        templates/*)
            needs_compiler
            add 50 "harness: cli-verbs (sky init)" "$HARNESS --only cli-verbs" ;;
        docs/history/*) ;;
        docs/coverage/*)
            add 30 "census: denominators + coverage-ledger" \
                "$XTASK denominators --check && $XTASK coverage-ledger --check" ;;
        docs/* | *.md)
            add 62 "live-docs examples" "scripts/doc-examples.sh"
            add 21 "docs state the current version" \
                "(cd rust && cargo test -p xtask --test docs_state_the_current_version)" ;;
        .github/*)
            add 21 "workflow structure" "(cd rust && cargo test -p xtask --test workflows_parse)" ;;
        scripts/lib/gate-build-cache.sh)
            add 21 "gate build cache" "(cd rust && cargo test -p xtask --test gate_build_cache)" ;;
        scripts/example-sweep.sh)
            add 21 "sweep shards are total" \
                "(cd rust && cargo test -p xtask --test example_sweep_shards_are_total)"
            needs_compiler
            add 58 "example sweep (clean slate; unchanged examples reuse the gate build cache)" \
                "scripts/example-sweep.sh" ;;
        scripts/verify-all-web.sh | scripts/verify-ui-showcase.sh | scripts/verify-live-app.mjs | scripts/verify-live-resilience.mjs | scripts/verify-console-e2e.mjs)
            needs_compiler
            add 60 "browser tier (verify-all-web)" "scripts/verify-all-web.sh" ;;
        scripts/*-e2e.sh)
            needs_compiler
            add 60 "e2e: ${f#scripts/}" "$f" ;;
        scripts/conformance.sh)
            needs_compiler
            add 58 "stdlib conformance" "scripts/conformance.sh" ;;
        scripts/doc-examples.sh)
            add 62 "live-docs examples" "scripts/doc-examples.sh" ;;
        tools/stackguard-lint/*)
            # The runtime's stack-guard lint (v0.33.0 C4): run it.
            add 20 "go vet tools/stackguard-lint" "(cd tools/stackguard-lint && go vet .)"
            add 21 "runtime stack guards (tools/stackguard-lint)" \
                "(cd tools/stackguard-lint && go run . ../../runtime-go)" ;;
        tools/gen-time-zones/*)
            # The generator of runtime-go/rt/time_zone_names.go. The rt test
            # TestTimeZoneNames_MatchToolchainData checks its output.
            add 20 "go vet tools/gen-time-zones" "(cd tools/gen-time-zones && go vet .)"
            add 20 "go test ./rt/... (-p 1)" "(cd runtime-go && go test -p 1 -count=1 ./rt/...)" ;;
        scripts/*)
            add 21 "script gates (time bounds, fresh compiler)" \
                "(cd rust && cargo test -p xtask --test scripts_bound_time_portably --test gates_measure_a_fresh_compiler)" ;;
        *) mapped=0 ;;
    esac
    [ $mapped -eq 1 ] || UNMAPPED="$UNMAPPED
  $f"
done <<EOF
$CHANGED
EOF

if [ -n "$SH_CHANGED" ]; then
    add 01 "bash -n under /bin/bash (3.2 on macOS) on the changed scripts" \
        "for s in$SH_CHANGED; do /bin/bash -n \"\$s\" || exit 1; done"
fi

if [ -n "$CHANGED_EXAMPLES" ]; then
    only="$(echo $CHANGED_EXAMPLES | tr ' ' ',')"
    add 55 "codegen build + run of the changed examples" "$XTASK build-run --only=$only --run"
fi

# A change to anything a falsifier proof depends on is re-proven here, so a
# local `--require-proofs` and the next incremental run agree with the tree.
# The release proves every gate itself and checks the proofs of the same run
# (`suite-verdict`, `harness --assemble`), so the ledger is not a release
# input. The run is
# incremental: it re-proves only gates whose proof-inputs digest changed (plus
# the canary), and carries the rest — seconds when nothing a proof reads moved.
if [ -n "$CHANGED" ]; then
    add 90 "falsifier proofs, incremental (commit docs/coverage/falsifier-proofs.json)" \
        "$HARNESS --verify-falsifiers"
fi

# The whole xtask suite subsumes its single-test steps.
case "$PLAN" in
    *"(cd rust && cargo test -p xtask)"*)
        PLAN="$(printf '%s\n' "$PLAN" | grep -v 'cargo test -p xtask --test')" ;;
esac
PLAN="$(printf '%s\n' "$PLAN" | sed '/^$/d' | LC_ALL=C sort -s -k1,1)"

echo "gates-for-change: base $BASE (merge base ${MB:0:12})"
n_changed=$(printf '%s\n' "$CHANGED" | sed '/^$/d' | wc -l | tr -d ' ')
echo "changed paths: $n_changed"
printf '%s\n' "$CHANGED" | sed '/^$/d' | sed 's/^/  /' | head -40
[ "$n_changed" -le 40 ] || echo "  … and $((n_changed - 40)) more"
if [ -n "$UNMAPPED" ]; then
    echo "UNMAPPED (no narrow gate; the release suite covers them):$UNMAPPED"
fi
echo
if [ -z "$PLAN" ]; then
    echo "plan: nothing to run."
    exit 0
fi
echo "plan:"
i=0
while IFS= read -r line; do
    i=$((i + 1))
    rest="${line#* }"
    printf '  %2d. %s\n      $ %s\n' "$i" "${rest%%|*}" "${rest#*|}"
done <<EOF
$PLAN
EOF

[ $DRY -eq 0 ] || exit 0

echo
failed=""
i=0
while IFS= read -r line; do
    i=$((i + 1))
    rest="${line#* }"
    label="${rest%%|*}"
    cmd="${rest#*|}"
    echo "==> [$i] $label"
    t0=$(date +%s)
    with_timeout 3600 bash -c "$cmd" </dev/null
    rc=$?
    echo "    [$i] exit $rc in $(( $(date +%s) - t0 ))s"
    if [ $rc -ne 0 ]; then
        failed="$failed
  [$i] $label (exit $rc)"
        [ $FAIL_FAST -eq 0 ] || break
    fi
done <<EOF
$PLAN
EOF

echo
if [ -n "$failed" ]; then
    echo "gates-for-change: FAIL$failed"
    exit 1
fi
echo "gates-for-change: PASS — the release workflow's full suite remains the merge/release gate."
