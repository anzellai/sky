//go:build !js

package rt

// security_p9_test.go — v0.32.6 P9: the origin check on cookie-carrying API
// requests, the strict CSP default, the security headers, the cookie rules,
// the static mount rules, Server.redirectLocal, the handler-window purge on
// session rotation, and the env settings that are code only now.

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// withTestAppSecurity installs s as the process-wide settings for the test
// and restores the earlier ones after it.
func withTestAppSecurity(t *testing.T, s AppSecurity) {
	t.Helper()
	prev := AppSecurityConfig()
	setAppSecurity(s)
	t.Cleanup(func() { setAppSecurity(prev) })
}

// ── Origin check on API routes ────────────────────────────────────────

func apiTestServer(t *testing.T, build func() any) (http.Handler, *int) {
	t.Helper()
	resetCsrf(t)
	withTestAppSecurity(t, AppSecurity{})
	mux, root := serverRouteMux([]any{build()})
	return serverListenerHandler(mux, root, "0.0.0.0"), apiHits
}

var apiHits = new(int)

func apiHandler(req SkyRequest) any {
	return func() any {
		*apiHits++
		return SkyResponse{Status: 200, Body: "ran", ContentType: "text/plain"}
	}
}

func apiPost(h http.Handler, target string, hdr map[string]string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, target, strings.NewReader(`{}`))
	req.Header.Set("Content-Type", "text/plain")
	for k, v := range hdr {
		req.Header.Set(k, v)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func TestApiOriginGuard_CrossSiteCookiePostRefused(t *testing.T) {
	h, _ := apiTestServer(t, func() any { return Server_api("POST /p9/api/save", apiHandler) })
	before := *apiHits
	rec := apiPost(h, "http://app.example/p9/api/save", map[string]string{
		"Cookie":         "session=abc",
		"Origin":         "https://evil.example",
		"Sec-Fetch-Site": "cross-site",
	})
	if rec.Code != http.StatusForbidden || *apiHits != before {
		t.Fatalf("cross-site cookie POST to an api route: status=%d ran=%d, want 403 and no run", rec.Code, *apiHits-before)
	}
	if !strings.Contains(rec.Body.String(), "api_origin") {
		t.Fatalf("refusal body does not name the rule: %q", rec.Body.String())
	}
}

func TestApiOriginGuard_AllowedCases(t *testing.T) {
	h, _ := apiTestServer(t, func() any { return Server_api("POST /p9/api/ok", apiHandler) })
	cases := []struct {
		name string
		hdr  map[string]string
	}{
		{"Authorization", map[string]string{"Cookie": "session=abc", "Origin": "https://evil.example", "Sec-Fetch-Site": "cross-site", "Authorization": "Bearer t"}},
		{"same origin", map[string]string{"Cookie": "session=abc", "Origin": "http://app.example", "Sec-Fetch-Site": "same-origin"}},
		{"Origin equals Host", map[string]string{"Cookie": "session=abc", "Origin": "http://app.example"}},
		{"no Origin, no Sec-Fetch-Site", map[string]string{"Cookie": "session=abc"}},
		{"no cookie (a webhook)", map[string]string{"Origin": "https://evil.example", "Sec-Fetch-Site": "cross-site"}},
	}
	for _, c := range cases {
		before := *apiHits
		rec := apiPost(h, "http://app.example/p9/api/ok", c.hdr)
		if rec.Code != 200 || *apiHits != before+1 {
			t.Fatalf("%s: status=%d body=%q, want 200 and one run", c.name, rec.Code, rec.Body.String())
		}
	}
}

func TestApiOriginGuard_CrossSitePostOptOut(t *testing.T) {
	h, _ := apiTestServer(t, func() any { return Server_crossSitePost(Server_api("POST /p9/api/open", apiHandler)) })
	before := *apiHits
	rec := apiPost(h, "http://app.example/p9/api/open", map[string]string{
		"Cookie":         "session=abc",
		"Origin":         "https://idp.example",
		"Sec-Fetch-Site": "cross-site",
	})
	if rec.Code != 200 || *apiHits != before+1 {
		t.Fatalf("Server.crossSitePost route: status=%d, want 200", rec.Code)
	}
}

func TestApiOriginGuard_WithCorsOriginPasses(t *testing.T) {
	wrapped := Middleware_withCors([]any{"https://partner.example"}, func(req any) any { return apiHandler(req.(SkyRequest)) })
	h, _ := apiTestServer(t, func() any { return Server_api("POST /p9/api/cors", wrapped) })
	before := *apiHits
	rec := apiPost(h, "http://app.example/p9/api/cors", map[string]string{
		"Cookie":         "session=abc",
		"Origin":         "https://partner.example",
		"Sec-Fetch-Site": "cross-site",
	})
	if rec.Code != 200 || *apiHits != before+1 {
		t.Fatalf("withCors origin: status=%d body=%q, want 200", rec.Code, rec.Body.String())
	}
	if v := rec.Header().Get("Vary"); !strings.Contains(v, "Origin") {
		t.Fatalf("a CORS answer that depends on Origin lacks Vary: Origin: %q", v)
	}
	rec = apiPost(h, "http://app.example/p9/api/cors", map[string]string{
		"Cookie":         "session=abc",
		"Origin":         "https://other.example",
		"Sec-Fetch-Site": "cross-site",
	})
	if rec.Code != http.StatusForbidden {
		t.Fatalf("an origin withCors does not list: status=%d, want 403", rec.Code)
	}
}

func TestApiOriginGuard_LiveApi(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	app := newMirrorTestApp()
	ran := 0
	ar := apiRoute{method: "POST", pattern: "/p9/live/api", handler: func(req SkyRequest) any {
		return func() any { ran++; return Ok[any, any](SkyResponse{Status: 200, Body: "ok"}) }
	}}
	req := httptest.NewRequest(http.MethodPost, "http://app.example/p9/live/api", strings.NewReader("x"))
	req.Header.Set("Cookie", "session=abc")
	req.Header.Set("Origin", "https://evil.example")
	req.Header.Set("Sec-Fetch-Site", "same-site")
	rec := httptest.NewRecorder()
	app.serveAPI(ar, nil, rec, req)
	if rec.Code != http.StatusForbidden || ran != 0 {
		t.Fatalf("Live.api cross-origin cookie POST: status=%d ran=%d, want 403", rec.Code, ran)
	}
}

// ── CSP and security headers ──────────────────────────────────────────

func TestSecurityHeaders_StrictCSPByDefault(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	t.Setenv("SKY_CSP", "")
	t.Setenv("SKY_LIVE_FRAME_ANCESTORS", "")
	h := http.Header{}
	securityHeaders(h)
	csp := h.Get("Content-Security-Policy")
	if csp != strictCSPBase+"; frame-ancestors 'self'" {
		t.Fatalf("default policy = %q", csp)
	}
	for k, want := range map[string]string{
		"X-Content-Type-Options": "nosniff",
		"X-Frame-Options":        "SAMEORIGIN",
		"Referrer-Policy":        "strict-origin-when-cross-origin",
	} {
		if got := h.Get(k); got != want {
			t.Fatalf("%s = %q, want %q", k, got, want)
		}
	}
}

func TestSecurityHeaders_CspOffInEnvIgnored(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	for _, v := range []string{"off", "none", "false", "0", "bogus"} {
		t.Setenv("SKY_CSP", v)
		h := http.Header{}
		securityHeaders(h)
		if !strings.HasPrefix(h.Get("Content-Security-Policy"), "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'") {
			t.Fatalf("SKY_CSP=%s turned the policy off: %v", v, h)
		}
	}
}

func TestSecurityHeaders_WithCspSourcesAndOff(t *testing.T) {
	p := "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; img-src 'self' data: blob: https://img.example"
	withTestAppSecurity(t, AppSecurity{Csp: p, CspSet: true})
	h := http.Header{}
	securityHeaders(h)
	if got := h.Get("Content-Security-Policy"); got != p+"; frame-ancestors 'self'" {
		t.Fatalf("App.withCsp sources not sent: %q", got)
	}
	setAppSecurity(AppSecurity{Csp: "", CspSet: true})
	h = http.Header{}
	securityHeaders(h)
	if h.Get("Content-Security-Policy") != "" || h.Get("X-Frame-Options") != "SAMEORIGIN" {
		t.Fatalf("Csp.off: %v", h)
	}
}

func TestSecurityHeaders_FrameAncestorsFromBuilderOnly(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	t.Setenv("SKY_LIVE_FRAME_ANCESTORS", "https://cp.example")
	h := http.Header{}
	securityHeaders(h)
	if strings.Contains(h.Get("Content-Security-Policy"), "cp.example") || h.Get("X-Frame-Options") != "SAMEORIGIN" {
		t.Fatalf("SKY_LIVE_FRAME_ANCESTORS widened framing: %v", h)
	}
	setAppSecurity(AppSecurity{FrameAncestors: []string{"'self'", "https://cp.example"}, FrameAncestorsSet: true})
	h = http.Header{}
	securityHeaders(h)
	if !strings.HasSuffix(h.Get("Content-Security-Policy"), "; frame-ancestors 'self' https://cp.example") || h.Get("X-Frame-Options") != "" {
		t.Fatalf("App.withFrameAncestors: %v", h)
	}
}

func TestSecurityHeaders_NeverOverwrite(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	h := http.Header{}
	h.Set("Content-Security-Policy", "default-src 'none'")
	h.Set("X-Content-Type-Options", "app")
	h.Set("Referrer-Policy", "no-referrer")
	securityHeaders(h)
	if h.Get("Content-Security-Policy") != "default-src 'none'" || h.Get("X-Content-Type-Options") != "app" || h.Get("Referrer-Policy") != "no-referrer" {
		t.Fatalf("an app header was overwritten: %v", h)
	}
	// An app X-Frame-Options DENY is not loosened by our frame-ancestors.
	h = http.Header{}
	h.Set("X-Frame-Options", "DENY")
	securityHeaders(h)
	if strings.Contains(h.Get("Content-Security-Policy"), "frame-ancestors") || h.Get("X-Frame-Options") != "DENY" {
		t.Fatalf("app X-Frame-Options loosened: %v", h)
	}
}

// Every route kind of a Sky.Http.Server listener carries the headers, and a
// header the handler set is kept.
func TestSecurityHeaders_EveryRouteKind(t *testing.T) {
	resetCsrf(t) // before the routes: Server.api / Server.rpc register their exemption
	withTestAppSecurity(t, AppSecurity{})
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "a.txt"), []byte("hi"), 0o644); err != nil {
		t.Fatal(err)
	}
	plain := func(req SkyRequest) any {
		return func() any {
			return SkyResponse{Status: 200, Body: "x", ContentType: "text/html",
				Headers: map[string]string{"Referrer-Policy": "no-referrer"}}
		}
	}
	routes := []any{
		Server_get("/p9/page", plain),
		Server_api("GET /p9/apiget", plain),
		Server_rpc("POST /_rpc/P9", plain),
		Server_static("/p9static", dir),
	}
	mux, root := serverRouteMux(routes)
	h := serverListenerHandler(mux, root, "0.0.0.0")
	reqs := []*http.Request{
		httptest.NewRequest(http.MethodGet, "http://app.example/p9/page", nil),
		httptest.NewRequest(http.MethodGet, "http://app.example/p9/apiget", nil),
		httptest.NewRequest(http.MethodPost, "http://app.example/_rpc/P9", strings.NewReader("{}")),
		httptest.NewRequest(http.MethodGet, "http://app.example/p9static/a.txt", nil),
		httptest.NewRequest(http.MethodGet, "http://app.example/p9/none", nil),
	}
	reqs[2].Header.Set("Content-Type", "text/plain") // refused by the rpc guard
	for _, r := range reqs {
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, r)
		if !strings.Contains(rec.Header().Get("Content-Security-Policy"), "script-src 'self' 'wasm-unsafe-eval'") ||
			rec.Header().Get("X-Content-Type-Options") != "nosniff" || rec.Header().Get("X-Frame-Options") != "SAMEORIGIN" {
			t.Fatalf("%s %s (status %d) lacks the security headers: %v", r.Method, r.URL.Path, rec.Code, rec.Header())
		}
		want := "strict-origin-when-cross-origin"
		if r.URL.Path == "/p9/page" || r.URL.Path == "/p9/apiget" {
			want = "no-referrer"
		}
		if got := rec.Header().Get("Referrer-Policy"); got != want {
			t.Fatalf("%s: Referrer-Policy = %q, want %q", r.URL.Path, got, want)
		}
	}
}

