//go:build !js

package rt

// console_gate_test.go — consoleMustGate (v0.32.6, P5): the open dev console
// and /_sky/metrics are for a loopback bind outside production only. A
// development ENV names how the app behaves, not who can reach it.

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

// consoleGateEnv sets up a process with no SKY_CONSOLE_AUTH, the given ENV
// and one listener bound to bind.
func consoleGateEnv(t *testing.T, env, bind string) {
	t.Helper()
	t.Chdir(t.TempDir()) // the dev token file lands here
	t.Setenv("SKY_CONSOLE_AUTH", "")
	t.Setenv("SKY_ENV", "")
	t.Setenv("SKY_ADMIN_TOKEN", "")
	t.Setenv("SKY_METRICS_TOKEN", "")
	t.Setenv("SKY_CONSOLE_TOKEN_SECRET", "")
	t.Setenv("SKY_RUNTIME_MODE", "")
	t.Setenv("ENV", env)
	clearProductionMode()
	ResetConsoleAuthStateForTesting()
	resetServingBind()
	recordServingBind(bind)
	t.Cleanup(func() {
		clearProductionMode()
		ResetConsoleAuthStateForTesting()
		resetServingBind()
	})
}

func consoleGateStatus(t *testing.T) (console, metrics int) {
	t.Helper()
	w := httptest.NewRecorder()
	r := httptest.NewRequest(http.MethodGet, "/_sky/console", nil)
	r.RemoteAddr = "192.0.2.10:5000"
	if consoleAccessAllowed(w, r) {
		console = http.StatusOK
	} else {
		console = w.Code
	}
	mw := httptest.NewRecorder()
	mr := httptest.NewRequest(http.MethodGet, "/_sky/metrics", nil)
	mr.RemoteAddr = "192.0.2.10:5000"
	HandleMetrics(mw, mr)
	return console, mw.Code
}

func TestConsoleMustGate_EnvUnsetOnAllInterfaces_401(t *testing.T) {
	consoleGateEnv(t, "", "0.0.0.0")
	c, m := consoleGateStatus(t)
	if c != http.StatusUnauthorized || m != http.StatusUnauthorized {
		t.Fatalf("ENV unset on 0.0.0.0: console %d, metrics %d; want 401 and 401", c, m)
	}
}

func TestConsoleMustGate_EnvUnsetOnAllInterfacesEmptyHost_401(t *testing.T) {
	consoleGateEnv(t, "", "") // ":port" = every interface
	c, m := consoleGateStatus(t)
	if c != http.StatusUnauthorized || m != http.StatusUnauthorized {
		t.Fatalf("ENV unset on :port: console %d, metrics %d; want 401 and 401", c, m)
	}
}

func TestConsoleMustGate_DevEnvOnAllInterfaces_401(t *testing.T) {
	consoleGateEnv(t, "dev", "0.0.0.0")
	c, m := consoleGateStatus(t)
	if c != http.StatusUnauthorized || m != http.StatusUnauthorized {
		t.Fatalf("ENV=dev on 0.0.0.0: console %d, metrics %d; want 401 and 401", c, m)
	}
}

func TestConsoleMustGate_LoopbackStaysOpen(t *testing.T) {
	for _, env := range []string{"", "dev", "development", "local"} {
		consoleGateEnv(t, env, "127.0.0.1")
		c, m := consoleGateStatus(t)
		if c != http.StatusOK || m != http.StatusOK {
			t.Fatalf("ENV=%q on loopback: console %d, metrics %d; want the open dev console (200, 200)", env, c, m)
		}
	}
}

func TestConsoleMustGate_AdminBearerOpensOffHost(t *testing.T) {
	consoleGateEnv(t, "", "0.0.0.0")
	t.Setenv("SKY_ADMIN_TOKEN", "an-admin-token-of-enough-length-000")
	r := httptest.NewRequest(http.MethodGet, "/_sky/metrics", nil)
	r.Header.Set("Authorization", "Bearer an-admin-token-of-enough-length-000")
	w := httptest.NewRecorder()
	HandleMetrics(w, r)
	if w.Code != http.StatusOK {
		t.Fatalf("the admin bearer must open metrics on an off-host dev bind, got %d", w.Code)
	}
}

func TestConsoleMustGate_Predicate(t *testing.T) {
	t.Setenv("ENV", "")
	t.Setenv("SKY_ENV", "")
	clearProductionMode()
	t.Cleanup(clearProductionMode)
	cases := []struct {
		bind  string
		known bool
		want  bool
	}{
		{"127.0.0.1", true, false},
		{"::1", true, false},
		{"localhost", true, false},
		{"0.0.0.0", true, true},
		{"", true, true},
		{"192.168.1.20", true, true},
		{"", false, false}, // no listener recorded: only production gates
	}
	for _, c := range cases {
		if got := consoleMustGate(c.bind, c.known); got != c.want {
			t.Errorf("consoleMustGate(%q, %v) = %v, want %v", c.bind, c.known, got, c.want)
		}
	}
	SetProductionMode(true)
	if !consoleMustGate("127.0.0.1", true) {
		t.Error("production gates on loopback too")
	}
}

func TestRecordServingBind_OffLoopbackIsSticky(t *testing.T) {
	resetServingBind()
	t.Cleanup(resetServingBind)
	recordServingBind("0.0.0.0")
	recordServingBind("127.0.0.1")
	if h, ok := servingBindHost(); !ok || h != "0.0.0.0" {
		t.Fatalf("one off-loopback listener must keep the process gated, got %q %v", h, ok)
	}
}
