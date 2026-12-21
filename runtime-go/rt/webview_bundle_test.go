//go:build !js

package rt

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// A bundled client folder as `sky build --target desktop` lays it out.
func webviewBundleFixture(t *testing.T) string {
	t.Helper()
	root := t.TempDir()
	files := map[string]string{
		"index.html":             "<!doctype html><title>app</title>",
		"main.0123456789ab.wasm": "\x00asm\x01\x00\x00\x00",
		"wasm_exec.js":           "// go glue",
		"static/logo.svg":        "<svg/>",
	}
	for name, body := range files {
		p := filepath.Join(root, filepath.FromSlash(name))
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func webviewBundleGet(t *testing.T, h http.Handler, method, path string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequest(method, "http://127.0.0.1:20000"+path, nil)
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

// The wasm is served as application/wasm (instantiateStreaming refuses any
// other type), every answer carries the strict CSP, and a client route gets
// the app's page.
func TestWebviewBundleServesTheClientWithItsTypesAndTheStrictPolicy(t *testing.T) {
	h := webviewBundleHandler(webviewBundleFixture(t))
	cases := []struct {
		path, ctype, body string
	}{
		{"/", "text/html; charset=utf-8", "<title>app</title>"},
		{"/main.0123456789ab.wasm", "application/wasm", "asm"},
		{"/wasm_exec.js", "text/javascript; charset=utf-8", "go glue"},
		{"/static/logo.svg", "image/svg+xml", "<svg/>"},
		{"/settings/profile", "text/html; charset=utf-8", "<title>app</title>"},
	}
	for _, c := range cases {
		rec := webviewBundleGet(t, h, http.MethodGet, c.path)
		if rec.Code != http.StatusOK {
			t.Fatalf("GET %s: status %d", c.path, rec.Code)
		}
		if got := rec.Header().Get("Content-Type"); got != c.ctype {
			t.Errorf("GET %s: Content-Type %q, want %q", c.path, got, c.ctype)
		}
		if !strings.Contains(rec.Body.String(), c.body) {
			t.Errorf("GET %s: body %q lacks %q", c.path, rec.Body.String(), c.body)
		}
		csp := rec.Header().Get("Content-Security-Policy")
		if !strings.Contains(csp, "script-src 'self' 'wasm-unsafe-eval'") ||
			strings.Contains(csp, "unsafe-inline' 'wasm") {
			t.Errorf("GET %s: CSP %q is not the strict policy", c.path, csp)
		}
		if rec.Header().Get("X-Content-Type-Options") != "nosniff" {
			t.Errorf("GET %s: no nosniff", c.path)
		}
	}
}

// A missing asset is 404 (not the page, which would hide the error); a path
// that leaves the folder is refused; nothing answers a POST, because the
// bundled client has no server.
func TestWebviewBundleRefusesMissingAssetsEscapesAndWrites(t *testing.T) {
	root := webviewBundleFixture(t)
	outside := filepath.Join(filepath.Dir(root), "secret.txt")
	if err := os.WriteFile(outside, []byte("secret"), 0o644); err != nil {
		t.Fatal(err)
	}
	// A symlink inside the bundle that points out of it is not followed.
	if err := os.Symlink(outside, filepath.Join(root, "static", "leak.txt")); err != nil {
		t.Fatal(err)
	}
	h := webviewBundleHandler(root)
	if rec := webviewBundleGet(t, h, http.MethodGet, "/static/leak.txt"); strings.Contains(rec.Body.String(), "secret") {
		t.Errorf("a symlink out of the bundle was followed: %d", rec.Code)
	}
	if rec := webviewBundleGet(t, h, http.MethodGet, "/main.ffffffffffff.wasm"); rec.Code != http.StatusNotFound {
		t.Errorf("missing asset: status %d, want 404", rec.Code)
	}
	for _, p := range []string{"/../secret.txt", "/static/../../secret.txt", "/%2e%2e/secret.txt", "/a%5c..%5csecret.txt"} {
		rec := webviewBundleGet(t, h, http.MethodGet, p)
		if strings.Contains(rec.Body.String(), "secret") {
			t.Errorf("GET %s read a file outside the bundle: %d %q", p, rec.Code, rec.Body.String())
		}
	}
	if rec := webviewBundleGet(t, h, http.MethodPost, "/_rpc/Save"); rec.Code != http.StatusMethodNotAllowed {
		t.Errorf("POST: status %d, want 405", rec.Code)
	}
	if rec := webviewBundleGet(t, h, http.MethodHead, "/"); rec.Code != http.StatusOK || rec.Body.Len() != 0 {
		t.Errorf("HEAD /: status %d, body %d bytes", rec.Code, rec.Body.Len())
	}
}

// The listener's port comes from the app id, so the origin and the saved
// model stay the same between launches; two apps get different ports.
func TestWebviewBundlePortIsStablePerApp(t *testing.T) {
	a1, a2 := webviewBundlePort("com.example.counter"), webviewBundlePort("com.example.counter")
	b := webviewBundlePort("com.example.notes")
	if a1 != a2 {
		t.Fatalf("the port moved between calls: %d, %d", a1, a2)
	}
	if a1 == b {
		t.Errorf("two app ids share port %d", a1)
	}
	for _, p := range []int{a1, b} {
		if p < webviewBundlePortBase || p >= webviewBundlePortBase+webviewBundlePortSpan {
			t.Errorf("port %d is outside [%d, %d)", p, webviewBundlePortBase, webviewBundlePortBase+webviewBundlePortSpan)
		}
	}
	ln, err := webviewBundleListen("com.example.counter")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer ln.Close()
	if !strings.HasPrefix(ln.Addr().String(), "127.0.0.1:") {
		t.Errorf("the listener binds %s, want loopback only", ln.Addr())
	}
	// The port is taken now: the next listener moves on, still on loopback.
	ln2, err := webviewBundleListen("com.example.counter")
	if err != nil {
		t.Fatalf("second listen: %v", err)
	}
	defer ln2.Close()
	if ln2.Addr().String() == ln.Addr().String() {
		t.Errorf("two listeners on %s", ln.Addr())
	}
}

// The folder is found beside the binary or in a macOS .app's Resources, and
// a missing one is an error that names it.
func TestWebviewBundleDirIsFoundOrNamed(t *testing.T) {
	root := webviewBundleFixture(t)
	got, err := webviewBundleDir(root)
	if err != nil || got != root {
		t.Fatalf("absolute dir: %q, %v", got, err)
	}
	if _, err := webviewBundleDir("no-such-bundle-dir"); err == nil ||
		!strings.Contains(err.Error(), "no-such-bundle-dir") {
		t.Errorf("a missing folder must be named: %v", err)
	}
}

// Only an absolute http, https or mailto address leaves the window.
func TestWebviewBundleExternalLinksAreLimited(t *testing.T) {
	for _, ok := range []string{"https://example.com/", "http://example.com/a", "mailto:a@example.com"} {
		if !webviewBundleExternalOK(ok) {
			t.Errorf("%q must open in the system", ok)
		}
	}
	for _, bad := range []string{"file:///etc/passwd", "javascript:alert(1)", "-a Terminal", "https://x\n-a"} {
		if webviewBundleExternalOK(bad) {
			t.Errorf("%q must not be handed to the system", bad)
		}
	}
}