// ── Cookies ───────────────────────────────────────────────────────────

func spaReq(https bool, cookies ...string) *http.Request {
	r := httptest.NewRequest(http.MethodGet, "http://app.example/", nil)
	if https {
		r.Header.Set("X-Forwarded-Proto", "https")
	}
	if len(cookies) > 0 {
		r.Header.Set("Cookie", strings.Join(cookies, "; "))
	}
	return r
}

func TestSpaCookie_LegacyRefusedOnHTTPS(t *testing.T) {
	restore := withEnvVars(t, "dev", "")
	defer restore()
	m := requestCookieMap(spaReq(true, "sky_spa=planted"))
	if _, ok := m["sky_spa"]; ok {
		t.Fatalf("a plain sky_spa over HTTPS was read: %v", m)
	}
	m = requestCookieMap(spaReq(true, "sky_spa=planted", "__Host-sky_spa=real"))
	if m["sky_spa"] != "real" {
		t.Fatalf("over HTTPS the __Host- cookie must decide: %v", m)
	}
	m = requestCookieMap(spaReq(false, "sky_spa=plain"))
	if m["sky_spa"] != "plain" {
		t.Fatalf("over HTTP the plain cookie is read: %v", m)
	}
}

func TestSpaCookie_WrittenAsHostOnHTTPS(t *testing.T) {
	restore := withEnvVars(t, "dev", "")
	defer restore()
	resp := SkyResponse{}
	resp = addSetCookie(resp, "sky_spa=tok; Path=/; HttpOnly; SameSite=Lax; Max-Age=60")
	h := http.Header{}
	applySkyResponseHeaders(h, spaReq(true, "sky_spa=old"), resp)
	got := strings.Join(h.Values("Set-Cookie"), "\n")
	if !strings.Contains(got, "__Host-sky_spa=tok; Path=/; HttpOnly; SameSite=Lax; Max-Age=60; Secure") {
		t.Fatalf("sky_spa not written as __Host-sky_spa over HTTPS:\n%s", got)
	}
	if !strings.Contains(got, "sky_spa=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0") {
		t.Fatalf("the refused plain sky_spa is not expired:\n%s", got)
	}
	h = http.Header{}
	applySkyResponseHeaders(h, spaReq(false), resp)
	if got := h.Get("Set-Cookie"); !strings.HasPrefix(got, "sky_spa=tok;") {
		t.Fatalf("over HTTP sky_spa keeps its name: %q", got)
	}
}

