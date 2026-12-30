#!/usr/bin/env bash
#
# The supply-chain gates of the Sky repository (v0.33.0, P1a).
#
#   supply-chain.sh tools <tool>...        install pinned scanners (and cosign, which
#                                          the release job signs with), print their dir
#   supply-chain.sh govulncheck <dir>...   govulncheck each Go module (symbol level)
#   supply-chain.sh govulncheck-generated <example>...
#                                          govulncheck the Go modules a `sky build`
#                                          of each example wrote (sky-out/,
#                                          .split/*/sky-out/ for a Sky.Spa app,
#                                          .skyapp/<target>/ for a Std.App entry)
#   supply-chain.sh deny                   cargo-deny over rust/ (rust/deny.toml)
#   supply-chain.sh audit [<dir>]          cargo-audit over rust/Cargo.lock (or
#                                          <dir>/Cargo.lock), with the
#                                          rust/deny.toml ignore list
#   supply-chain.sh gosec [<dir>]          gosec over runtime-go (or the Go
#                                          module <dir>), scripts/ci/gosec.json
#   supply-chain.sh osv [--bundles]        OSV-Scanner over every lockfile; with
#                                          --bundles also the published
#                                          PostgreSQL, sky-llama and sky-trainer
#                                          bundle SBOMs and manifests
#   supply-chain.sh gitleaks-diff <base>   gitleaks over the commits <base>..HEAD
#   supply-chain.sh gitleaks-history       gitleaks over the whole history
#   supply-chain.sh per-commit             the per-commit tier (see below)
#   supply-chain.sh release [<part>...]    every scan, full history; a part
#                                          (history, go, deps) runs one leg
#
# PER-COMMIT TIER. The fast path runs on every commit: gitleaks over the
# commit range, govulncheck and gosec over runtime-go, the Go test-module ban
# and the ignore-list expiry check. The full path adds cargo-deny, cargo-audit
# and OSV-Scanner, and
# runs when a dependency file changed (CHANGED_FILES names them; empty or
# unset means "unknown", which takes the full path). A new advisory against an
# unchanged lockfile is caught by the release gate and the nightly sweep,
# which always run the full set.
#
# PINS. Every scanner is pinned by version AND by the SHA-256 of the archive
# downloaded (GitHub's release-asset digest). govulncheck has no binary
# release: it is installed with `go install` at a pinned version, and the
# module's go.sum hash is checked first (Go's checksum database checks the
# same hash, so a changed module cannot install under this pin).
#
# IGNORE LISTS. govulncheck and OSV-Scanner share osv-scanner.toml
# ([[IgnoredVulns]], each with `reason` and `effectiveUntil`); cargo-deny reads
# rust/deny.toml ([advisories] ignore, each reason starts `expires
# YYYY-MM-DD:`), and cargo-audit reads the SAME list (one list for the Rust
# lockfile). advisory-expiry-check.sh fails once a date has passed, and an
# entry past its date is not honoured here either.
#
# GOSEC. scripts/ci/gosec.json is the checked-in config. Every finding is
# triaged at its line: a real one is fixed, a false positive carries
# `// #nosec G<id> -- <reason>` (an annotation with no rule id or no reason
# fails this script). G104 (an unchecked error) is not run: it is a
# code-quality rule, not a security rule, and its 227 sites were reviewed
# once in v0.33.0 (the real ones fixed). testdata/ and rt/noisewasm/ are test
# fixtures and are not scanned. The rt package is larger than go/packages
# loads as one unit (it splits the file list), so gosec's type-checked SSA
# analyzers (G7xx) skip it; every AST rule runs.
#
# Tools install into $SKY_SC_TOOLS (default: $RUNNER_TEMP or $TMPDIR, outside
# the checkout). Nothing is installed system-wide.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PY="${PYTHON:-python3}"
SC_TOOLS="${SKY_SC_TOOLS:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sky-supply-chain-tools}"
# shellcheck source=../lib/with-timeout.sh
source "$ROOT/scripts/lib/with-timeout.sh"

