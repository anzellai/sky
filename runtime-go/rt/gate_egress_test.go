//go:build !js

package rt

// gate_egress_test.go — the egress gate (v0.32.6, P11).
//
// Every outbound connection of the runtime must come from skyDialer and every
// redirect must go through skyCheckRedirect (http_egress.go). This gate parses
// every non-test Go file under runtime-go and fails on:
//
//   - a composite literal of http.Client, http.Transport or net.Dialer
//     (`&http.Client{`, `http.Transport{…}`, `net.Dialer{`);
//   - any use of http.DefaultClient or http.DefaultTransport (both dial
//     with the standard library's unchecked dialer);
//   - a websocket.DialOptions literal with no HTTPClient field (coder/websocket
//     then falls back to http.DefaultClient).
//
// outside http_egress.go and the reasoned allowlist below. The import name of
// each package is resolved per file, so an aliased import is caught too.
//
// TestEgressGateFalsifier runs the same scan over planted fixtures under
// testdata/egress-gate/ and requires it to report each one: the gate is
// proven able to fail.

import (
	"go/ast"
	"go/parser"
	"go/token"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

// egressGateAllowlist names files (relative to runtime-go, slash-separated)
// that may build a client, transport or dialer themselves, each with its
// reason. http_egress.go is the egress module itself.
var egressGateAllowlist = map[string]string{
	"rt/http_egress.go": "the egress module: skyDialer, skyCheckRedirect, newSkyClient and the per-policy pools",
}

// scanEgressViolations returns "file:line: what" for every violation under
// root, skipping _test.go files, testdata directories (unless includeTestdata)
// and allowlisted files.
func scanEgressViolations(t *testing.T, root string, includeTestdata bool) []string {
	t.Helper()
	var out []string
	fset := token.NewFileSet()
	err := filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.IsDir() {
			if d.Name() == "testdata" && !includeTestdata {
				return filepath.SkipDir
			}
			return nil
		}
		if !strings.HasSuffix(path, ".go") || (strings.HasSuffix(path, "_test.go") && !includeTestdata) {
			return nil
		}
		rel, _ := filepath.Rel(root, path)
		rel = filepath.ToSlash(rel)
		if _, ok := egressGateAllowlist[rel]; ok && !includeTestdata {
			return nil
		}
		f, perr := parser.ParseFile(fset, path, nil, parser.SkipObjectResolution)
		if perr != nil {
			return perr
		}
		names := map[string]string{} // local import name → import path
		for _, imp := range f.Imports {
			p, _ := strconv.Unquote(imp.Path.Value)
			name := p[strings.LastIndex(p, "/")+1:]
			if imp.Name != nil {
				name = imp.Name.Name
			}
			names[name] = p
		}
		sel := func(e ast.Expr) (pkg, id string) {
			s, ok := e.(*ast.SelectorExpr)
			if !ok {
				return "", ""
			}
			x, ok := s.X.(*ast.Ident)
			if !ok {
				return "", ""
			}
			return names[x.Name], s.Sel.Name
		}
		report := func(n ast.Node, what string) {
			out = append(out, rel+":"+strconv.Itoa(fset.Position(n.Pos()).Line)+": "+what)
		}
		ast.Inspect(f, func(n ast.Node) bool {
			switch n := n.(type) {
			case *ast.CompositeLit:
				pkg, id := sel(n.Type)
				switch {
				case pkg == "net/http" && (id == "Client" || id == "Transport"):
					report(n, "http."+id+" literal (use newSkyClient / newSkyEgressTransport)")
				case pkg == "net" && id == "Dialer":
					report(n, "net.Dialer literal (use skyDialer)")
				case strings.HasSuffix(pkg, "/websocket") && id == "DialOptions":
					has := false
					for _, el := range n.Elts {
						if kv, ok := el.(*ast.KeyValueExpr); ok {
							if k, ok := kv.Key.(*ast.Ident); ok && k.Name == "HTTPClient" {
								has = true
							}
						}
					}
					if !has {
						report(n, "websocket.DialOptions without HTTPClient (falls back to http.DefaultClient)")
					}
				}
			case *ast.SelectorExpr:
				pkg, id := sel(n)
				if pkg == "net/http" && (id == "DefaultClient" || id == "DefaultTransport") {
					report(n, "http."+id+" (dials without the egress check)")
				}
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatalf("egress gate: walk %s: %v", root, err)
	}
	sort.Strings(out)
	return out
}

func TestEgressGate(t *testing.T) {
	root, err := filepath.Abs("..")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(root, "rt", "http_egress.go")); err != nil {
		t.Fatalf("egress gate: runtime-go root not found at %s", root)
	}
	if v := scanEgressViolations(t, root, false); len(v) > 0 {
		t.Fatalf("outbound HTTP must use skyDialer and skyCheckRedirect (runtime-go/rt/http_egress.go); %d site(s) bypass them:\n  %s",
			len(v), strings.Join(v, "\n  "))
	}
	for f := range egressGateAllowlist {
		if _, err := os.Stat(filepath.Join(root, filepath.FromSlash(f))); err != nil {
			t.Errorf("egress gate allowlist names %s, which does not exist: remove the entry", f)
		}
	}
}

// TestEgressGateFalsifier proves the gate fails on each planted shape.
func TestEgressGateFalsifier(t *testing.T) {
	v := scanEgressViolations(t, filepath.Join("testdata", "egress-gate"), true)
	want := []string{
		"http.Client literal",
		"http.Transport literal",
		"net.Dialer literal",
		"http.DefaultClient",
		"http.DefaultTransport",
		"websocket.DialOptions without HTTPClient",
	}
	joined := strings.Join(v, "\n")
	for _, w := range want {
		if !strings.Contains(joined, w) {
			t.Errorf("egress gate did not report a planted %q; it reported:\n%s", w, joined)
		}
	}
	if strings.Contains(joined, "ok.go") {
		t.Errorf("egress gate reported the clean fixture:\n%s", joined)
	}
}
