//go:build !js

package rt

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

// The first-header wait of Http.Stream.open is the request's own `timeout`
// (Http.withTimeout; 30000 in Http.defaultRequest), per request (v0.33.0).
// SKY_HTTP_STREAM_HEADER_TIMEOUT may only shorten it. Before, only the env
// set it, on the shared Transport, so a cold local model that answers after
// 30 s could not be reached. Durations here are scaled down: the server
// waits `delay` before its headers, then streams three chunks 150 ms apart.
// Each case keeps a wide margin (several hundred ms or more) between the
// bound and the server's delay, so a loaded runner cannot flip its verdict.
func streamAfter(t *testing.T, delay time.Duration) *httptest.Server {
	t.Helper()
	return streamAfterGap(t, delay, 150*time.Millisecond)
}

func streamAfterGap(t *testing.T, delay, gap time.Duration) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		select {
		case <-time.After(delay):
		case <-r.Context().Done():
			return
		}
		w.WriteHeader(http.StatusOK)
		f := w.(http.Flusher)
		f.Flush()
		for _, c := range []string{"one", "two", "three"} {
			_, _ = fmt.Fprint(w, c)
			f.Flush()
			time.Sleep(gap)
		}
	}))
	t.Cleanup(srv.Close)
	return srv
}

// openAndRead opens a stream with the given request timeout (ms; -1 leaves
// the field out) and reads it to the end.
func openAndRead(t *testing.T, url string, timeoutMs int) (string, bool) {
	t.Helper()
	req := map[string]any{"method": "GET", "url": url, "body": "", "headers": []any{}}
	if timeoutMs >= 0 {
		req["timeout"] = timeoutMs
	}
	var got string
	ok := false
	sess := &liveSession{sid: "hdr-timeout-" + t.Name(), done: make(chan struct{})}
	runWithLiveSession(sess, func() {
		res := anyTaskInvoke(HttpStream_open(req))
		if res.Tag != 0 {
			return
		}
		ok = true
		var mu sync.Mutex
		var b strings.Builder
		fe := anyTaskInvoke(HttpStream_forEachChunk(asInt64(res.OkValue), func(c any) any {
			mu.Lock()
			b.WriteString(fmt.Sprintf("%v", c))
			mu.Unlock()
			return func() any { return Ok[any, any](skyUnit()) }
		}))
		if fe.Tag != 0 {
			t.Errorf("forEachChunk: %+v", fe)
		}
		got = b.String()
	})
	return got, ok
}

func TestStreamHeaderTimeout_PerRequest(t *testing.T) {
	t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", "")
	// Code 1500 ms, headers after 100 ms: the open succeeds, and the body
	// keeps streaming for 2400 ms after the headers (past the 1500 ms mark
	// of the open): the bound covers the headers only.
	if body, ok := openAndRead(t, streamAfterGap(t, 100*time.Millisecond, 800*time.Millisecond).URL, 1500); !ok || body != "onetwothree" {
		t.Errorf("withTimeout 1500 ms, headers at 100 ms: open %v body %q, want the whole body", ok, body)
	}
	// The default: a request without a timeout waits streamHeaderTimeout.
	prev := streamHeaderTimeout
	streamHeaderTimeout = 200 * time.Millisecond
	t.Cleanup(func() { streamHeaderTimeout = prev })
	if _, ok := openAndRead(t, streamAfter(t, 3*time.Second).URL, -1); ok {
		t.Error("the default first-header wait must time the open out")
	}
	// The env shortens the code value.
	t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", "100ms")
	if _, ok := openAndRead(t, streamAfter(t, 1500*time.Millisecond).URL, 5000); ok {
		t.Error("SKY_HTTP_STREAM_HEADER_TIMEOUT=100ms must shorten withTimeout 5000")
	}
	// An env value longer than the code is refused: the code's 300 ms holds.
	t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", "5s")
	if _, ok := openAndRead(t, streamAfter(t, 3*time.Second).URL, 300); ok {
		t.Error("SKY_HTTP_STREAM_HEADER_TIMEOUT=5s must not lengthen withTimeout 300")
	}
	// withTimeout 0 is no first-header bound, as for Http.request; the env
	// may still set one.
	t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", "")
	if body, ok := openAndRead(t, streamAfter(t, 400*time.Millisecond).URL, 0); !ok || body != "onetwothree" {
		t.Errorf("withTimeout 0: open %v body %q, want no bound", ok, body)
	}
	t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", "100ms")
	if _, ok := openAndRead(t, streamAfter(t, 3*time.Second).URL, 0); ok {
		t.Error("withTimeout 0 with SKY_HTTP_STREAM_HEADER_TIMEOUT=100ms must time out")
	}
}

// A header timer that fires as the headers arrive must not cut a stream the
// open already returned as Ok. time.AfterFunc runs its callback in its own
// goroutine, so Stop can return false before the callback has cancelled the
// request. The fake timer below reproduces that window every time: Stop
// returns false and the callback runs 50 ms later. The open must report the
// timeout, never Ok followed by a read the late callback cancels.
type pendingStreamTimer struct{}

func (pendingStreamTimer) Stop() bool { return false }

func TestStreamHeaderTimeout_FiredTimerFailsTheOpen(t *testing.T) {
	t.Setenv("SKY_HTTP_STREAM_HEADER_TIMEOUT", "")
	prev := streamHeaderAfterFunc
	streamHeaderAfterFunc = func(d time.Duration, f func()) streamTimer {
		go func() { time.Sleep(50 * time.Millisecond); f() }()
		return pendingStreamTimer{}
	}
	t.Cleanup(func() { streamHeaderAfterFunc = prev })
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusOK)
		f := w.(http.Flusher)
		f.Flush()
		time.Sleep(150 * time.Millisecond)
		_, _ = fmt.Fprint(w, "abc")
	}))
	t.Cleanup(srv.Close)
	if body, ok := openAndRead(t, srv.URL, 600); ok {
		t.Fatalf("the header timer fired (Stop returned false), but the open returned Ok (body %q): the late callback cuts that stream", body)
	}
}
