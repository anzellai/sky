#!/usr/bin/env bash
#
# Proves each supply-chain gate CAN fail (v0.33.0, P1a). Each falsifier feeds
# a gate a planted defect from tests/security-fixtures/ and requires the gate
# to go red. A gate that stays green on its planted defect fails this script.
#
#   govulncheck  a module calling golang-jwt/jwt v5.2.1 (GO-2025-3553)
#   cargo-deny   a Cargo.lock holding url 2.5.8 (RUSTSEC-2026-0592)
#   cargo-audit  the same Cargo.lock (cargo-audit with the rust/deny.toml
#                ignore list)
#   gosec        a Go module that hashes with crypto/md5 (G401 / G501), and
#                a #nosec annotation with no reason
#   cargo-deny-wildcard
#                the same crate depending on `url = "*"` (wildcards = "deny")
#   gitleaks     a fake private key (tests/security-fixtures/leak.txt), which
#                the normal run allow-lists
#   trivy        an old digest of the Dockerfile's base image
#   module-ban   a non-test file importing miniredis
#   settings     repository settings JSON with secret scanning off
#   expiry       an expired ignore entry (osv-scanner.toml and deny.toml forms)
#   codeql       exec.Command on request input; needs CODEQL=<codeql binary>
#                and is run by gate-codeql (go leg), not by the default set
#
# Usage: supply-chain-falsify.sh [name...]   (default: all but codeql)
# The fixtures' module files are stored as *.fixture so no scanner, Dependabot
# or the dependency graph reads them as part of the repository; each
# falsifier copies its fixture into a scratch directory first.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
FX="$ROOT/tests/security-fixtures"
SC="$ROOT/scripts/ci/supply-chain.sh"
PY="${PYTHON:-python3}"
SC_TOOLS="${SKY_SC_TOOLS:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sky-supply-chain-tools}"
export SKY_SC_TOOLS="$SC_TOOLS" PYTHON="$PY"
SCRATCH="$(mktemp -d)"
trap 'rm -r "$SCRATCH"' EXIT

failed=()
# expect_red <name> <cmd...>: the command must exit non-zero.
expect_red() {
  local name="$1"; shift
  local log="$SCRATCH/$name.log"
  if "$@" >"$log" 2>&1; then
    echo "::error::falsifier $name: the gate stayed GREEN on its planted defect"
    tail -20 "$log"
    failed+=("$name")
  else
    echo "falsifier $name: RED as required"
    grep -E 'error|CALLED|leak|expired|disabled|imports|vulnerab|HIGH|CRITICAL|go/command-injection' "$log" | head -4 | sed "s/^/    /" || true
  fi
}

stage() { # stage <fixture-dir> <dest>: copy, renaming *.fixture
  local src="$1" dst="$2" f
  mkdir -p "$dst"
  cp -R "$src/." "$dst/"
  while IFS= read -r f; do mv -f "$f" "${f%.fixture}"; done < <(find "$dst" -name '*.fixture')
}

f_govulncheck() {
  stage "$FX/go-vuln-jwt" "$SCRATCH/govuln"
  expect_red govulncheck bash "$SC" govulncheck "$SCRATCH/govuln"
}

f_cargo_deny() {
  stage "$FX/rustsec-lock" "$SCRATCH/rustsec"
  bash "$SC" tools cargo-deny >/dev/null
  # The repository's deny.toml, so the same policy is what goes red.
  cp -f "$ROOT/rust/deny.toml" "$SCRATCH/rustsec/deny.toml"
  expect_red cargo-deny bash -c "cd '$SCRATCH/rustsec' && '$SC_TOOLS/cargo-deny' --locked check advisories"
}

f_cargo_audit() {
  stage "$FX/rustsec-lock" "$SCRATCH/audit"
  expect_red cargo-audit bash "$SC" audit "$SCRATCH/audit"
}

f_gosec() {
  mkdir -p "$SCRATCH/gosec-md5" "$SCRATCH/gosec-reasonless"
  printf 'module falsify\n\ngo 1.26\n' > "$SCRATCH/gosec-md5/go.mod"
  printf 'package falsify\n\nimport "crypto/md5"\n\nfunc Sum(b []byte) [16]byte { return md5.Sum(b) }\n' \
    > "$SCRATCH/gosec-md5/weak.go"
  expect_red gosec bash "$SC" gosec "$SCRATCH/gosec-md5"
  printf 'module falsify\n\ngo 1.26\n' > "$SCRATCH/gosec-reasonless/go.mod"
  printf 'package falsify\n\nvar Token = "x" // #nosec G101\n' > "$SCRATCH/gosec-reasonless/token.go"
  expect_red gosec-nosec-reason bash "$SC" gosec "$SCRATCH/gosec-reasonless"
}

