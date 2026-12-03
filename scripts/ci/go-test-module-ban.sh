#!/usr/bin/env bash
#
# Test-only Go modules never reach a shipped package (v0.32.6, P1a).
#
# runtime-go/go.mod requires miniredis (an in-memory Redis for the store and
# broker tests), and through it gopher-lua. Both are test tools: a non-test
# package that imports one of them would compile a fake Redis and a Lua
# interpreter into every Sky app. webview_go is a real dependency of the
# desktop backend only, and only through the build-tagged file named below.
#
# For each platform a Sky app builds for, this runs `go list -deps` over the
# module's NON-test packages (go list leaves _test.go files out unless -test
# is given) and fails when a banned module is reached, unless the import is
# on the ALLOWED list: a reason, and the exact build constraint of the one
# file that may import it.
#
# Usage: go-test-module-ban.sh [module-dir]   (default: runtime-go)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MOD="${1:-$ROOT/runtime-go}"

BANNED='github.com/alicebob/miniredis github.com/yuin/gopher-lua github.com/webview/webview_go'

# module|file (relative to the module)|required //go:build line|reason
ALLOWED='github.com/webview/webview_go|rt/webview.go|//go:build cgo && darwin|the Sky.Webview desktop backend (WKWebView); every other platform builds rt/webview_stub.go'

# GOOS GOARCH CGO_ENABLED: what `sky build` targets (servers, desktop, the
# Sky.Spa wasm client).
PLATFORMS='linux amd64 0
linux amd64 1
darwin arm64 0
darwin arm64 1
windows amd64 0
js wasm 0'

rc=0
while read -r goos goarch cgo; do
  # ImportPath, then each import, for every non-test package in the build.
  listing="$(cd "$MOD" && GOOS=$goos GOARCH=$goarch CGO_ENABLED=$cgo \
    go list -deps -f '{{.ImportPath}}{{range .Imports}} {{.}}{{end}}' ./...)" \
    || { echo "::error::go-test-module-ban: go list failed for $goos/$goarch cgo=$cgo" >&2; exit 1; }
  for banned in $BANNED; do
    # Packages of this module (not the banned module itself) importing it.
    importers="$(printf '%s\n' "$listing" | awk -v b="$banned" '
      $1 !~ "^"b { for (i = 2; i <= NF; i++) if (index($i, b) == 1) { print $1; break } }')"
    [ -z "$importers" ] && continue
    while IFS= read -r pkg; do
      dir="$(cd "$MOD" && GOOS=$goos GOARCH=$goarch CGO_ENABLED=$cgo go list -f '{{.Dir}}' "$pkg")"
      files="$(cd "$MOD" && GOOS=$goos GOARCH=$goarch CGO_ENABLED=$cgo go list -f '{{range .GoFiles}}{{.}} {{end}}{{range .CgoFiles}}{{.}} {{end}}' "$pkg")"
      for f in $files; do
        grep -q "\"$banned" "$dir/$f" || continue
        if [ "$dir" = "$MOD" ]; then rel="$f"; else rel="${dir#"$MOD"/}/$f"; fi
        rule="$(printf '%s\n' "$ALLOWED" | awk -F'|' -v m="$banned" -v r="$rel" '$1==m && $2==r {print $3}')"
        if [ -n "$rule" ] && grep -qxF "$rule" "$dir/$f"; then
          echo "allowed: $rel imports $banned on $goos/$goarch cgo=$cgo ($rule)"
        else
          echo "::error::go-test-module-ban: $rel (non-test) imports $banned on $goos/$goarch cgo=$cgo; a test-only module must only be imported from _test.go files" >&2
          rc=1
        fi
      done
    done <<<"$importers"
  done
done <<<"$PLATFORMS"
[ "$rc" = 0 ] && echo "go-test-module-ban: no non-test package of $(basename "$MOD") reaches a test-only module"
exit "$rc"