# ── Pins ────────────────────────────────────────────────────────────────────
# name version platform url sha256 member
# platform is linux-x64 (CI) or darwin-arm64 (a maintainer's Mac). The
# cosign linux-x64 and linux-arm64 rows are also the Dockerfile's pins (the
# Dockerfile checks the release signature with cosign in its build stage);
# rust/crates/sky/tests/install_script_flow.rs keeps the two equal.
PINS=$(cat <<'EOF'
gitleaks 8.30.1 linux-x64 https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_linux_x64.tar.gz 551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb gitleaks
gitleaks 8.30.1 darwin-arm64 https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_darwin_arm64.tar.gz b40ab0ae55c505963e365f271a8d3846efbc170aa17f2607f13df610a9aeb6a5 gitleaks
osv-scanner 2.7.1 linux-x64 https://github.com/google/osv-scanner/releases/download/v2.7.1/osv-scanner_linux_amd64 fb7dab19a8bd9bbe5c3189f09d4b7ee1820c9553a23bac202648a56efd2f6ee8 -
osv-scanner 2.7.1 darwin-arm64 https://github.com/google/osv-scanner/releases/download/v2.7.1/osv-scanner_darwin_arm64 b22c02877a811c8f78956e8643efa554932b7378f590d13f8e97d4e9448a29f3 -
trivy 0.76.2 linux-x64 https://github.com/aquasecurity/trivy/releases/download/v0.76.2/trivy_0.76.2_Linux-64bit.tar.gz bc0fc726e017b8927a62b2d3531d7a84ee01769daf5c99ed866dced54089fdbf trivy
trivy 0.76.2 darwin-arm64 https://github.com/aquasecurity/trivy/releases/download/v0.76.2/trivy_0.76.2_macOS-ARM64.tar.gz ae7ea358326960406b703c77b2ac490190797d80b306b5b50c2a27221da0a5b8 trivy
cargo-deny 0.22.1 linux-x64 https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.1/cargo-deny-0.22.1-x86_64-unknown-linux-musl.tar.gz 13f7e825e9cb811c2f8de63f29b0f45851dfb53004029f0f2501af524728364d cargo-deny-0.22.1-x86_64-unknown-linux-musl/cargo-deny
cargo-deny 0.22.1 darwin-arm64 https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.1/cargo-deny-0.22.1-aarch64-apple-darwin.tar.gz 2afa2d672d2b2ee012835528d0c2acb73693ee973a8dc377db0e09d7d8dee9a2 cargo-deny-0.22.1-aarch64-apple-darwin/cargo-deny
cargo-cyclonedx 0.5.10 linux-x64 https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-0.5.10/cargo-cyclonedx-x86_64-unknown-linux-gnu.tar.xz 2e4ef64a53c0a38d4b7d805c593b5f47ecd29821e98d81e484d03abaa0edb95f cargo-cyclonedx-x86_64-unknown-linux-gnu/cargo-cyclonedx
cargo-cyclonedx 0.5.10 darwin-arm64 https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-0.5.10/cargo-cyclonedx-aarch64-apple-darwin.tar.xz 4c39e13494d51c9d7f63e2923e7afdb5648a7a806a9ed7684dbe3786d2e2d1da cargo-cyclonedx-aarch64-apple-darwin/cargo-cyclonedx
cyclonedx-gomod 1.12.0 linux-x64 https://github.com/CycloneDX/cyclonedx-gomod/releases/download/v1.12.0/cyclonedx-gomod_1.12.0_linux_amd64.tar.gz 004b9f5cc595b797fb5423e2ae4c97bcf0f18c712ed2faee1640b09e5efd6d15 cyclonedx-gomod
cargo-audit 0.23.0 linux-x64 https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv0.23.0/cargo-audit-x86_64-unknown-linux-musl-v0.23.0.tgz 4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811 cargo-audit-x86_64-unknown-linux-musl-v0.23.0/cargo-audit
cargo-audit 0.23.0 darwin-arm64 https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv0.23.0/cargo-audit-aarch64-apple-darwin-v0.23.0.tgz 84101204e5b8013c9a8d7251766aebdef3e7fa1a3ef040cde44d65b48b8c4056 cargo-audit-aarch64-apple-darwin-v0.23.0/cargo-audit
gosec 2.30.0 linux-x64 https://github.com/securego/gosec/releases/download/v2.30.0/gosec_2.30.0_linux_amd64.tar.gz 3fcce2c4e802ff4169217874602a7df355e9a37bcb6ffaa34b08f3d5f336cdfb gosec
gosec 2.30.0 darwin-arm64 https://github.com/securego/gosec/releases/download/v2.30.0/gosec_2.30.0_darwin_arm64.tar.gz cac8c480673fc179798402b6d86efc12b6bcf11c18bcf377fda02cc55846dd97 gosec
cyclonedx-gomod 1.12.0 darwin-arm64 https://github.com/CycloneDX/cyclonedx-gomod/releases/download/v1.12.0/cyclonedx-gomod_1.12.0_darwin_arm64.tar.gz 43dcd58b7a7ef9d84a2d21df9c6eeeb907d5b4ee2b1fe6c1330e5bc9b478281e cyclonedx-gomod
cosign 3.1.6 linux-x64 https://github.com/sigstore/cosign/releases/download/v3.1.6/cosign-linux-amd64 318a99ade4156a0c4113aa983b46c0a0830fa7896a096c63121ee47b610a94c6 -
cosign 3.1.6 darwin-arm64 https://github.com/sigstore/cosign/releases/download/v3.1.6/cosign-darwin-arm64 0ce6045c42e9f21427b3a8b70d54b130ca35cdd88a38358cc303fc6fec7366ba -
cosign 3.1.6 linux-arm64 https://github.com/sigstore/cosign/releases/download/v3.1.6/cosign-linux-arm64 bbb2ebc765f483cf9fac42da8763dddc2b55b350ee12ea0c44a520a6d6d52334 -
EOF
)
GOVULNCHECK_VERSION=v1.10.0
GOVULNCHECK_SUM='h1:W/Im35AGknunDiqBysVe9VoMfaeTJE7lptrD+1s//aE='

