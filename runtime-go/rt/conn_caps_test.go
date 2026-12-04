//go:build !js

package rt

// conn_caps_test.go — the stream caps of conn_caps.go (v0.32.6): a Sky.Live
// SSE stream, a WebSocket and a streamed text/event-stream response (the
// Sky.Spa /_sky/sub endpoint) are each bounded globally and per client, and a
// refusal is a 503 with Retry-After that names the cap.

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func capStreamReq(peer string, xff string) *http.Request {
	r := httptest.NewRequest(http.MethodGet, "/_sky/sse", nil)
	r.Host = "localhost"
	r.RemoteAddr = peer
	if xff != "" {
		r.Header.Set("X-Forwarded-For", xff)
	}
	return r
}

func assertStreamRefused(t *testing.T, rr *httptest.ResponseRecorder, wantCap string) {
	t.Helper()
	if rr.Code != http.StatusServiceUnavailable {
		t.Fatalf("status = %d, want 503 (body %q)", rr.Code, rr.Body.String())
	}
	if rr.Header().Get("Retry-After") == "" {
		t.Fatalf("a refused stream has no Retry-After")
	}
	var body struct {
		Status string `json:"status"`
		Cap    string `json:"cap"`
		Limit  int    `json:"limit"`
	}
	if err := json.Unmarshal(rr.Body.Bytes(), &body); err != nil {
		t.Fatalf("refusal body is not JSON: %v (%q)", err, rr.Body.String())
	}
	if body.Cap != wantCap || body.Limit < 1 {
		t.Fatalf("refusal names cap %q limit %d, want %q", body.Cap, body.Limit, wantCap)
	}
}

func TestStreamCapGlobal(t *testing.T) {
	resetStreamPools()
	resetUnconfiguredProxy()
	defer resetStreamPools()
	setStreamCaps(streamLiveSSE, 3, 64)
	var releases []func()
	for i := 0; i < 3; i++ {
		rel, ok := streamEnter(httptest.NewRecorder(), capStreamReq("203.0.113."+string(rune('1'+i))+":1000", ""), streamLiveSSE)
		if !ok {
			t.Fatalf("stream %d refused under the cap", i)
		}
		releases = append(releases, rel)
	}
	rr := httptest.NewRecorder()
	if _, ok := streamEnter(rr, capStreamReq("203.0.113.9:1000", ""), streamLiveSSE); ok {
		t.Fatalf("a fourth stream was admitted over a global cap of 3")
	}
	assertStreamRefused(t, rr, "live-sse global")
	releases[0]()
	releases[0]() // a second release is a no-op
	if got := openStreams(streamLiveSSE); got != 2 {
		t.Fatalf("open streams after one release = %d, want 2", got)
	}
	if _, ok := streamEnter(httptest.NewRecorder(), capStreamReq("203.0.113.9:1000", ""), streamLiveSSE); !ok {
		t.Fatalf("a released slot was not reused")
	}
}

func TestStreamCapPerClient(t *testing.T) {
	resetStreamPools()
	resetUnconfiguredProxy()
	defer resetStreamPools()
	setStreamCaps(streamLiveSSE, 100, 2)
	for i := 0; i < 2; i++ {
		if _, ok := streamEnter(httptest.NewRecorder(), capStreamReq("198.51.100.7:1000", ""), streamLiveSSE); !ok {
			t.Fatalf("stream %d of one client refused under the cap", i)
		}
	}
	rr := httptest.NewRecorder()
	if _, ok := streamEnter(rr, capStreamReq("198.51.100.7:2000", ""), streamLiveSSE); ok {
		t.Fatalf("a third stream from one client was admitted over a per-client cap of 2")
	}
	assertStreamRefused(t, rr, "live-sse per-client")
	// Another client is not affected.
	if _, ok := streamEnter(httptest.NewRecorder(), capStreamReq("198.51.100.8:1000", ""), streamLiveSSE); !ok {
		t.Fatalf("another client was refused by the first client's cap")
	}
}

// Behind a proxy the app does not trust, every client has the proxy's
// address: the per-client cap would let one client lock everyone out, so only
// the global cap applies.
func TestStreamCapPerClientOffBehindUntrustedProxy(t *testing.T) {
	resetStreamPools()
	resetUnconfiguredProxy()
	defer resetStreamPools()
	defer resetUnconfiguredProxy()
	setStreamCaps(streamLiveSSE, 100, 2)
	for i := 0; i < 10; i++ {
		rr := httptest.NewRecorder()
		if _, ok := streamEnter(rr, capStreamReq("10.0.0.5:4000", "198.51.100.20"), streamLiveSSE); !ok {
			t.Fatalf("stream %d through an untrusted proxy was refused by a per-client cap", i)
		}
	}
	if got := openStreams(streamLiveSSE); got != 10 {
		t.Fatalf("open streams = %d, want 10", got)
	}
}

