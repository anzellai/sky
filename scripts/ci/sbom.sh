#!/usr/bin/env bash
#
# CycloneDX SBOMs of what a Sky release ships (v0.32.6, P1a):
#
#   sbom-sky-compiler.cdx.json  the `sky` binary's Rust crates (cargo cyclonedx
#                               over rust/crates/sky, normal dependencies)
#   sbom-sky-runtime.cdx.json   the Go runtime module that every Sky build
#                               embeds and compiles into the app
#                               (cyclonedx-gomod over runtime-go, no tests)
#
# The release job publishes both as release assets and attests them against
# every archive (actions/attest-sbom), so `gh attestation verify <archive> -R
# anzellai/sky --predicate-type https://cyclonedx.org/bom` proves which SBOM
# belongs to a binary. The tools are the pinned builds from supply-chain.sh.
#
# Usage: sbom.sh <out-dir>
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${1:?usage: sbom.sh <out-dir>}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
TOOLS="$(bash "$ROOT/scripts/ci/supply-chain.sh" tools cargo-cyclonedx cyclonedx-gomod | tail -1)"

# cargo-cyclonedx writes a file beside EVERY workspace crate's Cargo.toml; the
# `sky` crate's is the binary's SBOM, and the others are removed.
TMPNAME="sky-sbom-$$"
(cd "$ROOT/rust/crates/sky" && "$TOOLS/cargo-cyclonedx" cyclonedx --format json \
   --spec-version 1.5 --no-build-deps --override-filename "$TMPNAME")
mv -f "$ROOT/rust/crates/sky/$TMPNAME.json" "$OUT/sbom-sky-compiler.cdx.json"
find "$ROOT/rust/crates" -name "$TMPNAME.json" -exec rm {} +

(cd "$ROOT/runtime-go" && "$TOOLS/cyclonedx-gomod" mod -json -licenses \
   -output-version 1.5 -output "$OUT/sbom-sky-runtime.cdx.json" .)

"${PYTHON:-python3}" -I - "$OUT" <<'PY'
import json, os, sys
d = sys.argv[1]
for name in ("sbom-sky-compiler.cdx.json", "sbom-sky-runtime.cdx.json"):
    doc = json.load(open(os.path.join(d, name)))
    n = len(doc.get("components", []))
    if doc.get("bomFormat") != "CycloneDX" or n < 5:
        print("::error::sbom.sh: %s is not a CycloneDX SBOM with components (%d)" % (name, n))
        sys.exit(1)
    print("%s: CycloneDX %s, %d components" % (name, doc.get("specVersion"), n))
PY
