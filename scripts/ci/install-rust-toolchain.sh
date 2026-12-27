#!/usr/bin/env bash
# Install the toolchain rust/rust-toolchain.toml pins (channel, profile,
# components), plus any extra components given as a comma list in $1.
# Used by .github/actions/rust-toolchain. Prints the rustc it installed.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FILE="$ROOT/rust/rust-toolchain.toml"
channel="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' "$FILE")"
profile="$(sed -n 's/^profile *= *"\([^"]*\)".*/\1/p' "$FILE")"
comps="$(sed -n 's/^components *= *\[\(.*\)\].*/\1/p' "$FILE" | tr -d ' "')"
if [ -z "$channel" ]; then
    echo "install-rust-toolchain: no channel in $FILE" >&2
    exit 1
fi
extra="${1:-}"
[ -n "$extra" ] && comps="${comps:+$comps,}$extra"
if ! command -v rustup >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 --retry 10 --retry-connrefused --location \
        --silent --show-error --fail https://sh.rustup.rs | sh -s -- --default-toolchain none -y
    echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
    export PATH="$HOME/.cargo/bin:$PATH"
fi
args=(toolchain install "$channel" --profile "${profile:-minimal}" --no-self-update)
[ -n "$comps" ] && args+=(--component "$comps")
for attempt in 1 2 3; do
    if rustup "${args[@]}"; then
        break
    fi
    [ "$attempt" = 3 ] && exit 1
    sleep $((attempt * 5))
done
{
    echo "CARGO_INCREMENTAL=0"
    echo "CARGO_TERM_COLOR=always"
} >> "$GITHUB_ENV"
(cd "$ROOT/rust" && rustc --version)