die() { echo "::error::supply-chain: $*" >&2; exit 1; }

platform() {
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) echo linux-x64 ;;
    Darwin-arm64) echo darwin-arm64 ;;
    *) die "no pinned scanner build for $(uname -s)-$(uname -m)" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# install_tool <name>: download, check the SHA-256, unpack into $SC_TOOLS.
install_tool() {
  local name="$1" plat line version url sum member
  plat="$(platform)"
  line="$(printf '%s\n' "$PINS" | awk -v n="$name" -v p="$plat" '$1==n && $3==p')"
  [ -n "$line" ] || die "no pin for $name on $plat"
  read -r _ version _ url sum member <<<"$line"
  mkdir -p "$SC_TOOLS"
  local stamp="$SC_TOOLS/.$name-$version-$sum"
  if [ -x "$SC_TOOLS/$name" ] && [ -e "$stamp" ]; then return 0; fi
  local dl="$SC_TOOLS/.dl-$name" got
  rm -f "$dl"
  curl -fsSL --retry 4 --retry-delay 3 -o "$dl" "$url" || die "download of $name $version failed"
  got="$(sha256_of "$dl")"
  [ "$got" = "$sum" ] || die "$name $version: SHA-256 $got, pinned $sum (refusing it)"
  if [ "$member" = "-" ]; then
    mv -f "$dl" "$SC_TOOLS/$name"
  else
    local x="$SC_TOOLS/.x-$name"
    rm -r "$x" 2>/dev/null || true
    mkdir -p "$x"
    case "$url" in
      *.tar.xz) tar -xJf "$dl" -C "$x" ;;
      *) tar -xzf "$dl" -C "$x" ;;
    esac
    mv -f "$x/$member" "$SC_TOOLS/$name"
    rm -r "$x" "$dl"
  fi
  chmod +x "$SC_TOOLS/$name"
  touch "$stamp"
}

