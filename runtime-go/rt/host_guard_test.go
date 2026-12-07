//go:build !js

package rt

import (
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
)

// clearHostGuardEnv unsets every variable the Host guard and the bind
// resolution read. Env-based, so these tests must NOT run t.Parallel().
func clearHostGuardEnv(t *testing.T) {
	t.Helper()
	clearBindEnv(t)
	for _, k := range []string{"SKY_ALLOWED_HOSTS", "SKY_APP_URL"} {
		if old, ok := os.LookupEnv(k); ok {
			t.Cleanup(func() { os.Setenv(k, old) })
		} else {
			t.Cleanup(func() { os.Unsetenv(k) })
		}
		os.Unsetenv(k)
	}
}

// guardStatus sends one GET with the given Host header through the guard.
func guardStatus(t *testing.T, h http.Handler, host string) (int, string) {
	t.Helper()
	req := httptest.NewRequest(http.MethodGet, "/_sky/console", nil)
	req.Host = host
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec.Code, rec.Body.String()
}

func okHandler() http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusOK)
	})
}

// TestHostGuardRejectsAForeignHostOnALoopbackBind is the DNS-rebinding case: a
// page on evil.example re-points its name at 127.0.0.1, and the browser then
// sends `Host: evil.example:8000` to the loopback dev listener. Every route on
// that listener (the open dev console included) must refuse it.
func TestHostGuardRejectsAForeignHostOnALoopbackBind(t *testing.T) {
	clearHostGuardEnv(t)
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	for _, host := range []string{
		"evil.example:8000",
		"evil.example",
		"localhost.evil.example:8000", // a suffix trick, not a *.localhost name
		"evillocalhost:8000",
		"192.168.1.20:8000", // a LAN address is not allowed until listed
	} {
		code, body := guardStatus(t, h, host)
		if code != http.StatusForbidden {
			t.Fatalf("Host %q on a loopback bind: status %d, want 403", host, code)
		}
		if !strings.Contains(body, "SKY_ALLOWED_HOSTS") {
			t.Fatalf("Host %q: the 403 body does not name SKY_ALLOWED_HOSTS: %q", host, body)
		}
	}
}

// TestHostGuardAcceptsEveryDefaultAllowedHost — the guard must not break any
// ordinary local flow: a browser on localhost / 127.0.0.1 / [::1], a
// *.localhost name, the Android emulator's alias for the host, the bind
// address itself, and a client that sends no Host at all (HTTP/1.0).
func TestHostGuardAcceptsEveryDefaultAllowedHost(t *testing.T) {
	clearHostGuardEnv(t)
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	for _, host := range []string{
		"localhost:8000",
		"localhost",
		"LOCALHOST:8000",
		"localhost.:8000",
		"127.0.0.1:8000",
		"127.0.0.1",
		"[::1]:8000",
		"[::1]",
		"app.localhost:8000",
		"a.b.localhost",
		"10.0.2.2:8951",
		"",
	} {
		if code, body := guardStatus(t, h, host); code != http.StatusOK {
			t.Fatalf("default-allowed Host %q rejected: %d %q", host, code, body)
		}
	}
	// The bind address is allowed even when it is not 127.0.0.1.
	h6 := hostGuardMiddleware("::1", okHandler())
	if code, _ := guardStatus(t, h6, "[::1]:8000"); code != http.StatusOK {
		t.Fatalf("bind address [::1] rejected on a ::1 bind: %d", code)
	}
}

// TestHostGuardAcceptsTheAppURLHost — the host of SKY_APP_URL (the address a
// native shell loads) is allowed without listing it again.
func TestHostGuardAcceptsTheAppURLHost(t *testing.T) {
	clearHostGuardEnv(t)
	os.Setenv("SKY_APP_URL", "http://devbox.test:9000/")
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	if code, _ := guardStatus(t, h, "devbox.test:8000"); code != http.StatusOK {
		t.Fatalf("SKY_APP_URL host rejected: %d", code)
	}
	if code, _ := guardStatus(t, h, "evil.example:8000"); code != http.StatusForbidden {
		t.Fatalf("SKY_APP_URL opened the guard to every host: %d", code)
	}
}

