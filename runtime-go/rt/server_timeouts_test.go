//go:build !js

package rt

import (
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"
)

// The listener's timeouts: "0" (and a negative or unparsable value) no
// longer turns a timeout off, and a value under the floor is raised to it.
// Before v0.33.0, SKY_HTTP_READ_TIMEOUT=0 served with no read timeout.
func TestServerTimeouts_ZeroRefusedAndFloorClamped(t *testing.T) {
	t.Setenv("SKY_HTTP_READ_HEADER_TIMEOUT", "0")
	t.Setenv("SKY_HTTP_READ_TIMEOUT", "-5s")
	t.Setenv("SKY_HTTP_WRITE_TIMEOUT", "1ms")
	t.Setenv("SKY_HTTP_IDLE_TIMEOUT", "5m")

	got := make(chan *http.Server, 1)
	var wg sync.WaitGroup
	serverListenStartedHook = func(s *http.Server) { got <- s }
	t.Cleanup(func() { serverListenStartedHook = nil })
	wg.Add(1)
	go func() {
		defer wg.Done()
		defer func() { _ = recover() }()
		anyTaskInvoke(Server_listen(0, []any{Server_get("/x", func(SkyRequest) any {
			return func() any { return SkyResponse{Status: 200, Body: "ok"} }
		})}))
	}()
	var srv *http.Server
	select {
	case srv = <-got:
	case <-time.After(10 * time.Second):
		t.Fatal("the listener never started")
	}
	defer func() { _ = srv.Close(); wg.Wait() }()
	if srv.ReadHeaderTimeout != serverReadHeaderTimeout {
		t.Errorf("READ_HEADER_TIMEOUT=0: %v, want the default %v (0 must not turn it off)", srv.ReadHeaderTimeout, serverReadHeaderTimeout)
	}
	if srv.ReadTimeout != serverReadTimeout {
		t.Errorf("READ_TIMEOUT=-5s: %v, want the default %v", srv.ReadTimeout, serverReadTimeout)
	}
	if srv.WriteTimeout != time.Second {
		t.Errorf("WRITE_TIMEOUT=1ms: %v, want the 1s floor", srv.WriteTimeout)
	}
	if srv.IdleTimeout != serverIdleTimeout {
		t.Errorf("IDLE_TIMEOUT=5m: %v, want the default %v (the env may only shorten a timeout)", srv.IdleTimeout, serverIdleTimeout)
	}
}

// The env may only SHORTEN a server timeout (v0.33.0). Before, any value of
// at least 1 s was taken, so SKY_HTTP_READ_HEADER_TIMEOUT=24h turned the
// slow-header (Slowloris) guard off in all but name. A longer timeout is now
// code only: App.withServerTimeouts / Live.withServerTimeouts /
// Server.withServerTimeouts.
func TestServerTimeouts_EnvOnlyShortens(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	t.Setenv("SKY_HTTP_READ_HEADER_TIMEOUT", "24h")
	t.Setenv("SKY_HTTP_READ_TIMEOUT", "10s")
	t.Setenv("SKY_HTTP_WRITE_TIMEOUT", "")
	t.Setenv("SKY_HTTP_IDLE_TIMEOUT", "")
	got := resolveServerTimeouts(AppSecurityConfig())
	if got.readHeader != serverReadHeaderTimeout {
		t.Errorf("READ_HEADER_TIMEOUT=24h with no builder: %v, want the default %v", got.readHeader, serverReadHeaderTimeout)
	}
	if got.read != 10*time.Second {
		t.Errorf("READ_TIMEOUT=10s: %v, want 10s (the env may shorten)", got.read)
	}
	if got.write != serverWriteTimeout || got.idle != serverIdleTimeout {
		t.Errorf("unset: write %v idle %v, want the defaults", got.write, got.idle)
	}
}

// The code builder sets a longer timeout, and the env may only shorten what
// the code set.
func TestServerTimeouts_CodeBuilderThenEnvShortens(t *testing.T) {
	s, err := parseAppSecurity([]securityPair{{"serverTimeouts", "20000 120000 600000 300000"}})
	if err != nil {
		t.Fatalf("withServerTimeouts: %v", err)
	}
	withTestAppSecurity(t, s)
	t.Setenv("SKY_HTTP_READ_HEADER_TIMEOUT", "")
	t.Setenv("SKY_HTTP_READ_TIMEOUT", "")
	t.Setenv("SKY_HTTP_WRITE_TIMEOUT", "11m")
	t.Setenv("SKY_HTTP_IDLE_TIMEOUT", "1m")
	got := resolveServerTimeouts(AppSecurityConfig())
	want := serverTimeoutSet{readHeader: 20 * time.Second, read: 2 * time.Minute, write: 10 * time.Minute, idle: time.Minute}
	if got != want {
		t.Errorf("got %+v, want %+v (code values, WRITE=11m refused, IDLE=1m taken)", got, want)
	}

	// The Server.listen listener takes them.
	srv := startServerForTimeouts(t)
	if srv.ReadHeaderTimeout != want.readHeader || srv.ReadTimeout != want.read ||
		srv.WriteTimeout != want.write || srv.IdleTimeout != want.idle {
		t.Errorf("listener: %v %v %v %v, want %+v", srv.ReadHeaderTimeout, srv.ReadTimeout, srv.WriteTimeout, srv.IdleTimeout, want)
	}

	// The Sky.Live listener takes the header and idle timeouts (its event
	// stream runs for as long as the page is open, so it has no read or
	// write timeout).
	rh, idle := liveListenerTimeouts()
	if rh != want.readHeader || idle != want.idle {
		t.Errorf("Sky.Live listener: header %v idle %v, want %v %v", rh, idle, want.readHeader, want.idle)
	}
}

