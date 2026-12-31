//go:build !js

package rt

// gate_client_ip_test.go — the client-IP gate (v0.33.0, P5).
//
// Who the client is, and which scheme it used, are answered in one place:
// client_ip.go (with its server-only half client_ip_http.go) reads the peer address (`.RemoteAddr`) and the client-address
// headers (X-Forwarded-For, X-Real-Ip); cookie_secure.go reads the scheme
// headers (X-Forwarded-Proto, X-Forwarded-Ssl) in requestIsHTTPS. A reader
// anywhere else is how the old bugs happened: a rate limiter keyed on the
// leftmost X-Forwarded-For (a client chose its own bucket), telemetry and the
// analytics context trusting a forged address, the span scheme copied from
// any header.
//
// The gate parses every non-test Go file under runtime-go and fails on:
//
//   - a selector `.RemoteAddr` that is read (on any value; a plain assignment
//     to the field is not a read);
//   - a string literal naming X-Forwarded-For, X-Real-Ip, X-Forwarded-Proto or
//     X-Forwarded-Ssl, in any case;
//   - a string literal "PUBLIC_URL" (the public origin is read through
//     publicOrigin in host_guard.go, which accepts one exact https origin).
//
// outside the files allowed for each. TestClientIPGateFalsifier runs the same
// scan over planted fixtures (testdata/client-ip-gate/) and requires it to
// report each one: the gate is proven able to fail.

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

// clientIPGateRule is one thing the gate looks for and where it may appear.
type clientIPGateRule struct {
	what    string
	allowed map[string]bool // files (relative to runtime-go) that may hold it
}

var clientIPGateRules = []clientIPGateRule{
	// client_ip_http.go is the server-only half of client_ip.go (the helpers
	// that read a net/http request), split so the wasm client links no
	// net/http (#547 round 2).
	{"RemoteAddr", map[string]bool{"rt/client_ip.go": true, "rt/client_ip_http.go": true}},
	{"x-forwarded-for", map[string]bool{"rt/client_ip.go": true}},
	{"x-real-ip", map[string]bool{"rt/client_ip.go": true}},
	{"x-forwarded-proto", map[string]bool{"rt/cookie_secure.go": true}},
	{"x-forwarded-ssl", map[string]bool{"rt/cookie_secure.go": true}},
	{"PUBLIC_URL", map[string]bool{"rt/host_guard.go": true}},
}

// clientIPGateDated are temporary exceptions, each with the phase that removes
// it. The gate fails when an entry no longer matches anything (the owner
// moved the read and must drop the entry), so it cannot outlive its reason.
var clientIPGateDated = map[string]string{}

// scanClientIPGate returns "file:line: what" for every violation under root,
// and the dated entries it used. Test files and testdata are skipped unless
// includeTestdata.
func scanClientIPGate(t *testing.T, root string, includeTestdata bool) (out []string, usedDated map[string]bool) {
	t.Helper()
	usedDated = map[string]bool{}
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
		f, perr := parser.ParseFile(fset, path, nil, parser.SkipObjectResolution)
		if perr != nil {
			return perr
		}
		report := func(n ast.Node, what string) {
			for _, rule := range clientIPGateRules {
				if rule.what != what {
					continue
				}
				if rule.allowed[rel] && !includeTestdata {
					return
				}
			}
			if key := rel + ": " + what; clientIPGateDated[key] != "" && !includeTestdata {
				usedDated[key] = true
				return
			}
			out = append(out, rel+":"+strconv.Itoa(fset.Position(n.Pos()).Line)+": "+what)
		}
		// A write to a field named RemoteAddr (asSkyRequest copying a typed
		// record into a SkyRequest) is not a read of the peer address.
		written := map[ast.Node]bool{}
		ast.Inspect(f, func(n ast.Node) bool {
			if as, ok := n.(*ast.AssignStmt); ok {
				for _, l := range as.Lhs {
					written[l] = true
				}
			}
			return true
		})
		ast.Inspect(f, func(n ast.Node) bool {
			switch n := n.(type) {
			case *ast.SelectorExpr:
				if n.Sel.Name == "RemoteAddr" && !written[n] {
					report(n, "RemoteAddr")
				}
			case *ast.BasicLit:
				if n.Kind != token.STRING {
					return true
				}
				v, err := strconv.Unquote(n.Value)
				if err != nil {
					return true
				}
				low := strings.ToLower(strings.TrimSpace(v))
				switch low {
				case "x-forwarded-for", "x-real-ip", "x-forwarded-proto", "x-forwarded-ssl":
					report(n, low)
				}
				if v == "PUBLIC_URL" || v == "SKY_PUBLIC_URL" {
					report(n, "PUBLIC_URL")
				}
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatalf("client-IP gate: walk %s: %v", root, err)
	}
	sort.Strings(out)
	return out, usedDated
}

func TestClientIPGate(t *testing.T) {
	root, err := filepath.Abs("..")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(root, "rt", "client_ip.go")); err != nil {
		t.Fatalf("client-IP gate: runtime-go root not found at %s", root)
	}
	v, used := scanClientIPGate(t, root, false)
	if len(v) > 0 {
		t.Fatalf("the client address and the forwarded headers are read only in client_ip.go "+
			"(clientIPOf, clientIPOfSky, rateLimitKeyOf, requestPeerAddr), the scheme headers only in "+
			"cookie_secure.go (requestIsHTTPS), and PUBLIC_URL only through publicOrigin (host_guard.go); "+
			"%d site(s) read them elsewhere:\n  %s", len(v), strings.Join(v, "\n  "))
	}
	for key, why := range clientIPGateDated {
		if !used[key] {
			t.Errorf("client-IP gate dated entry %q (%s) matches nothing any more: remove it", key, why)
		}
	}
	for _, rule := range clientIPGateRules {
		for f := range rule.allowed {
			if _, err := os.Stat(filepath.Join(root, filepath.FromSlash(f))); err != nil {
				t.Errorf("client-IP gate allows %s, which does not exist: fix the entry", f)
			}
		}
	}
}

// TestClientIPGateFalsifier proves the gate fails on each planted shape.
func TestClientIPGateFalsifier(t *testing.T) {
	v, _ := scanClientIPGate(t, filepath.Join("testdata", "client-ip-gate"), true)
	joined := strings.Join(v, "\n")
	for _, w := range []string{
		"planted.go:7: RemoteAddr",
		"planted.go:9: x-forwarded-for",
		"planted.go:11: x-real-ip",
		"planted.go:13: x-forwarded-proto",
		"planted.go:15: x-forwarded-ssl",
		"planted.go:17: PUBLIC_URL",
	} {
		if !strings.Contains(joined, w) {
			t.Errorf("client-IP gate did not report the planted %q; it reported:\n%s", w, joined)
		}
	}
	if strings.Contains(joined, "ok.go") {
		t.Errorf("client-IP gate reported the clean fixture:\n%s", joined)
	}
}