// TestHostGuardHonoursSkyAllowedHosts — LAN phones, a dev proxy name and
// Codespaces-style wildcard names are allowed once listed.
func TestHostGuardHonoursSkyAllowedHosts(t *testing.T) {
	clearHostGuardEnv(t)
	os.Setenv("SKY_ALLOWED_HOSTS", " app.test , *.app.github.dev,192.168.1.20:8000 ,.corp.test")
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	for _, host := range []string{
		"app.test",
		"app.test:8000",
		"fuzzy-space-8000.app.github.dev",
		"192.168.1.20:8000",
		"192.168.1.20:9999", // a listed entry names a host; the port is not part of it
		"x.corp.test",
	} {
		if code, body := guardStatus(t, h, host); code != http.StatusOK {
			t.Fatalf("listed Host %q rejected: %d %q", host, code, body)
		}
	}
	for _, host := range []string{"app.github.dev", "evil.example", "notapp.test"} {
		if code, _ := guardStatus(t, h, host); code != http.StatusForbidden {
			t.Fatalf("unlisted Host %q accepted: %d", host, code)
		}
	}
}

// TestHostGuardStarIsRefused — `SKY_ALLOWED_HOSTS=*` turned the guard off
// before v0.33.0. An env var may not weaken a security default, so `*` is
// refused (logged once) and the guard stays on.
func TestHostGuardStarIsRefused(t *testing.T) {
	clearHostGuardEnv(t)
	os.Setenv("SKY_ALLOWED_HOSTS", "*")
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	if code, _ := guardStatus(t, h, "evil.example:8000"); code != http.StatusForbidden {
		t.Fatalf("SKY_ALLOWED_HOSTS=* must not disable the guard: %d", code)
	}
}

// TestHostGuardIsNotAppliedOnANonLoopbackBind — production binds all
// interfaces behind a proxy that may rewrite Host, and an operator's SKY_HOST
// names a real interface. The guard is for the loopback dev listener only.
func TestHostGuardIsNotAppliedOnANonLoopbackBind(t *testing.T) {
	clearHostGuardEnv(t)
	for _, bind := range []string{"", "0.0.0.0", "::", "10.0.0.5"} {
		h := hostGuardMiddleware(bind, okHandler())
		if code, _ := guardStatus(t, h, "evil.example:8000"); code != http.StatusOK {
			t.Fatalf("bind %q: guard applied on a non-loopback bind (status %d)", bind, code)
		}
	}
}

// TestBothListenersApplyTheHostGuard — the guard is wired into the handler
// chain of BOTH listeners (Sky.Live and Sky.Http.Server), in front of every
// route, including the console and a user route. It is tested through the
// real chain builders, not through the middleware alone.
func TestBothListenersApplyTheHostGuard(t *testing.T) {
	clearHostGuardEnv(t)
	mux := http.NewServeMux()
	mux.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusOK) })

	for name, h := range map[string]http.Handler{
		"Sky.Live":        liveListenerHandler(mux, "127.0.0.1"),
		"Sky.Http.Server": serverListenerHandler(mux, nil, "127.0.0.1"),
	} {
		for _, path := range []string{"/", "/_sky/console", "/_sky/sse", "/api/thing"} {
			req := httptest.NewRequest(http.MethodGet, path, nil)
			req.Host = "evil.example:8000"
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != http.StatusForbidden {
				t.Fatalf("%s %s with a foreign Host: status %d, want 403", name, path, rec.Code)
			}
		}
		req := httptest.NewRequest(http.MethodGet, "/", nil)
		req.Host = "localhost:8000"
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("%s: localhost request rejected: %d %q", name, rec.Code, rec.Body.String())
		}
	}
}