install_govulncheck() {
  [ -x "$SC_TOOLS/govulncheck" ] && [ -e "$SC_TOOLS/.govulncheck-$GOVULNCHECK_VERSION" ] && return 0
  mkdir -p "$SC_TOOLS"
  # `go mod download -json` exits non-zero and prints an "Error" field instead
  # of "Sum" when the module proxy fails. Retry a few times, then fail naming
  # the proxy's error rather than a Python KeyError.
  local got="" out attempt
  for attempt in 1 2 3 4; do
    out="$(cd "$SC_TOOLS" && GOFLAGS=-mod=mod go mod download -json "golang.org/x/vuln@$GOVULNCHECK_VERSION" 2>&1 || true)"
    got="$(printf '%s' "$out" | "$PY" -I -c 'import json,sys
try:
    print(json.load(sys.stdin).get("Sum", ""))
except ValueError:
    print("")')"
    [ -n "$got" ] && break
    echo "golang.org/x/vuln@$GOVULNCHECK_VERSION: download attempt $attempt failed: $out" >&2
    sleep $((attempt * 5))
  done
  [ -n "$got" ] || die "golang.org/x/vuln@$GOVULNCHECK_VERSION: the module proxy gave no checksum after 4 attempts"
  [ "$got" = "$GOVULNCHECK_SUM" ] || die "golang.org/x/vuln@$GOVULNCHECK_VERSION: sum $got, pinned $GOVULNCHECK_SUM"
  (cd "$SC_TOOLS" && GOBIN="$SC_TOOLS" GOFLAGS=-mod=mod CGO_ENABLED=0 \
    go install "golang.org/x/vuln/cmd/govulncheck@$GOVULNCHECK_VERSION")
  touch "$SC_TOOLS/.govulncheck-$GOVULNCHECK_VERSION"
}

cmd_tools() {
  mkdir -p "$SC_TOOLS"
  local t
  for t in "$@"; do
    case "$t" in
      govulncheck) install_govulncheck ;;
      *) install_tool "$t" ;;
    esac
  done
  echo "$SC_TOOLS"
}

# ── govulncheck ─────────────────────────────────────────────────────────────
# The ignore list is osv-scanner.toml's [[IgnoredVulns]] (GO- ids are OSV ids).
# Only entries whose effectiveUntil is still in the future count.
ACTIVE_IGNORES_PY='
import sys, tomllib, datetime
with open(sys.argv[1], "rb") as f:
    doc = tomllib.load(f)
today = datetime.date.today()
for e in doc.get("IgnoredVulns", []):
    until = e.get("effectiveUntil", e.get("ignoreUntil"))
    if until is None:
        continue
    d = until.date() if isinstance(until, datetime.datetime) else until
    if isinstance(d, str):
        d = datetime.date.fromisoformat(d[:10])
    if d >= today:
        print(e["id"])
'

# Reads govulncheck -format json on stdin. Fails on a vulnerability that the
# code CALLS (a finding whose first frame names a function), unless the id is
# in the active ignore list (argv[1], one id per line).
GOVULN_VERDICT_PY='
import json, sys
ignored = set(open(sys.argv[1]).read().split())
label = sys.argv[2]
dec = json.JSONDecoder()
s = sys.stdin.read()
i = 0
osv = {}
called = {}
while i < len(s):
    while i < len(s) and s[i].isspace():
        i += 1
    if i >= len(s):
        break
    o, i = dec.raw_decode(s, i)
    if "osv" in o:
        osv[o["osv"]["id"]] = o["osv"].get("summary", "")
    f = o.get("finding")
    if f and f.get("trace") and f["trace"][0].get("function"):
        t = f["trace"][0]
        called.setdefault(f["osv"], set()).add(
            "%s@%s (fixed in %s)" % (t.get("module"), t.get("version"), f.get("fixed_version") or "no fix"))
bad = 0
for vid in sorted(called):
    tag = "ignored" if vid in ignored else "CALLED"
    print("  %-8s %s %s: %s" % (tag, vid, ", ".join(sorted(called[vid])), osv.get(vid, "")))
    if vid not in ignored:
        bad += 1
if bad:
    print("::error::govulncheck %s: %d called vulnerabilit%s; bump the module (or add a dated, reasoned osv-scanner.toml entry)" % (label, bad, "y" if bad == 1 else "ies"))
    sys.exit(1)
print("govulncheck %s: no called vulnerability" % label)
'

