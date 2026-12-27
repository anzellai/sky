#!/usr/bin/env bash
# scripts/ci/strip-test-executables.sh — drop the DWARF debug sections from the
# executables one `cargo test --no-run --message-format=json...` built, before
# `cargo nextest archive` packs them, so every test leg downloads and writes
# about a tenth of the bytes.
#
# Usage: scripts/ci/strip-test-executables.sh <cargo-build-messages.jsonl>
#
# The sky test archive held 4.0 GB of binaries, about 90 % of it DWARF (the
# `sky` binary: 380 MB, 38 MB with `--strip-debug`), and each test leg wrote
# all of it to the runner's disk before its first test: 8-15 s on most
# runners, 190 s on one (rust-ci run 52023773742, test-sky leg 1).
#
# `--strip-debug` keeps the symbol table, so a backtrace still names every
# function, and a panic message still names its file:line (that comes from the
# panic's Location, not from DWARF). Nothing a test asserts reads DWARF.
#
# Each file is rewritten IN PLACE (`cat stripped > file`): cargo hardlinks
# `target/debug/<bin>` to `target/debug/deps/<bin>-<hash>`, and a strip that
# replaced the inode would leave the other name unstripped, to be linked back
# over the stripped one by the next cargo call. A newer output keeps the unit
# fresh, so the archive step that follows rebuilds and relinks nothing; it
# fails here, not silently, if a listed executable is missing.
set -euo pipefail

msgs="${1:?usage: strip-test-executables.sh <cargo-build-messages.jsonl>}"
[ -s "$msgs" ] || { echo "strip-test-executables: $msgs is empty" >&2; exit 1; }
command -v strip >/dev/null || { echo "strip-test-executables: no strip on PATH (install binutils)" >&2; exit 1; }
command -v jq >/dev/null || { echo "strip-test-executables: no jq on PATH (install jq)" >&2; exit 1; }

list="$(mktemp)"
trap 'rm -f "$list"' EXIT
jq -r 'select(.reason == "compiler-artifact" and .executable != null) | .executable' "$msgs" \
    | sort -u > "$list"
count="$(wc -l < "$list" | tr -d ' ')"
if [ "$count" -eq 0 ]; then
    echo "strip-test-executables: no executables in $msgs; the build messages are not what this expects" >&2
    exit 1
fi
while IFS= read -r f; do
    [ -f "$f" ] || { echo "strip-test-executables: $f is listed but missing" >&2; exit 1; }
done < "$list"

size() { xargs -d '\n' du -cb < "$list" | tail -1 | cut -f1; }
before="$(size)"
# One file per process, 4 at a time (the runner's cores).
xargs -d '\n' -P "$(nproc)" -I{} sh -c 'strip --strip-debug -o "$1.nodebug" "$1" && cat "$1.nodebug" > "$1" && rm -f "$1.nodebug"' _ {} < "$list"
after="$(size)"
echo "strip-test-executables: $count executables, $((before / 1048576)) MiB -> $((after / 1048576)) MiB"
