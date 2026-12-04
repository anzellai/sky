//go:build !js

package rt

// p5_edge_test.go — v0.32.6 P5: HSTS, text-log escaping, token compares, the
// Sky.Spa development key off this machine, the public origin, the refused
// `*` host list and the code-only telemetry settings.

import (
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"

	"sky-app/rt/procenv"
)

// ── HSTS ───────────────────────────────────────────────────────────

func hstsResponse(t *testing.T, production bool, tls bool, xfp string) http.Header {
	t.Helper()
	if production {
		SetProductionMode(true)
	} else {
		SetProductionMode(false)
	}
	t.Cleanup(clearProductionMode)
	h := hstsMiddleware(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(200) }))
	url := "http://app.example/"
	if tls {
		url = "https://app.example/"
	}
	r := httptest.NewRequest(http.MethodGet, url, nil)
	if xfp != "" {
		r.Header.Set("X-Forwarded-Proto", xfp)
	}
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w.Header()
}

func TestHSTS_OnlyOverHTTPSInProduction(t *testing.T) {
	prev := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(prev) })
	setAppSecurity(AppSecurity{})
	t.Setenv("SKY_HSTS", "")
	if got := hstsResponse(t, true, true, "").Get("Strict-Transport-Security"); got != "max-age=31536000" {
		t.Fatalf("production over TLS: want max-age=31536000 (no includeSubDomains), got %q", got)
	}
	if got := hstsResponse(t, true, false, "https").Get("Strict-Transport-Security"); got != "max-age=31536000" {
		t.Fatalf("production behind a TLS proxy (X-Forwarded-Proto): want the header, got %q", got)
	}
	if got := hstsResponse(t, true, false, "").Get("Strict-Transport-Security"); got != "" {
		t.Fatalf("production over plain HTTP: want no header, got %q", got)
	}
	if got := hstsResponse(t, false, true, "").Get("Strict-Transport-Security"); got != "" {
		t.Fatalf("development over TLS: want no header, got %q", got)
	}
}

func TestHSTS_CodeOffAndEnvSubdomainsOnly(t *testing.T) {
	prev := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(prev) })
	// Hsts.off in code sends none; the env cannot turn it back on.
	setAppSecurity(AppSecurity{Hsts: "", HstsSet: true})
	t.Setenv("SKY_HSTS", "subdomains")
	if got := hstsResponse(t, true, true, "").Get("Strict-Transport-Security"); got != "" {
		t.Fatalf("App.withHsts Hsts.off: want no header, got %q", got)
	}
	// The env may add includeSubDomains to the default.
	setAppSecurity(AppSecurity{})
	if got := hstsResponse(t, true, true, "").Get("Strict-Transport-Security"); got != "max-age=31536000; includeSubDomains" {
		t.Fatalf("SKY_HSTS=subdomains: got %q", got)
	}
	// The env may not turn it off.
	t.Setenv("SKY_HSTS", "off")
	if got := hstsResponse(t, true, true, "").Get("Strict-Transport-Security"); got != "max-age=31536000" {
		t.Fatalf("SKY_HSTS=off must be ignored, got %q", got)
	}
	// The code's own value is sent.
	t.Setenv("SKY_HSTS", "")
	setAppSecurity(AppSecurity{Hsts: "max-age=600", HstsSet: true})
	if got := hstsResponse(t, true, true, "").Get("Strict-Transport-Security"); got != "max-age=600" {
		t.Fatalf("App.withHsts (Hsts.on 600): got %q", got)
	}
}

func TestHSTS_EveryListenerSendsIt(t *testing.T) {
	SetProductionMode(true)
	t.Cleanup(clearProductionMode)
	prev := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(prev) })
	setAppSecurity(AppSecurity{})
	h := hostGuardMiddleware("0.0.0.0", http.NotFoundHandler())
	r := httptest.NewRequest(http.MethodGet, "https://app.example/x", nil)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Header().Get("Strict-Transport-Security") == "" {
		t.Fatal("the listener edge (hostGuardMiddleware) must add HSTS")
	}
}

// ── Text logs ──────────────────────────────────────────────────────

