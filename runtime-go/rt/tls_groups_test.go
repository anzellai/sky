//go:build !js

package rt

// Gate: no TLS configuration in the runtime weakens Go's defaults.
//
// Go's crypto/tls offers the hybrid post-quantum group X25519MLKEM768 by
// default and negotiates TLS 1.2 at least. A `tls.Config` that sets
// CurvePreferences replaces that list, so it must keep X25519MLKEM768 and
// must not be lattice-only (a pure ML-KEM group with no classical half); a
// MinVersion must be TLS 1.2 or higher. This scans every non-test Go file
// under runtime-go: `tls.Config{...}` literals and `x.CurvePreferences = ...`
// / `x.MinVersion = ...` assignments.
//
// Falsifier: TestTLSGateFindsAWeakConfig plants
// `tls.Config{CurvePreferences: []tls.CurveID{tls.X25519}}` and requires a
// finding.

import (
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
)

func tlsSelName(e ast.Expr, pkg string) string {
	if sel, ok := e.(*ast.SelectorExpr); ok {
		if id, ok := sel.X.(*ast.Ident); ok && id.Name == pkg {
			return sel.Sel.Name
		}
	}
	return ""
}

// checkCurves inspects a CurvePreferences value. Requiring the hybrid
// X25519MLKEM768 also rules out a lattice-only list: the hybrid carries a
// classical X25519 half.
func checkCurves(v ast.Expr, pkg string) string {
	lit, ok := v.(*ast.CompositeLit)
	if !ok {
		return "CurvePreferences is not a literal list, so it cannot be checked"
	}
	for _, el := range lit.Elts {
		if tlsSelName(el, pkg) == "X25519MLKEM768" {
			return ""
		}
	}
	return "CurvePreferences leaves out X25519MLKEM768 (hybrid post-quantum)"
}

func checkMinVersion(v ast.Expr, pkg string) string {
	switch tlsSelName(v, pkg) {
	case "VersionTLS12", "VersionTLS13":
		return ""
	case "VersionTLS10", "VersionTLS11", "VersionSSL30":
		return "MinVersion is below TLS 1.2"
	}
	return "MinVersion is not a tls.VersionTLS12 / VersionTLS13 constant, so it cannot be checked"
}

func tlsFindings(t *testing.T, root string) []string {
	t.Helper()
	var out []string
	fset := token.NewFileSet()
	err := filepath.Walk(root, func(p string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		if info.IsDir() || !strings.HasSuffix(p, ".go") || strings.HasSuffix(p, "_test.go") {
			return nil
		}
		f, perr := parser.ParseFile(fset, p, nil, parser.SkipObjectResolution)
		if perr != nil {
			return perr
		}
		pkg := ""
		for _, imp := range f.Imports {
			if path, _ := strconv.Unquote(imp.Path.Value); path == "crypto/tls" {
				pkg = "tls"
				if imp.Name != nil {
					pkg = imp.Name.Name
				}
			}
		}
		if pkg == "" {
			return nil
		}
		at := func(n ast.Node, msg string) {
			rel, _ := filepath.Rel(root, p)
			out = append(out, rel+":"+strconv.Itoa(fset.Position(n.Pos()).Line)+": "+msg)
		}
		check := func(field string, v ast.Expr, n ast.Node) {
			var msg string
			switch field {
			case "CurvePreferences":
				msg = checkCurves(v, pkg)
			case "MinVersion":
				msg = checkMinVersion(v, pkg)
			}
			if msg != "" {
				at(n, msg)
			}
		}
		ast.Inspect(f, func(n ast.Node) bool {
			switch x := n.(type) {
			case *ast.CompositeLit:
				if tlsSelName(x.Type, pkg) != "Config" {
					return true
				}
				for _, el := range x.Elts {
					if kv, ok := el.(*ast.KeyValueExpr); ok {
						if k, ok := kv.Key.(*ast.Ident); ok {
							check(k.Name, kv.Value, kv)
						}
					}
				}
			case *ast.AssignStmt:
				for i, lhs := range x.Lhs {
					if sel, ok := lhs.(*ast.SelectorExpr); ok && i < len(x.Rhs) {
						check(sel.Sel.Name, x.Rhs[i], x)
					}
				}
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return out
}

func TestRuntimeTLSConfigsKeepHybridPQAndTLS12(t *testing.T) {
	if f := tlsFindings(t, ".."); len(f) != 0 {
		t.Fatalf("a TLS configuration weakens Go's defaults:\n  %s", strings.Join(f, "\n  "))
	}
}

func TestTLSGateFindsAWeakConfig(t *testing.T) {
	root := t.TempDir()
	src := `package rt

import "crypto/tls"

var a = &tls.Config{CurvePreferences: []tls.CurveID{tls.X25519}}
var b = &tls.Config{MinVersion: tls.VersionTLS10}
var c = &tls.Config{CurvePreferences: []tls.CurveID{tls.X25519MLKEM768, tls.X25519}, MinVersion: tls.VersionTLS13}

func f(cfg *tls.Config) { cfg.CurvePreferences = []tls.CurveID{tls.CurveP256} }
`
	if err := os.WriteFile(filepath.Join(root, "x.go"), []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	got := tlsFindings(t, root)
	if len(got) != 3 {
		t.Fatalf("want 3 findings (X25519 only, TLS 1.0, P-256 only by assignment), got %v", got)
	}
}
