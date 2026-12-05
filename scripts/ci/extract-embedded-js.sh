#!/usr/bin/env bash
#
# Writes the browser JavaScript that the Go runtime carries as string
# constants (the Sky.Live client liveClientJS, the console shell, the widget
# islands, the Sky.Spa boot loader, the device AI worker, ...) out as .js
# files, so CodeQL's JavaScript analysis can read it (v0.32.6, P1a). The
# runtime is not changed: the files are written to a scratch directory.
#
# Every top-level `const` or `var` in a non-test .go file of runtime-go/rt
# whose name ends in JS (or Js) and whose value is a string built from
# literals and other such names is evaluated. Only the roots are written: a
# constant that is part of a larger one (liveScrollClientJS inside
# liveClientJS) is analysed inside it, once.
#
# Usage: extract-embedded-js.sh <out-dir>
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${1:?usage: extract-embedded-js.sh <out-dir>}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -r "$TMP"' EXIT

cat > "$TMP/main.go" <<'GO'
package main

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

func isJSName(n string) bool { return strings.HasSuffix(n, "JS") || strings.HasSuffix(n, "Js") }

func main() {
	dir, out := os.Args[1], os.Args[2]
	fset := token.NewFileSet()
	exprs := map[string]ast.Expr{}
	files := map[string]string{}
	paths, _ := filepath.Glob(filepath.Join(dir, "*.go"))
	sort.Strings(paths)
	for _, p := range paths {
		if strings.HasSuffix(p, "_test.go") {
			continue
		}
		f, err := parser.ParseFile(fset, p, nil, 0)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		for _, d := range f.Decls {
			g, ok := d.(*ast.GenDecl)
			if !ok || (g.Tok != token.CONST && g.Tok != token.VAR) {
				continue
			}
			for _, s := range g.Specs {
				vs := s.(*ast.ValueSpec)
				for i, n := range vs.Names {
					if i < len(vs.Values) && isJSName(n.Name) {
						if _, seen := exprs[n.Name]; !seen {
							exprs[n.Name] = vs.Values[i]
							files[n.Name] = filepath.Base(p)
						}
					}
				}
			}
		}
	}
	used := map[string]bool{}
	var eval func(e ast.Expr) (string, bool)
	eval = func(e ast.Expr) (string, bool) {
		switch x := e.(type) {
		case *ast.BasicLit:
			if x.Kind != token.STRING {
				return "", false
			}
			s, err := strconv.Unquote(x.Value)
			return s, err == nil
		case *ast.ParenExpr:
			return eval(x.X)
		case *ast.BinaryExpr:
			if x.Op != token.ADD {
				return "", false
			}
			a, ok1 := eval(x.X)
			b, ok2 := eval(x.Y)
			return a + b, ok1 && ok2
		case *ast.Ident:
			v, ok := exprs[x.Name]
			if !ok {
				return "", false
			}
			used[x.Name] = true
			return eval(v)
		}
		return "", false
	}
	values := map[string]string{}
	names := make([]string, 0, len(exprs))
	for n := range exprs {
		names = append(names, n)
	}
	sort.Strings(names)
	for _, n := range names {
		if v, ok := eval(exprs[n]); ok && strings.TrimSpace(v) != "" {
			values[n] = v
		}
	}
	wrote := 0
	for _, n := range names {
		v, ok := values[n]
		if !ok || used[n] {
			continue
		}
		head := "// Extracted from runtime-go/rt/" + files[n] + " (" + n + ") for CodeQL; not a source file.\n"
		if err := os.WriteFile(filepath.Join(out, n+".js"), []byte(head+v), 0o644); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		fmt.Printf("%-28s %7d bytes  (%s)\n", n+".js", len(v), files[n])
		wrote++
	}
	if wrote == 0 {
		fmt.Fprintln(os.Stderr, "extract-embedded-js: no JavaScript constant found; the naming rule no longer matches the runtime")
		os.Exit(1)
	}
}
GO
(cd "$TMP" && printf 'module extractjs\n\ngo 1.26.0\n' > go.mod && GOFLAGS=-mod=mod go run . "$ROOT/runtime-go/rt" "$OUT")