f_cargo_deny_wildcard() {
  # The same fixture crate with its dependency written `url = "*"`: the
  # `wildcards = "deny"` ban must refuse it (bans only, so the advisory above
  # cannot be what turns it red).
  stage "$FX/rustsec-lock" "$SCRATCH/wildcard"
  bash "$SC" tools cargo-deny >/dev/null
  cp -f "$ROOT/rust/deny.toml" "$SCRATCH/wildcard/deny.toml"
  "$PY" -I -c 'import sys; p=sys.argv[1]; s=open(p).read(); assert "url = \"=2.5.8\"" in s; open(p,"w").write(s.replace("url = \"=2.5.8\"", "url = \"*\""))' "$SCRATCH/wildcard/Cargo.toml"
  expect_red cargo-deny-wildcard bash -c "cd '$SCRATCH/wildcard' && '$SC_TOOLS/cargo-deny' --locked check bans"
}

f_gitleaks() {
  bash "$SC" tools gitleaks >/dev/null
  # The default rules WITHOUT the repository allow-list: the planted key must
  # be found. (The normal run uses .gitleaks.toml, which allow-lists it.)
  printf '[extend]\nuseDefault = true\n' > "$SCRATCH/gitleaks-default.toml"
  expect_red gitleaks "$SC_TOOLS/gitleaks" dir --no-banner --redact \
    --config "$SCRATCH/gitleaks-default.toml" "$FX/leak.txt"
  # And the normal configuration must NOT report it (it is allow-listed).
  if ! "$SC_TOOLS/gitleaks" dir --no-banner --redact --config "$ROOT/.gitleaks.toml" \
       "$FX/leak.txt" >"$SCRATCH/gitleaks-allow.log" 2>&1; then
    echo "::error::falsifier gitleaks: .gitleaks.toml does not allow-list tests/security-fixtures/leak.txt"
    failed+=("gitleaks-allowlist")
  fi
}

f_trivy() {
  bash "$SC" tools trivy >/dev/null
  local img
  img="$(grep -v '^#' "$FX/old-base-image.txt" | grep -m1 .)"
  expect_red trivy "$SC_TOOLS/trivy" image --quiet --image-src remote --platform linux/amd64 \
    --scanners vuln --severity HIGH,CRITICAL --ignore-unfixed --exit-code 1 "$img"
}

f_module_ban() {
  stage "$FX/miniredis-import" "$SCRATCH/modban"
  expect_red module-ban bash "$ROOT/scripts/ci/go-test-module-ban.sh" "$SCRATCH/modban"
}

f_settings() {
  expect_red settings bash "$ROOT/scripts/ci/repo-settings-check.sh" "$FX/repo-settings-scanning-off.json"
  expect_red settings-no-admin bash "$ROOT/scripts/ci/repo-settings-check.sh" "$FX/repo-settings-no-admin.json"
}

f_expiry() {
  expect_red expiry-osv bash "$ROOT/scripts/ci/advisory-expiry-check.sh" --osv "$FX/osv-expired.toml"
  expect_red expiry-deny bash "$ROOT/scripts/ci/advisory-expiry-check.sh" --deny "$FX/deny-expired.toml"
}

# CodeQL: build a database of the sink fixture and run the command-injection
# query. Red = the query reports the sink.
f_codeql() {
  : "${CODEQL:?the codeql falsifier needs CODEQL=<path to the codeql binary>}"
  stage "$FX/codeql-sink" "$SCRATCH/codeql-src"
  "$CODEQL" database create "$SCRATCH/codeql-db" --language=go \
    --source-root "$SCRATCH/codeql-src" --command 'go build ./...' --overwrite >/dev/null
  mkdir -p "$SCRATCH/codeql-sarif"
  "$CODEQL" database analyze "$SCRATCH/codeql-db" codeql/go-queries:Security/CWE-078/CommandInjection.ql \
    --format=sarif-latest --output "$SCRATCH/codeql-sarif/go.sarif" --download >/dev/null
  # The release gate's own verdict script, with no false-positive file: the
  # planted HIGH result must fail it.
  expect_red codeql "$PY" -I "$ROOT/scripts/ci/codeql-gate.py" "$SCRATCH/codeql-sarif" none --root "$SCRATCH/codeql-src"
}

all=(govulncheck cargo-deny cargo-audit gosec cargo-deny-wildcard gitleaks trivy module-ban settings expiry)
[ "$#" -gt 0 ] && all=("$@")
for f in "${all[@]}"; do
  case "$f" in
    govulncheck) f_govulncheck ;;
    cargo-deny) f_cargo_deny ;;
    cargo-audit) f_cargo_audit ;;
    gosec) f_gosec ;;
    cargo-deny-wildcard) f_cargo_deny_wildcard ;;
    gitleaks) f_gitleaks ;;
    trivy) f_trivy ;;
    module-ban) f_module_ban ;;
    settings) f_settings ;;
    expiry) f_expiry ;;
    codeql) f_codeql ;;
    *) echo "supply-chain-falsify.sh: unknown falsifier $f" >&2; exit 2 ;;
  esac
done
if [ "${#failed[@]}" -gt 0 ]; then
  echo "::error::supply-chain falsifiers that did not go red: ${failed[*]}"
  exit 1
fi
echo "every supply-chain falsifier went red on its planted defect: ${all[*]}"