// setDesktopWindowMode turns desktop window mode on for one test.
func setDesktopWindowMode(t *testing.T) {
	t.Helper()
	was := desktopWindowMode.Load()
	desktopWindowMode.Store(true)
	ResetConsoleAuthStateForTesting()
	t.Cleanup(func() {
		desktopWindowMode.Store(was)
		ResetConsoleAuthStateForTesting()
	})
}

// setEnvForTest sets one variable for one test and restores it afterwards.
func setEnvForTest(t *testing.T, k, v string) {
	t.Helper()
	if old, ok := os.LookupEnv(k); ok {
		t.Cleanup(func() { os.Setenv(k, old) })
	} else {
		t.Cleanup(func() { os.Unsetenv(k) })
	}
	os.Setenv(k, v)
}

// TestHostGuardIsOffInProductionOnALoopbackBind is E-1: the documented
// production layout "process on loopback behind a local proxy"
// (ENV=production SKY_HOST=127.0.0.1) got a 403 for every proxied request,
// because the proxy forwards the public Host. The guard exists for the open
// dev console; in production the console is authenticated, so the guard is
// off there.
func TestHostGuardIsOffInProductionOnALoopbackBind(t *testing.T) {
	clearHostGuardEnv(t)
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	setEnvForTest(t, "ENV", "production")
	setEnvForTest(t, "SKY_HOST", "127.0.0.1")
	mux := http.NewServeMux()
	mux.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusOK) })
	for name, h := range map[string]http.Handler{
		"Sky.Live":        liveListenerHandler(mux, "127.0.0.1"),
		"Sky.Http.Server": serverListenerHandler(mux, nil, "127.0.0.1"),
	} {
		for _, path := range []string{"/", "/_sky/healthz"} {
			req := httptest.NewRequest(http.MethodGet, path, nil)
			req.Host = "shop.example.com"
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Fatalf("%s %s: production loopback bind answered %d to the proxied public Host, want 200 (%q)",
					name, path, rec.Code, rec.Body.String())
			}
		}
	}
	if hostGuardApplies("127.0.0.1") {
		t.Fatal("hostGuardApplies is true in production; the WebSocket upgrade path would still refuse the public Host")
	}
}

// TestHostGuardAdmitsThePublicURLHosts — outside production a dev proxy or a
// staging name in <PREFIX>_PUBLIC_URL (one exact https origin, the same variable
// the /_rpc origin guard reads) is admitted without listing it twice.
func TestHostGuardAdmitsThePublicURLHosts(t *testing.T) {
	clearHostGuardEnv(t)
	setEnvForTest(t, "SKY_PUBLIC_URL", "https://app.example.test/")
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	for _, host := range []string{"app.example.test", "app.example.test:443"} {
		if code, body := guardStatus(t, h, host); code != http.StatusOK {
			t.Fatalf("SKY_PUBLIC_URL host %q rejected: %d %q", host, code, body)
		}
	}
	if code, _ := guardStatus(t, h, "evil.example"); code != http.StatusForbidden {
		t.Fatalf("SKY_PUBLIC_URL opened the guard to every host: %d", code)
	}
	// v0.33.0: one exact https origin only. A list is refused whole.
	setEnvForTest(t, "SKY_PUBLIC_URL", "https://app.example.test/, http://second.example.test:8443")
	h = hostGuardMiddleware("127.0.0.1", okHandler())
	if code, _ := guardStatus(t, h, "second.example.test:8443"); code != http.StatusForbidden {
		t.Fatalf("a SKY_PUBLIC_URL list must be refused: %d", code)
	}
}