func TestSpaCookie_DuplicatesOverHTTP(t *testing.T) {
	restore := withEnvVars(t, "dev", "")
	defer restore()
	r := spaReq(false, "sky_spa=first", "sky_spa=second")
	m := requestCookieMap(r)
	if m["sky_spa"] != "first" {
		t.Fatalf("over HTTP the first duplicate is used (no lockout): %v", m)
	}
	h := http.Header{}
	applySkyResponseHeaders(h, r, SkyResponse{})
	if got := h.Get("Set-Cookie"); !strings.HasPrefix(got, "sky_spa=first;") {
		t.Fatalf("a duplicate over HTTP must be answered with a fresh cookie: %q", got)
	}
	// Over HTTPS the __Host- cookie decides, whatever the duplicates.
	m = requestCookieMap(spaReq(true, "sky_spa=a", "sky_spa=b", "__Host-sky_spa=real"))
	if m["sky_spa"] != "real" {
		t.Fatalf("HTTPS duplicates: %v", m)
	}
}

func TestLiveSessionCookie_DuplicatesAndHTTPS(t *testing.T) {
	restore := withEnvVars(t, "dev", "")
	defer restore()
	a, b := strings.Repeat("a", 32), strings.Repeat("b", 32)
	v, _ := readSessionCookie(spaReq(false, "sky_sid="+a, "sky_sid="+b), "sky_sid")
	if v != a {
		t.Fatalf("HTTP duplicate sky_sid: got %q, want the first", v)
	}
	v, _ = readSessionCookie(spaReq(true, "sky_sid="+a), "sky_sid")
	if v != "" {
		t.Fatalf("a plain sky_sid over HTTPS was read: %q", v)
	}
	v, _ = readSessionCookie(spaReq(true, "sky_sid="+a, "__Host-sky_sid="+b), "sky_sid")
	if v != b {
		t.Fatalf("over HTTPS __Host-sky_sid decides: %q", v)
	}
}

