//go:build !js

package rt

import (
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// consoleAuditTo points the console's default audit file at a temp file
// and returns a function that reads its actions.
func consoleAuditTo(t *testing.T) (path string, actions func() []string) {
	t.Helper()
	// These tests read exact event lists: merging is off (audit_bounds_test.go
	// tests it).
	window := auditFloodWindow
	auditFloodWindow = 0
	auditResetCoalescers()
	auditResetFiles()
	auditResetDefaultLog()
	auditInstalled.Store(nil)
	path = filepath.Join(t.TempDir(), "console-audit.jsonl")
	t.Setenv("SKY_AUDIT_PATH", path)
	t.Cleanup(func() {
		auditResetFiles()
		auditResetDefaultLog()
		auditFloodWindow = window
		auditResetCoalescers()
	})
	return path, func() []string {
		v, err := verifyAuditFile(path, nil)
		if err != nil || !v.ok {
			t.Fatalf("the console audit chain must verify: %+v %v", v, err)
		}
		var out []string
		raw := readFileT(t, path)
		for _, line := range strings.Split(strings.TrimSpace(raw), "\n") {
			if line == "" {
				continue
			}
			i := strings.Index(line, `"action":"`)
			j := strings.Index(line[i+10:], `"`)
			o := strings.Index(line, `"outcome":"`)
			k := strings.Index(line[o+11:], `"`)
			out = append(out, line[i+10:i+10+j]+" "+line[o+11:o+11+k])
		}
		return out
	}
}

// The console's own sign-in, a refused sign-in and the sign-out each write
// an audit event.
func TestConsoleSignInAndOutWriteAuditEvents(t *testing.T) {
	_, actions := consoleAuditTo(t)
	tok := strings.Repeat("a", 40)
	t.Setenv("SKY_CONSOLE_AUTH", "token")
	t.Setenv("SKY_CONSOLE_TOKEN", tok)
	ResetConsoleAuthStateForTesting()
	defer ResetConsoleAuthStateForTesting()

	post := func(token string) *httptest.ResponseRecorder {
		form := url.Values{"token": {token}}
		r := httptest.NewRequest("POST", "/_sky/console/_login", strings.NewReader(form.Encode()))
		r.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		w := httptest.NewRecorder()
		handleConsoleLogin(w, r, loadConsoleAuthState())
		return w
	}
	if w := post("wrong"); w.Code != http.StatusUnauthorized {
		t.Fatalf("a wrong token must be refused, got %d", w.Code)
	}
	w := post(tok)
	if w.Code != http.StatusSeeOther {
		t.Fatalf("the token must sign in, got %d", w.Code)
	}
	mux := http.NewServeMux()
	mountConsoleAuthRoutes(mux)
	out := httptest.NewRequest("GET", "/_sky/console/_logout", nil)
	for _, c := range w.Result().Cookies() {
		out.AddCookie(c)
	}
	mux.ServeHTTP(httptest.NewRecorder(), out)

	got := strings.Join(actions(), ",")
	want := "console.signIn denied,console.signIn success,console.signOut success"
	if got != want {
		t.Fatalf("console audit events = %s, want %s", got, want)
	}
}

// When the audit event cannot be written the sign-in does not go ahead.
func TestConsoleSignInFailsWhenAuditCannotWrite(t *testing.T) {
	consoleAuditTo(t)
	l := auditTestLog(4, failSink{})
	auditInstalled.Store(l)
	defer auditInstalled.Store(nil)
	tok := strings.Repeat("b", 40)
	t.Setenv("SKY_CONSOLE_AUTH", "token")
	t.Setenv("SKY_CONSOLE_TOKEN", tok)
	ResetConsoleAuthStateForTesting()
	defer ResetConsoleAuthStateForTesting()
	form := url.Values{"token": {tok}}
	r := httptest.NewRequest("POST", "/_sky/console/_login", strings.NewReader(form.Encode()))
	r.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	w := httptest.NewRecorder()
	handleConsoleLogin(w, r, loadConsoleAuthState())
	if w.Code != http.StatusServiceUnavailable || len(w.Result().Cookies()) != 0 {
		t.Fatalf("no audit event, no session: got %d with %d cookies", w.Code, len(w.Result().Cookies()))
	}
}

func readFileT(t *testing.T, path string) string {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}