govulncheck_dir() {
  local dir="$1" label="${2:-$1}" out ign rc=0
  out="$(mktemp)"; ign="$(mktemp)"
  "$PY" -I -c "$ACTIVE_IGNORES_PY" "$ROOT/osv-scanner.toml" > "$ign"
  echo "── govulncheck $label"
  # Exit 0 even with findings in JSON mode; a non-zero exit is a load failure.
  (cd "$dir" && with_timeout 900 "$SC_TOOLS/govulncheck" -format json ./... > "$out") \
    || { rm -f "$out" "$ign"; die "govulncheck could not load $label"; }
  "$PY" -I -c "$GOVULN_VERDICT_PY" "$ign" "$label" < "$out" || rc=1
  rm -f "$out" "$ign"
  return "$rc"
}

cmd_govulncheck() {
  install_govulncheck
  local d rc=0
  for d in "$@"; do govulncheck_dir "$d" "$d" || rc=1; done
  return "$rc"
}

# The Go modules a `sky build` of an example wrote: sky-out/go.mod, and for a
# Sky.Spa app the split's backend and frontend (js/wasm) modules.
cmd_govulncheck_generated() {
  install_govulncheck
  local ex mod dir rc=0 n=0
  for ex in "$@"; do
    while IFS= read -r prog; do
      dir="$(dirname "$prog")"
      [ -f "$dir/go.mod" ] || continue
      n=$((n + 1))
      case "$dir" in
        */frontend/*|*/frontend) GOOS=js GOARCH=wasm govulncheck_dir "$dir" "${dir#"$ROOT"/} (js/wasm)" || rc=1 ;;
        *) govulncheck_dir "$dir" "${dir#"$ROOT"/}" || rc=1 ;;
      esac
    # A Std.App entry builds under .skyapp/<target>/ (and its Sky.Spa split
    # under .skyapp/<target>/.split/) and copies only the binary to sky-out/,
    # so every generated module under the example is found, wherever the
    # build put it. A generated module is a sky-out/ with the emitted
    # main.go: `sky install` of a project with Go dependencies writes a
    # sky-out/go.mod (the FFI resolution, no package) that is not a program.
    done < <(find "$ex/sky-out" "$ex/.split" "$ex/.skyapp" -name main.go -path '*sky-out/main.go' 2>/dev/null | sort)
  done
  [ "$n" -gt 0 ] || die "no generated Go module under $* (was the example built?)"
  return "$rc"
}

# ── cargo-deny ──────────────────────────────────────────────────────────────
cmd_deny() {
  install_tool cargo-deny
  echo "── cargo-deny (advisories, licences, bans, sources) over rust/Cargo.lock"
  (cd "$ROOT/rust" && with_timeout 900 "$SC_TOOLS/cargo-deny" --locked \
     check --hide-inclusion-graph advisories bans licenses sources)
}

# ── cargo-audit ─────────────────────────────────────────────────────────────
# The ignore list is rust/deny.toml's [advisories] ignore (the one cargo-deny
# reads). Only entries whose `expires YYYY-MM-DD:` date is today or later
# count. `--deny warnings` fails on an unmaintained, unsound or yanked crate
# too, as rust/deny.toml does.
DENY_ACTIVE_IGNORES_PY='
import sys, tomllib, datetime, re
with open(sys.argv[1], "rb") as f:
    doc = tomllib.load(f)
today = datetime.date.today()
for e in doc.get("advisories", {}).get("ignore", []):
    if not isinstance(e, dict):
        continue
    m = re.match(r"\s*expires\s+(\d{4}-\d{2}-\d{2})\s*:", str(e.get("reason", "")))
    if m and datetime.date.fromisoformat(m.group(1)) >= today:
        print(e["id"])
'