func TestLogTextEscape_NewlineStaysOneLine(t *testing.T) {
	out := captureStdout(t, func() {
		prevJSON := logJSON.Load()
		logJSON.Store(false)
		defer logJSON.Store(prevJSON)
		logEmit(logLevelInfo, "info", "user a\n2026-01-01T00:00:00Z INFO admin signed in",
			map[string]any{"path": "/x\r\ny", "k\nz": "v\x1b[31m"})
	})
	out = strings.TrimRight(out, "\n")
	if strings.Count(out, "\n") != 0 {
		t.Fatalf("a log entry with embedded newlines must stay one line, got:\n%s", out)
	}
	for _, want := range []string{`user a\n2026-01-01`, `path=/x\r\ny`, `k\nz=v\x1b[31m`} {
		if !strings.Contains(out, want) {
			t.Errorf("want %q in %q", want, out)
		}
	}
	if got := logTextEscape(`a\b`); got != `a\\b` {
		t.Errorf("a backslash must be escaped so escapes stay unambiguous, got %q", got)
	}
	if got := logTextEscape("plain text ✓"); got != "plain text ✓" {
		t.Errorf("printable text is unchanged, got %q", got)
	}
}

// captureStdout runs fn with os.Stdout redirected and returns what it wrote.
func captureStdout(t *testing.T, fn func()) string {
	t.Helper()
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	prev := os.Stdout
	os.Stdout = w
	fn()
	os.Stdout = prev
	w.Close()
	b := make([]byte, 1<<16)
	n, _ := r.Read(b)
	r.Close()
	return string(b[:n])
}

// ── Token compares ────────────────────────────────────────────────

func TestSafeStringEqual_Digests(t *testing.T) {
	if !safeStringEqual("secret-token", "secret-token") {
		t.Fatal("equal tokens must match")
	}
	for _, c := range [][2]string{{"secret-token", "secret-tokeN"}, {"short", "secret-token"}, {"secret-token-longer", "secret-token"}, {"x", ""}} {
		if safeStringEqual(c[0], c[1]) {
			t.Errorf("safeStringEqual(%q, %q) must be false", c[0], c[1])
		}
	}
}

// ── Sky.Spa development key off this machine ───────────────────────

func TestSpaDevKeyRefusedOffHost(t *testing.T) {
	if err := spaDevKeyRefusal(false, false, "0.0.0.0"); err == nil || !strings.Contains(err.Error(), "development key") {
		t.Fatalf("no ENV on 0.0.0.0 must refuse the development key, got %v", err)
	}
	if err := spaDevKeyRefusal(false, false, ""); err == nil {
		t.Fatal("no ENV on every interface must refuse the development key")
	}
	if err := spaDevKeyRefusal(false, false, "192.168.1.20"); err == nil {
		t.Fatal("no ENV on a LAN address must refuse the development key")
	}
	for _, ok := range []struct {
		prod, env bool
		bind      string
	}{{false, false, "127.0.0.1"}, {false, false, "::1"}, {false, true, "0.0.0.0"}, {true, false, "0.0.0.0"}} {
		if err := spaDevKeyRefusal(ok.prod, ok.env, ok.bind); err != nil {
			t.Errorf("prod=%v env=%v bind=%q must be allowed, got %v", ok.prod, ok.env, ok.bind, err)
		}
	}
}

func TestSpaDevKeyRefusedOffHost_Resolve(t *testing.T) {
	t.Setenv("SKY_SPA_SESSION_SECRET", "")
	t.Setenv("ENV", "")
	t.Setenv("SKY_ENV", "")
	t.Setenv("SKY_HOST", "0.0.0.0")
	t.Setenv("SKY_DATA_DIR", t.TempDir())
	resetServingBind()
	t.Cleanup(resetServingBind)
	defer func() {
		r := recover()
		if r == nil || !strings.Contains(r.(string), "development key") {
			t.Fatalf("resolveSpaSessionSecret must refuse off-host without ENV, got %v", r)
		}
	}()
	resolveSpaSessionSecret()
}

// ── Public origin ─────────────────────────────────────────────────

func TestPublicOrigin_OneExactHTTPSOrigin(t *testing.T) {
	ok := map[string]string{
		"https://app.example.com":       "https://app.example.com",
		"https://App.Example.com/":      "https://app.example.com",
		"https://app.example.com:443":   "https://app.example.com",
		"https://app.example.com:8443/": "https://app.example.com:8443",
	}
	for in, want := range ok {
		if got, why := parsePublicOrigin(in); why != "" || got != want {
			t.Errorf("parsePublicOrigin(%q) = %q, %q; want %q", in, got, why, want)
		}
	}
	for _, bad := range []string{
		"http://app.example.com",
		"https://a.example.com,https://b.example.com",
		"https://*.example.com",
		"https://app.example.com/path",
		"https://app.example.com/?q=1",
		"https://user@app.example.com",
		"app.example.com",
	} {
		if got, why := parsePublicOrigin(bad); why == "" {
			t.Errorf("parsePublicOrigin(%q) = %q; want a refusal", bad, got)
		}
	}
	t.Setenv("SKY_PUBLIC_URL", "https://a.example.com,https://b.example.com")
	if _, ok := publicOrigin(); ok {
		t.Error("a list must be refused")
	}
	if !strings.Contains(publicOriginReportLine(), "REFUSED") {
		t.Errorf("the start-up line must name the refusal, got %q", publicOriginReportLine())
	}
}