func TestWithCookie_BadNameOrValueClassified(t *testing.T) {
	base := SkyResponse{Status: 200, Body: "ok"}
	for _, c := range []struct{ name, value string }{
		{"a b", "v"},
		{"", "v"},
		{"x;y", "v"},
		{"ok", "v; Domain=evil.example"},
		{"ok", "two words"},
		{"ok", "a,b"},
		{"ok", "line\r\nX: y"},
		{"ok", `back\slash`},
	} {
		got, ok := Server_withCookie(c.name, c.value, "Path=/", base).(SkyResponse)
		if !ok || got.Status != 500 || len(got.Cookies) != 0 {
			t.Fatalf("withCookie %q=%q was not refused: %+v", c.name, c.value, got)
		}
	}
	got := Server_withCookie("ok", "aGVsbG8=", "Path=/", base).(SkyResponse)
	if got.Status != 200 || len(got.Cookies) != 1 {
		t.Fatalf("a valid cookie was refused: %+v", got)
	}
	got = Server_withCookie("ok", "v", "Path=/\r\nSet-Cookie: x=y", base).(SkyResponse)
	if got.Status != 500 {
		t.Fatalf("attributes with a line break were accepted: %+v", got)
	}
}

func TestClearLiveSessionAndCookieNames(t *testing.T) {
	resp := Server_clearLiveSession(SkyResponse{Status: 200}).(SkyResponse)
	joined := strings.Join(resp.Cookies, "\n")
	for _, n := range liveSessionCookieNames {
		if !strings.Contains(joined, n+"=; Path=/; Max-Age=0") {
			t.Fatalf("clearLiveSession does not expire %s:\n%s", n, joined)
		}
	}
	if !strings.Contains(joined, "__Host-sky_sid=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax; Secure") {
		t.Fatalf("the __Host- clear lacks Secure:\n%s", joined)
	}
}