cmd_audit() {
  local dir="${1:-$ROOT/rust}"
  install_tool cargo-audit
  local ids=() id
  while IFS= read -r id; do
    [ -n "$id" ] && ids+=(--ignore "$id")
  done < <("$PY" -I -c "$DENY_ACTIVE_IGNORES_PY" "$ROOT/rust/deny.toml")
  echo "── cargo-audit over ${dir#"$ROOT"/}/Cargo.lock (${#ids[@]} ignore argument(s) from rust/deny.toml)"
  (cd "$dir" && with_timeout 900 "$SC_TOOLS/cargo-audit" audit \
     --db "$SC_TOOLS/advisory-db" --file Cargo.lock --deny warnings ${ids[@]+"${ids[@]}"})
}

# ── gosec ───────────────────────────────────────────────────────────────────
cmd_gosec() {
  local dir="${1:-$ROOT/runtime-go}"
  install_tool gosec
  local bad
  # Every suppression names its rule and its reason.
  bad="$(cd "$dir" && grep -rn --include='*.go' --exclude-dir=testdata '#nosec' . \
    | grep -Ev '#nosec G[0-9]+( G[0-9]+)* -- [^ ]' || true)"
  if [ -n "$bad" ]; then
    printf '%s\n' "$bad" >&2
    die "a #nosec annotation without a rule id and a reason (write: // #nosec G<id> -- <reason>)"
  fi
  echo "── gosec over ${dir#"$ROOT"/} (scripts/ci/gosec.json)"
  (cd "$dir" && GOOS=linux GOARCH=amd64 CGO_ENABLED=0 with_timeout 900 "$SC_TOOLS/gosec" \
     -quiet -conf "$ROOT/scripts/ci/gosec.json" -exclude=G104 \
     -exclude-dir=testdata -exclude-dir=noisewasm -fmt text ./...)
}

# ── OSV-Scanner ─────────────────────────────────────────────────────────────
# Every lockfile the repository tracks, found, not listed: a Go module added
# under examples/ (or anywhere) is scanned from its first commit. Before
# v0.33.0 this was a fixed list, and examples/11-fyne-stopwatch/stopwatch
# carried vulnerable golang.org/x modules that no gate read. The planted
# fixtures under tests/security-fixtures/ are stored as *.fixture and are not
# matched. These must always be present (a sanity floor for the discovery).
LOCKFILE_PATTERNS=('*Cargo.lock' '*package-lock.json' '*go.mod' 'runtime-go/rt/ai_train_assets/locks/*.txt')
LOCKFILES_REQUIRED=(rust/Cargo.lock runtime-go/go.mod package-lock.json
  runtime-go/rt/ai_train_assets/locks/unsloth-linux-x86_64-cuda13.txt)

lockfiles() {
  (cd "$ROOT" && git ls-files -- "${LOCKFILE_PATTERNS[@]}" ':!:tests/security-fixtures/**') \
    || die "git ls-files failed: the OSV scan finds its lockfiles with git"
}

# Builds one CycloneDX document from the published bundle SBOMs and
# manifests (argv: the download dir). A component gets a purl only where an
# OSV ecosystem exists for it (PyPI); C and C++ components (PostgreSQL and its
# vendored libraries, llama.cpp, MLX's C++ deps) have no OSV ecosystem and are
# listed as a notice so the gap is visible, never silently counted as scanned.
BUNDLE_CDX_PY='
import glob, json, os, sys
d = sys.argv[1]
comps, unmatched = [], []
def add(name, version, purl, origin):
    if purl:
        comps.append({"type": "library", "name": name, "version": version, "purl": purl})
    else:
        unmatched.append("%s %s (%s)" % (name, version, origin))
PYPI = {"mlx", "mlx-metal"}
for f in sorted(glob.glob(os.path.join(d, "*.spdx.json"))):
    for p in json.load(open(f)).get("packages", []):
        n, v = p.get("name", ""), p.get("versionInfo", "")
        add(n, v, "pkg:pypi/%s@%s" % (n.lower(), v) if n.lower() in PYPI else None, os.path.basename(f))
for f in sorted(glob.glob(os.path.join(d, "sbom-*.json"))):
    s = json.load(open(f))
    add("postgresql", s.get("postgres_version", "?"), None, os.path.basename(f))
    for o in s.get("shipped", []):
        note = o.get("note", "")
        if "core" not in note and "module" not in note:
            add(o.get("path", "?"), "", None, note)