// handleSSE refuses before any session work: no cookie is needed to see it.
func TestLiveSSEStreamCapRefusesBeforeSession(t *testing.T) {
	resetStreamPools()
	resetUnconfiguredProxy()
	defer resetStreamPools()
	setStreamCaps(streamLiveSSE, 1, 1)
	if _, ok := streamEnter(httptest.NewRecorder(), capStreamReq("203.0.113.1:1", ""), streamLiveSSE); !ok {
		t.Fatal("first slot refused")
	}
	app := &liveApp{store: newMemoryStore(0), locker: newSessionLocker(), msgTags: map[string]int{}}
	rr := httptest.NewRecorder()
	app.handleSSE(rr, capStreamReq("203.0.113.2:1", ""))
	assertStreamRefused(t, rr, "live-sse global")
	if got := openStreams(streamLiveSSE); got != 1 {
		t.Fatalf("a refused SSE request changed the count: %d", got)
	}
	// An admitted request that ends (session lost) gives its slot back.
	resetStreamPools()
	rr = httptest.NewRecorder()
	app.handleSSE(rr, capStreamReq("203.0.113.2:1", ""))
	if got := openStreams(streamLiveSSE); got != 0 {
		t.Fatalf("an ended SSE request kept its slot: %d open", got)
	}
}

func TestWebSocketStreamCap(t *testing.T) {
	resetStreamPools()
	resetUnconfiguredProxy()
	defer resetStreamPools()
	setStreamCaps(streamWebSocket, 1, 1)
	if _, ok := streamEnter(httptest.NewRecorder(), capStreamReq("203.0.113.1:1", ""), streamWebSocket); !ok {
		t.Fatal("first slot refused")
	}
	r := capStreamReq("203.0.113.2:1", "")
	r.Header.Set("Connection", "Upgrade")
	r.Header.Set("Upgrade", "websocket")
	r.Header.Set("Sec-WebSocket-Version", "13")
	r.Header.Set("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
	rr := httptest.NewRecorder()
	serveWebSocketUpgrade(rr, r, webSocketUpgradeCfg{maxMessageBytes: 1024})
	assertStreamRefused(t, rr, "websocket global")
}

// The Sky.Spa /_sky/sub endpoint is a streamed text/event-stream response:
// it takes a slot before its head is committed, and gives it back at the end.
func TestServerSSEStreamCap(t *testing.T) {
	resetStreamPools()
	resetUnconfiguredProxy()
	defer resetStreamPools()
	setStreamCaps(streamServerSSE, 1, 1)
	ran := false
	resp := SkyResponse{
		ContentType: "text/event-stream",
		StreamHandler: func(_ any) any {
			return func() any {
				ran = true
				if got := openStreams(streamServerSSE); got != 1 {
					t.Errorf("open streams while streaming = %d, want 1", got)
				}
				return Ok[any, any](struct{}{})
			}
		},
	}
	rr := httptest.NewRecorder()
	serveStreamingResponse(rr, capStreamReq("203.0.113.3:1", ""), resp)
	if !ran || rr.Code != http.StatusOK {
		t.Fatalf("an admitted stream did not run (status %d)", rr.Code)
	}
	if got := openStreams(streamServerSSE); got != 0 {
		t.Fatalf("an ended stream kept its slot: %d open", got)
	}
	if _, ok := streamEnter(httptest.NewRecorder(), capStreamReq("203.0.113.1:1", ""), streamServerSSE); !ok {
		t.Fatal("first slot refused")
	}
	ran = false
	rr = httptest.NewRecorder()
	serveStreamingResponse(rr, capStreamReq("203.0.113.2:1", ""), resp)
	if ran {
		t.Fatalf("a stream over the cap ran its handler")
	}
	assertStreamRefused(t, rr, "server-sse global")
	// A plain (not event-stream) streamed response takes no slot.
	plain := resp
	plain.ContentType = "text/plain"
	plain.StreamHandler = func(_ any) any { return func() any { return Ok[any, any](struct{}{}) } }
	rr = httptest.NewRecorder()
	serveStreamingResponse(rr, capStreamReq("203.0.113.2:1", ""), plain)
	if rr.Code != http.StatusOK || strings.Contains(rr.Body.String(), "overloaded") {
		t.Fatalf("a non-event stream was capped: %d %q", rr.Code, rr.Body.String())
	}
}