// ── Static mounts ─────────────────────────────────────────────────────

func staticFixture(t *testing.T) (root string, h http.Handler) {
	t.Helper()
	withTestAppSecurity(t, AppSecurity{})
	base := t.TempDir()
	root = filepath.Join(base, "public")
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	must(os.MkdirAll(filepath.Join(root, "sub"), 0o755))
	must(os.MkdirAll(filepath.Join(root, "withindex"), 0o755))
	must(os.MkdirAll(filepath.Join(root, ".well-known"), 0o755))
	must(os.MkdirAll(filepath.Join(root, ".git"), 0o755))
	must(os.WriteFile(filepath.Join(base, "secret.txt"), []byte("SECRET"), 0o644))
	must(os.WriteFile(filepath.Join(root, "ok.txt"), []byte("OK"), 0o644))
	must(os.WriteFile(filepath.Join(root, ".env"), []byte("TOKEN"), 0o644))
	must(os.WriteFile(filepath.Join(root, ".git", "config"), []byte("GIT"), 0o644))
	must(os.WriteFile(filepath.Join(root, "sub", "x.txt"), []byte("X"), 0o644))
	must(os.WriteFile(filepath.Join(root, "withindex", "index.html"), []byte("INDEX"), 0o644))
	must(os.WriteFile(filepath.Join(root, ".well-known", "security.txt"), []byte("CONTACT"), 0o644))
	must(os.Symlink(filepath.Join(base, "secret.txt"), filepath.Join(root, "leak.txt")))
	must(os.Symlink(base, filepath.Join(root, "up")))
	return root, staticMount("/s", root, "")
}

