//go:build cgo && darwin

package rt

import (
	"testing"
	"time"
)

// The desktop window's loopback server has the Sky.Live listener's header
// and idle timeouts (v0.33.0). Before, it had none, so one slow client on
// the loopback held a connection and a goroutine for ever. It has no read or
// write timeout: it serves a long-lived event stream, like Sky.Live.
func TestWebviewLoopback_HasHeaderAndIdleTimeouts(t *testing.T) {
	withTestAppSecurity(t, AppSecurity{})
	t.Setenv("SKY_HTTP_READ_HEADER_TIMEOUT", "")
	t.Setenv("SKY_HTTP_IDLE_TIMEOUT", "")
	st := &webviewState{}
	st.currentBody.Store("<p>t</p>")
	srv, _, err := startWebviewLoopback(t.TempDir(), st)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = srv.Close() })
	if srv.ReadHeaderTimeout != 10*time.Second || srv.IdleTimeout != 120*time.Second {
		t.Errorf("webview loopback: header %v idle %v, want 10s and 2m0s", srv.ReadHeaderTimeout, srv.IdleTimeout)
	}
	if srv.ReadTimeout != 0 || srv.WriteTimeout != 0 {
		t.Errorf("webview loopback: read %v write %v, want none (the event stream is long-lived)", srv.ReadTimeout, srv.WriteTimeout)
	}
}