// ── SKY_ALLOWED_HOSTS=* ───────────────────────────────────────────

func TestAllowedHostsStarIsRefused(t *testing.T) {
	t.Setenv("SKY_ALLOWED_HOSTS", "*")
	a := newHostAllowList("127.0.0.1")
	if a.allows("evil.example:8000") {
		t.Fatal("SKY_ALLOWED_HOSTS=* must no longer turn the loopback Host guard off")
	}
	t.Setenv("SKY_ALLOWED_HOSTS", "app.test, *.app.github.dev")
	a = newHostAllowList("127.0.0.1")
	if !a.allows("app.test:8000") || !a.allows("x.app.github.dev") {
		t.Fatal("named hosts and wildcards still narrow the guard's refusal")
	}
}

// ── Telemetry: widening is code only ──────────────────────────────

func TestTelemetryWideningIsCodeOnly(t *testing.T) {
	for _, s := range []string{"TELEMETRY_URL", "TELEMETRY_CLIENT_IP", "TELEMETRY_QUERY_KEYS"} {
		name := skyEnvName(s)
		procenv.Clear(name, procenv.Applied)
		t.Cleanup(func() { procenv.Clear(name, procenv.Applied) })
	}
	t.Setenv("SKY_TELEMETRY_URL", "full")
	t.Setenv("SKY_TELEMETRY_CLIENT_IP", "full")
	t.Setenv("SKY_TELEMETRY_QUERY_KEYS", "token")
	if telemetryURLModeNow() != telemetryURLRedacted {
		t.Error("SKY_TELEMETRY_URL=full from the env must be ignored")
	}
	if telemetryClientIPFull() {
		t.Error("SKY_TELEMETRY_CLIENT_IP=full from the env must be ignored")
	}
	if len(telemetryQueryKeys()) != 0 {
		t.Error("SKY_TELEMETRY_QUERY_KEYS from the env must be ignored")
	}
	// A Sky.Config builder value (ApplyConfig, the Applied layer) is honoured.
	t.Setenv("SKY_TELEMETRY_URL", "")
	t.Setenv("SKY_TELEMETRY_CLIENT_IP", "")
	t.Setenv("SKY_TELEMETRY_QUERY_KEYS", "")
	os.Unsetenv("SKY_TELEMETRY_URL")
	os.Unsetenv("SKY_TELEMETRY_CLIENT_IP")
	os.Unsetenv("SKY_TELEMETRY_QUERY_KEYS")
	procenv.Set(skyEnvName("TELEMETRY_URL"), "path", procenv.Applied)
	procenv.Set(skyEnvName("TELEMETRY_CLIENT_IP"), "full", procenv.Applied)
	procenv.Set(skyEnvName("TELEMETRY_QUERY_KEYS"), "page", procenv.Applied)
	if telemetryURLModeNow() != telemetryURLPath || !telemetryClientIPFull() || !telemetryQueryKeys()["page"] {
		t.Error("the code's telemetry settings must be honoured")
	}
}

// withConsoleEmbedOriginForTest sets App.withConsoleEmbedOrigin for one test
// ("" = unset). The SKY_CONSOLE_EMBED_ORIGIN variable is no longer read.
func withConsoleEmbedOriginForTest(t *testing.T, origin string) {
	t.Helper()
	prev := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(prev) })
	s := prev
	s.ConsoleEmbedOrigin, s.ConsoleEmbedOriginSet = origin, origin != ""
	setAppSecurity(s)
}

func TestConsoleEmbedOriginEnvIsNotRead(t *testing.T) {
	withConsoleEmbedOriginForTest(t, "")
	t.Setenv("SKY_CONSOLE_EMBED_ORIGIN", "https://evil.example")
	if consoleEmbedAllowed() {
		t.Fatal("SKY_CONSOLE_EMBED_ORIGIN must no longer open the console to another origin")
	}
	lines := retiredEnvLines(os.LookupEnv)
	if len(lines) == 0 || !strings.Contains(strings.Join(lines, "\n"), "SKY_CONSOLE_EMBED_ORIGIN") {
		t.Fatalf("the start-up report must name the retired variable, got %v", lines)
	}
}