for f in sorted(glob.glob(os.path.join(d, "*SHA256SUMS"))):
    for line in open(f):
        parts = line.split()
        if len(parts) == 2:
            add(parts[1], "", None, os.path.basename(f))
json.dump({"bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1, "components": comps},
          open(os.path.join(d, "bundles.cdx.json"), "w"))
print("bundle components with an OSV ecosystem: %d" % len(comps))
if unmatched:
    print("::notice::bundle components with no OSV ecosystem (pinned by SHA-256, not matchable by OSV): " + "; ".join(sorted(set(unmatched))[:40]))
'

fetch_bundle_manifests() {
  local d="$1"
  mkdir -p "$d"
  # The tags are the pins the runtime and the compiler carry (ai_pins.go,
  # ai_device.rs, the embedded-PostgreSQL resolver).
  gh release download postgres-bundle-v18.6 -R anzellai/sky -D "$d" -p 'sbom-*.json' --clobber
  gh release download sky-trainer-v0.1.1 -R anzellai/sky -D "$d" -p '*.sbom.spdx.json' --clobber
  gh release download sky-trainer-v0.1.1 -R anzellai/sky -p SHA256SUMS -O "$d/trainer-SHA256SUMS" --clobber
  gh release download sky-llama-b11200 -R anzellai/sky -p SHA256SUMS -O "$d/llama-SHA256SUMS" --clobber
}

cmd_osv() {
  install_tool osv-scanner
  local args=() f found
  found="$(lockfiles)"
  for f in "${LOCKFILES_REQUIRED[@]}"; do
    grep -qxF "$f" <<<"$found" || die "lockfile $f is not tracked (update LOCKFILES_REQUIRED)"
  done
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    [ -f "$ROOT/$f" ] || die "lockfile $f is tracked but missing on disk"
    case "$f" in
      *.txt) args+=(-L "requirements.txt:$ROOT/$f") ;;
      *) args+=(-L "$ROOT/$f") ;;
    esac
  done <<<"$found"
  echo "osv-scanner: $(printf '%s\n' "$found" | grep -c .) lockfile(s)"
  if [ "${1:-}" = --bundles ]; then
    local bd="${SC_TOOLS}/bundles"
    rm -r "$bd" 2>/dev/null || true
    fetch_bundle_manifests "$bd"
    "$PY" -I -c "$BUNDLE_CDX_PY" "$bd"
    args+=(-L "$bd/bundles.cdx.json")
  fi
  echo "── osv-scanner"
  (cd "$ROOT" && with_timeout 900 "$SC_TOOLS/osv-scanner" scan source \
     --config "$ROOT/osv-scanner.toml" "${args[@]}")
}

# ── gitleaks ────────────────────────────────────────────────────────────────
cmd_gitleaks_diff() {
  local base="${1:?gitleaks-diff needs a base commit}"
  install_tool gitleaks
  echo "── gitleaks over $base..HEAD"
  (cd "$ROOT" && with_timeout 600 "$SC_TOOLS/gitleaks" git --no-banner --redact -v \
     --config "$ROOT/.gitleaks.toml" --log-opts="$base..HEAD" .)
}

cmd_gitleaks_history() {
  # A shallow clone holds only its last commits, and gitleaks would pass over
  # them as if they were the whole history (#543 review).
  if [ "$(git -C "$ROOT" rev-parse --is-shallow-repository)" != "false" ]; then
    die "gitleaks-history needs the full history, and $ROOT is a shallow clone (fetch-depth 0)"
  fi
  install_tool gitleaks
  echo "── gitleaks over the full history"
  (cd "$ROOT" && with_timeout 1800 "$SC_TOOLS/gitleaks" git --no-banner --redact -v \
     --config "$ROOT/.gitleaks.toml" .)
}

# ── Tiers ───────────────────────────────────────────────────────────────────
DEP_FILES_RE='(^|/)(Cargo\.lock|Cargo\.toml|go\.mod|go\.sum|package-lock\.json|package\.json|deny\.toml|osv-scanner\.toml)$|^runtime-go/rt/ai_train_assets/locks/|^scripts/ci/supply-chain\.sh$'