func staticGet(h http.Handler, p string) *httptest.ResponseRecorder {
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "http://app.example"+p, nil))
	return rec
}

func TestStaticMount_Rules(t *testing.T) {
	_, h := staticFixture(t)
	for _, p := range []string{"/s/leak.txt", "/s/up/secret.txt", "/s/../secret.txt", "/s/sub/../../secret.txt", "/s/.env", "/s/.git/config", "/s/sub/"} {
		rec := staticGet(h, p)
		if rec.Code == 200 || strings.Contains(rec.Body.String(), "SECRET") || strings.Contains(rec.Body.String(), "TOKEN") ||
			strings.Contains(rec.Body.String(), "GIT") || strings.Contains(rec.Body.String(), "x.txt") {
			t.Fatalf("GET %s: status=%d body=%q, want refused", p, rec.Code, rec.Body.String())
		}
	}
	for p, want := range map[string]string{
		"/s/ok.txt":                   "OK",
		"/s/sub/x.txt":                "X",
		"/s/withindex/":               "INDEX",
		"/s/.well-known/security.txt": "CONTACT",
	} {
		rec := staticGet(h, p)
		if rec.Code != 200 || rec.Body.String() != want {
			t.Fatalf("GET %s: status=%d body=%q, want 200 %q", p, rec.Code, rec.Body.String(), want)
		}
	}
}

// ── Redirects ─────────────────────────────────────────────────────────

func TestRedirectLocal_RefusesAnAbsoluteURL(t *testing.T) {
	for in, want := range map[string]string{
		"/notes?id=1":            "/notes?id=1",
		"https://evil.example/":  "/",
		"//evil.example/":        "/",
		"/\\evil.example":        "/",
		"javascript:alert(1)":    "/",
		"/ok\r\nSet-Cookie: x=y": "/",
	} {
		r := Server_redirectLocal(in).(SkyResponse)
		if r.Status != 302 || r.Headers["Location"] != want {
			t.Fatalf("redirectLocal %q: %d %q, want %q", in, r.Status, r.Headers["Location"], want)
		}
	}
}

// ── Session rotation closes the handler window to the old id ──────────

func TestRotation_PurgesTheHandlerWindow(t *testing.T) {
	restore := withEnvVars(t, "dev", "")
	defer restore()
	app := newRotationTestApp(t)
	rec := httptest.NewRecorder()
	app.handleInitial(rec, httptest.NewRequest(http.MethodGet, "/", nil))
	sid := cookieFromResponse(rec, "sky_sid")
	sess := mustGet(t, app, sid)
	sess.mu.Lock()
	sess.handlers = map[string]any{"h-old": "Msg"}
	sess.recordRenderGeneration("view-before-sign-in")
	if _, ok := sess.resolveHandler("view-before-sign-in", "h-old"); !ok {
		sess.mu.Unlock()
		t.Fatal("fixture: the render is not held")
	}
	app.rotateSessionLocked(sess, "")
	_, oldCookieResolves := sess.resolveHandlerFor("view-before-sign-in", "h-old", false)
	_, newCookieResolves := sess.resolveHandlerFor("view-before-sign-in", "h-old", true)
	sess.mu.Unlock()
	if oldCookieResolves {
		t.Fatal("a handler of a render made before the rotation resolves for a request without the new cookie")
	}
	if !newCookieResolves {
		t.Fatal("a handler of a render made before the rotation does not resolve for the victim's other tab (new cookie)")
	}
}

