#!/usr/bin/env bash
# scripts/ci/test-archive-cargo-config.sh — print the `--config` flags the CI
# sky test archive is built with: no debug info for the workspace's own
# crates. Run from rust/ (it reads Cargo.toml's workspace members).
#
# The archive's test executables lose their DWARF anyway
# (scripts/ci/strip-test-executables.sh), so generating it for the workspace
# crates only costs compile and link time. The workspace crates are rebuilt
# in every CI run (rust-cache saves only the dependencies), so a profile
# override for them makes no cached dependency stale. Dependencies keep the
# profile's debug setting, and the strip drops theirs. Debug assertions and
# overflow checks are separate settings and stay as the profile has them.
#
# Both the build and `cargo nextest archive` must pass the same flags, or the
# archive step rebuilds.
set -euo pipefail
manifest="${1:-Cargo.toml}"
[ -f "$manifest" ] || { echo "test-archive-cargo-config: no $manifest (run from rust/)" >&2; exit 1; }
members="$(awk '/^members = \[/ { on = 1; next } on && /^\]/ { exit } on { gsub(/[",[:space:]]/, ""); sub(/^crates\//, ""); if ($0 != "") print }' "$manifest")"
[ -n "$members" ] || { echo "test-archive-cargo-config: no workspace members in $manifest" >&2; exit 1; }
for m in $members; do
    printf -- '--config profile.dev.package.%s.debug=0 ' "$m"
done
