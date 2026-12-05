//go:build !js

package rt

import (
	"net/http"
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
	if srv.IdleTimeout != 5*time.Minute {
		t.Errorf("IDLE_TIMEOUT=5m: %v, want 5m (a longer timeout stays possible)", srv.IdleTimeout)
	}
}