// ── Env settings that are code only now ───────────────────────────────

func TestRevocationCacheTTL_EnvCannotRaise(t *testing.T) {
	t.Setenv("SKY_LIVE_REVOCATION_CACHE_TTL", "300")
	if got := revocationCacheTTLFromEnv(); got != 0 {
		t.Fatalf("SKY_LIVE_REVOCATION_CACHE_TTL raised the window to %v; the default 0 must stand", got)
	}
	if got := revocationCacheTTLLowerOnly(60*time.Second, "10"); got != 10*time.Second {
		t.Fatalf("a lower env value must win: %v", got)
	}
	if got := revocationCacheTTLLowerOnly(60*time.Second, "600"); got != 60*time.Second {
		t.Fatalf("a higher env value must be ignored: %v", got)
	}
}

func TestCsrfOff_EnvIgnoredCodeHonoured(t *testing.T) {
	prior := csrfEnabled.Load()
	t.Cleanup(func() { csrfEnabled.Store(prior) })
	t.Setenv("SKY_CSRF", "off")
	refreshCsrfEnabled()
	if !csrfEnabled.Load() {
		t.Fatal("SKY_CSRF=off turned CSRF off from the env")
	}
}

// ── Basic auth ────────────────────────────────────────────────────────

func TestBasicAuth_CompareTakesTheDigest(t *testing.T) {
	// The compare is over fixed-length digests: equal strings match, and a
	// prefix or a longer guess does not.
	if !basicAuthEqual("admin", "admin") || basicAuthEqual("adm", "admin") || basicAuthEqual("admin!", "admin") || basicAuthEqual("", "admin") {
		t.Fatal("basicAuthEqual is wrong")
	}
	src, err := os.ReadFile("rt.go")
	if err != nil {
		t.Fatal(err)
	}
	body := string(src)
	i := strings.Index(body, "func Middleware_withBasicAuth(")
	j := strings.Index(body[i:], "\n}\n")
	fn := body[i : i+j]
	if strings.Contains(fn, "subtle.ConstantTimeCompare(") || !strings.Contains(fn, "basicAuthEqual(") {
		t.Fatal("Middleware.withBasicAuth compares the raw credentials (the lengths leak); it must compare digests (basicAuthEqual)")
	}
	k := strings.Index(body, "func basicAuthEqual(")
	if k < 0 || !strings.Contains(body[k:k+400], "sha256.Sum256") {
		t.Fatal("basicAuthEqual does not compare SHA-256 digests")
	}
}

// The Sky Console may be framed by the one App.withConsoleEmbedOrigin origin;
// the rest of the app keeps 'self'.
func TestSecurityHeaders_ConsoleEmbedOrigin(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{ConsoleEmbedOrigin: "https://hub.example", ConsoleEmbedOriginSet: true})
	h := http.Header{}
	securityHeadersFor(h, "/_sky/console/api/x")
	if !strings.HasSuffix(h.Get("Content-Security-Policy"), "; frame-ancestors 'self' https://hub.example") || h.Get("X-Frame-Options") != "" {
		t.Fatalf("console framing: %v", h)
	}
	h = http.Header{}
	securityHeadersFor(h, "/notes")
	if !strings.HasSuffix(h.Get("Content-Security-Policy"), "; frame-ancestors 'self'") || h.Get("X-Frame-Options") != "SAMEORIGIN" {
		t.Fatalf("app framing: %v", h)
	}
}