// TestHostGuard403NamesEveryWayIn — the 403 must not call a production-like
// server a "dev server", and must name both variables that admit a name.
func TestHostGuard403NamesEveryWayIn(t *testing.T) {
	clearHostGuardEnv(t)
	h := hostGuardMiddleware("127.0.0.1", okHandler())
	_, body := guardStatus(t, h, "evil.example")
	if strings.Contains(body, "dev server") {
		t.Fatalf("403 body still says \"dev server\": %q", body)
	}
	for _, want := range []string{"SKY_ALLOWED_HOSTS", "SKY_PUBLIC_URL", "evil.example",
		"see docs/migration/v0.27.md#loopback-host-guard"} {
		if !strings.Contains(body, want) {
			t.Fatalf("403 body does not name %s: %q", want, body)
		}
	}
}

// TestLoopbackOnlyGuardIgnoresProduction — the Sky.Webview loopback server
// serves the user's rendered data to a browser engine on this machine. It is
// never behind a proxy, so its guard stays on in production.
func TestLoopbackOnlyGuardIgnoresProduction(t *testing.T) {
	clearHostGuardEnv(t)
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	setEnvForTest(t, "ENV", "production")
	h := webviewLoopbackGuard(okHandler())
	if code, _ := guardStatus(t, h, "evil.example:8000"); code != http.StatusForbidden {
		t.Fatalf("webview loopback server in production: foreign Host got %d, want 403", code)
	}
	if code, _ := guardStatus(t, h, "127.0.0.1:8000"); code != http.StatusOK {
		t.Fatalf("webview loopback server refused its own window: %d", code)
	}
}

// TestDesktopWindowModeKeepsTheGuardAndLoopback is DESK: a Sky.Live app in a
// desktop window keeps the Host guard and the loopback bind even when an
// operator layer sets ENV=production.
func TestDesktopWindowModeKeepsTheGuardAndLoopback(t *testing.T) {
	clearHostGuardEnv(t)
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	setEnvForTest(t, "ENV", "production")
	setDesktopWindowMode(t)
	if got, _ := resolveBindHost(); got != "127.0.0.1" {
		t.Fatalf("desktop window with ENV=production binds %q, want 127.0.0.1", got)
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusOK) })
	h := liveListenerHandler(mux, "127.0.0.1")
	req := httptest.NewRequest(http.MethodGet, "/", nil)
	req.Host = "evil.example:8000"
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Fatalf("desktop window in production: foreign Host got %d, want 403", rec.Code)
	}
	// An explicit SKY_HOST still wins.
	setEnvForTest(t, "SKY_HOST", "0.0.0.0")
	if got, _ := resolveBindHost(); got != "0.0.0.0" {
		t.Fatalf("desktop window ignored SKY_HOST: %q", got)
	}
}

// TestDesktopWindowModeClosesTheDevConsole is DESK: a packaged desktop app
// runs with no ENV, so it used to mount the console dev-open (no login) on
// its loopback port, readable by any local process. In desktop window mode
// the console is off unless SKY_CONSOLE_AUTH names a mode.
func TestDesktopWindowModeClosesTheDevConsole(t *testing.T) {
	clearHostGuardEnv(t)
	setEnvForTest(t, "SKY_CONSOLE_AUTH", "")
	os.Unsetenv("SKY_CONSOLE_AUTH")
	ResetConsoleAuthStateForTesting()
	if m := resolveConsoleAuthMode(); m != consoleAuthModeDevOpen {
		t.Fatalf("precondition: a dev process resolves %s, want dev-open", describeConsoleAuthMode(m))
	}
	setDesktopWindowMode(t)
	if m := resolveConsoleAuthMode(); m != consoleAuthModeOff {
		t.Fatalf("desktop window resolves console mode %s, want off", describeConsoleAuthMode(m))
	}
	os.Setenv("SKY_CONSOLE_AUTH", "token")
	if m := resolveConsoleAuthMode(); m != consoleAuthModeToken {
		t.Fatalf("desktop window ignored an explicit SKY_CONSOLE_AUTH=token: %s", describeConsoleAuthMode(m))
	}
}