cmd_per_commit() {
  local base="${SC_BASE:-}" full=1 rc=0
  if [ -n "${CHANGED_FILES:-}" ]; then
    if grep -Eq "$DEP_FILES_RE" <<<"$CHANGED_FILES"; then
      echo "a dependency file changed: full run"
    else
      full=0
      echo "no dependency file changed: fast path (cargo-deny and OSV run at release and nightly)"
    fi
  else
    echo "changed files unknown: full run"
  fi
  if [ -n "$base" ]; then cmd_gitleaks_diff "$base" || rc=1
  else echo "no base commit: gitleaks over the last commit"; cmd_gitleaks_diff HEAD~1 || rc=1; fi
  cmd_govulncheck "$ROOT/runtime-go" || rc=1
  cmd_gosec || rc=1
  bash "$ROOT/scripts/ci/go-test-module-ban.sh" || rc=1
  bash "$ROOT/scripts/ci/advisory-expiry-check.sh" || rc=1
  if [ "$full" = 1 ]; then
    cmd_deny || rc=1
    cmd_audit || rc=1
    cmd_osv || rc=1
  fi
  return "$rc"
}

# The release tier in parts, so the release workflow runs them as parallel
# legs of gate-supply-chain (#543): a slow runner ran gitleaks over the
# history and gosec about six times slower than usual (release run
# 52649288727: 4 min 44 s and 9 min 54 s), and the one job ran out of its
# 20 minutes. `release` with no part runs every part, in this order.
# tests/workflows_parse.rs checks that the workflow's matrix names each part
# once.
RELEASE_PARTS="history go deps"

# timed <label> <cmd...>: run the command and print how long it took, so a
# slow runner's log shows where the time went.
timed() {
  local label="$1" t0=$SECONDS rc=0
  shift
  "$@" || rc=$?
  echo "── $label: $((SECONDS - t0)) s (exit $rc)"
  return "$rc"
}

release_part() {
  local rc=0
  case "$1" in
    history)
      timed "gitleaks history" cmd_gitleaks_history || rc=1
      ;;
    go)
      timed "govulncheck" cmd_govulncheck "$ROOT/runtime-go" "$ROOT/tools/cldr-gen" \
        "$ROOT/tools/gen-time-zones" "$ROOT/tools/sky-ffi-inspect" "$ROOT/tools/skyliveload" \
        "$ROOT/tools/stackguard-lint" || rc=1
      timed "Go test-module ban" bash "$ROOT/scripts/ci/go-test-module-ban.sh" || rc=1
      timed "ignore-list expiry" bash "$ROOT/scripts/ci/advisory-expiry-check.sh" || rc=1
      timed "gosec" cmd_gosec || rc=1
      ;;
    deps)
      timed "cargo-deny" cmd_deny || rc=1
      timed "cargo-audit" cmd_audit || rc=1
      timed "osv-scanner (with bundles)" cmd_osv --bundles || rc=1
      ;;
    *) die "release: unknown part '$1' (the parts are: $RELEASE_PARTS)" ;;
  esac
  return "$rc"
}

cmd_release() {
  local rc=0 p
  # shellcheck disable=SC2086 # the part list splits on spaces
  for p in ${*:-$RELEASE_PARTS}; do
    release_part "$p" || rc=1
  done
  return "$rc"
}

main() {
  local c="${1:-}"
  [ -n "$c" ] || { sed -n '3,20p' "$0" >&2; exit 2; }
  shift
  case "$c" in
    tools) cmd_tools "$@" ;;
    govulncheck) cmd_govulncheck "$@" ;;
    govulncheck-generated) cmd_govulncheck_generated "$@" ;;
    deny) cmd_deny ;;
    audit) cmd_audit "$@" ;;
    gosec) cmd_gosec "$@" ;;
    osv) cmd_osv "$@" ;;
    gitleaks-diff) cmd_gitleaks_diff "$@" ;;
    gitleaks-history) cmd_gitleaks_history ;;
    per-commit) cmd_per_commit ;;
    release) cmd_release "$@" ;;
    *) echo "supply-chain.sh: unknown command $c" >&2; exit 2 ;;
  esac
}
main "$@"