// The Sky.Live listener follows the same env rule: SKY_HTTP_READ_HEADER_TIMEOUT
// may shorten its header timeout, never lengthen it.
func TestServerTimeouts_LiveListenerFollowsTheSetting(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	t.Setenv("SKY_HTTP_READ_HEADER_TIMEOUT", "5s")
	t.Setenv("SKY_HTTP_IDLE_TIMEOUT", "1h")
	rh, idle := liveListenerTimeouts()
	if rh != 5*time.Second {
		t.Errorf("Sky.Live header timeout: %v, want 5s", rh)
	}
	if idle != serverIdleTimeout {
		t.Errorf("Sky.Live idle timeout with IDLE=1h: %v, want the default %v", idle, serverIdleTimeout)
	}
}

// A code value under the 1 s floor, or a value that is not four whole
// numbers of milliseconds, fails the start naming the builder.
func TestServerTimeouts_BuilderValidation(t *testing.T) {
	for _, bad := range []string{"500 30000 30000 120000", "10000 30000 30000", "a b c d", "10000 30000 30000 -1"} {
		_, err := parseAppSecurity([]securityPair{{"serverTimeouts", bad}})
		if err == nil || !strings.Contains(err.Error(), "withServerTimeouts") {
			t.Errorf("serverTimeouts %q: want an error naming withServerTimeouts, got %v", bad, err)
		}
	}
}

// startServerForTimeouts starts Server.listen on a free port and returns the
// *http.Server it built.
func startServerForTimeouts(t *testing.T) *http.Server {
	t.Helper()
	got := make(chan *http.Server, 1)
	var wg sync.WaitGroup
	serverListenStartedHook = func(s *http.Server) { got <- s }
	t.Cleanup(func() { serverListenStartedHook = nil })
	wg.Add(1)
	go func() {
		defer wg.Done()
		defer func() { _ = recover() }()
		anyTaskInvoke(Server_listen(0, []any{Server_get("/x", func(SkyRequest) any {
			return func() any { return SkyResponse{Status: 200, Body: "ok"} }
		})}))
	}()
	var srv *http.Server
	select {
	case srv = <-got:
	case <-time.After(10 * time.Second):
		t.Fatal("the listener never started")
	}
	t.Cleanup(func() { _ = srv.Close(); wg.Wait() })
	return srv
}

// The outbound timeouts follow the same rule (v0.33.0): "0" no longer turns
// SKY_HTTP_CLIENT_TIMEOUT or SKY_HTTP_STREAM_HEADER_TIMEOUT off, a negative
// or unparsable value is refused, and the env may only shorten the code value
// (Http.withTimeout) or the default.
func TestOutboundTimeouts_EnvOnlyShortens(t *testing.T) {
	for _, c := range []struct {
		env  string
		want time.Duration
	}{
		{"", 30 * time.Second},
		{"0", 30 * time.Second},
		{"-1s", 30 * time.Second},
		{"soon", 30 * time.Second},
		{"180s", 30 * time.Second},
		{"10s", 10 * time.Second},
	} {
		t.Setenv("SKY_HTTP_CLIENT_TIMEOUT", c.env)
		if got := skyHTTPClientTimeout(); got != c.want {
			t.Errorf("SKY_HTTP_CLIENT_TIMEOUT=%q: %v, want %v", c.env, got, c.want)
		}
		t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", c.env)
		if got := httpEnvTimeout("SKY_HTTP_STREAM_HEADER_TIMEOUT", streamHeaderTimeout); got != c.want {
			t.Errorf("SKY_HTTP_STREAM_HEADER_TIMEOUT=%q: %v, want %v", c.env, got, c.want)
		}
	}

	// Http.withTimeout is the code value: the env may only shorten it.
	for _, c := range []struct {
		env  string
		ms   int
		want time.Duration
	}{
		{"", 60000, time.Minute},
		{"90s", 60000, time.Minute},
		{"10s", 60000, 10 * time.Second},
		{"0", 60000, time.Minute},
		{"", 0, 0},                   // withTimeout 0: no timeout, as the code chose
		{"10s", 0, 10 * time.Second}, // the env may still set a shorter one
	} {
		t.Setenv("SKY_HTTP_CLIENT_TIMEOUT", c.env)
		if got := httpClientFor(c.ms, true, 10).Timeout; got != c.want {
			t.Errorf("withTimeout %d, SKY_HTTP_CLIENT_TIMEOUT=%q: %v, want %v", c.ms, c.env, got, c.want)
		}
	}
}
