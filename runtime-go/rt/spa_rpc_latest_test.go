//go:build !js

package rt

// App.withLatestRpc (#561, v0.35.8): a newer server RPC of the same Msg from
// the same page cancels the older one. The older call's database statement
// stops, it answers 409 with X-Sky-Rpc-Superseded, and the default (a Msg not
// in the list) runs every call to the end.

import (
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

// slowQuery runs for many seconds on SQLite unless it is cancelled.
const slowQuery = `WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 4000000000) SELECT count(*) FROM c`

func latestServer(t *testing.T, db *SkyDb, started chan<- string) http.Handler {
	t.Helper()
	resetCsrf(t)
	handler := func(req SkyRequest) any {
		return func() any {
			started <- req.Body
			if req.Body == "slow" {
				r := anyTaskInvoke(Db_query(db, slowQuery, []any{}))
				if r.Tag == 0 {
					return SkyResponse{Status: 200, Body: "finished", ContentType: "text/plain"}
				}
				return SkyResponse{Status: 500, Body: "stopped: " + extractErrMsg(r), ContentType: "text/plain"}
			}
			return SkyResponse{Status: 200, Body: "fast", ContentType: "text/plain"}
		}
	}
	mux, _ := serverRouteMux([]any{Server_rpc("POST /_rpc/Search", handler)})
	return CSRFMiddleware(mux)
}

func latestPost(h http.Handler, body string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, "http://app.example/_rpc/Search?rid=p-"+body, strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Sec-Fetch-Site", "same-origin")
	req.Header.Set("Origin", "http://app.example")
	req.Header.Set(spaRpcKeyHeader, strings.Repeat("ab", 16))
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func latestSetup(t *testing.T, names ...string) *SkyDb {
	t.Helper()
	saved := AppSecurityConfig()
	t.Cleanup(func() { setAppSecurity(saved) })
	setAppSecurity(AppSecurity{LatestRpc: names})
	return unwrapDbConnect(t, filepath.Join(t.TempDir(), "latest.db"))
}

func TestLatestRpcSupersededCallStopsItsQuery(t *testing.T) {
	db := latestSetup(t, "Search")
	started := make(chan string, 4)
	h := latestServer(t, db, started)

	var old *httptest.ResponseRecorder
	var wg sync.WaitGroup
	wg.Add(1)
	t0 := time.Now()
	go func() { defer wg.Done(); old = latestPost(h, "slow") }()
	<-started
	time.Sleep(100 * time.Millisecond) // the query is running
	fresh := latestPost(h, "fast")
	<-started
	wg.Wait()
	if took := time.Since(t0); took > 5*time.Second {
		t.Fatalf("the superseded query ran on for %v", took)
	}
	if fresh.Code != 200 || fresh.Body.String() != "fast" {
		t.Fatalf("the newer call: %d %q", fresh.Code, fresh.Body.String())
	}
	if old.Code != http.StatusConflict || old.Header().Get(spaSupersededHeader) != "1" || old.Body.Len() != 0 {
		t.Fatalf("the superseded call: %d %v %q, want 409 with %s and no body", old.Code, old.Header(), old.Body.String(), spaSupersededHeader)
	}
}

func TestLatestRpcDefaultRunsEveryCallToTheEnd(t *testing.T) {
	db := latestSetup(t) // no Msg listed
	started := make(chan string, 4)
	h := latestServer(t, db, started)
	if c := spaLatestBegin(httptest.NewRequest(http.MethodPost, "/_rpc/Search", nil), "/_rpc/Search"); c != nil {
		t.Fatal("a Msg not in the list was registered as latest-wins")
	}
	// Two fast calls both answer normally.
	for _, b := range []string{"fast", "fast"} {
		if rec := latestPost(h, b); rec.Code != 200 {
			t.Fatalf("default call: %d", rec.Code)
		}
		<-started
	}
}

// A call made after its RPC was superseded is refused before it is sent.
func TestLatestRpcRefusesOutboundAfterSupersede(t *testing.T) {
	latestSetup(t, "Search")
	req := httptest.NewRequest(http.MethodPost, "/_rpc/Search", nil)
	req.Header.Set(spaRpcKeyHeader, strings.Repeat("cd", 16))
	c := spaLatestBegin(req, "/_rpc/Search")
	if c == nil {
		t.Fatal("not registered")
	}
	defer c.end()
	restore := c.enter()
	defer restore()
	if r := httpDeadlineRefusal("Http.request", 0); r != nil {
		t.Fatalf("refused before supersede: %v", r)
	}
	n := spaLatestBegin(req, "/_rpc/Search")
	defer n.end()
	r, ok := httpDeadlineRefusal("Http.request", 0).(SkyResult[any, any])
	if !ok || r.Tag == 0 {
		t.Fatalf("an outbound call after supersede was not refused: %v", r)
	}
	if f, _ := DomainOf(r.ErrValue); f.Domain != "rpc" || f.Code != spaRpcCodeSuperseded {
		t.Fatalf("want rpc / Superseded, got %+v", f)
	}
	ctx, cancel := httpOutboundContext()
	defer cancel()
	if ctx.Err() == nil {
		t.Fatal("the outbound context of a superseded call is not cancelled")
	}
	// Another page is a separate call.
	other := httptest.NewRequest(http.MethodPost, "/_rpc/Search", nil)
	other.Header.Set(spaRpcKeyHeader, strings.Repeat("ef", 16))
	o := spaLatestBegin(other, "/_rpc/Search")
	defer o.end()
	if n.superseded.Load() {
		t.Fatal("a call from another page superseded this one")
	}
}

func TestLatestRpcBuilderValidatesNames(t *testing.T) {
	s, err := parseAppSecurity([]securityPair{{"latestRpc", "Search\nFilterChanged"}})
	if err != nil || len(s.LatestRpc) != 2 {
		t.Fatalf("parse: %v %+v", err, s.LatestRpc)
	}
	if _, err := parseAppSecurity([]securityPair{{"latestRpc", "search box"}}); err == nil || !strings.Contains(err.Error(), "withLatestRpc") {
		t.Fatalf("a bad name: %v", err)
	}
}

func latestReq(rid, page string) *http.Request {
	r := httptest.NewRequest(http.MethodPost, "/_rpc/Search?rid="+rid, nil)
	r.Header.Set(spaRpcKeyHeader, page)
	return r
}

// A call the client issued before the running one (it arrived late) does not
// cancel the newer one: it is superseded from the start. A re-send of the
// running call (the same request id) supersedes nothing.
func TestLatestRpcOrdersByIssueNotArrival(t *testing.T) {
	latestSetup(t, "Search")
	page := strings.Repeat("12", 16)
	newer := spaLatestBegin(latestReq("n-5", page), "/_rpc/Search")
	defer newer.end()
	older := spaLatestBegin(latestReq("n-4", page), "/_rpc/Search")
	if older == nil || !older.superseded.Load() || older.ctx.Err() == nil {
		t.Fatalf("a late older call was not superseded from the start: %+v", older)
	}
	older.end()
	if newer.superseded.Load() {
		t.Fatal("a late older call cancelled the newer one")
	}
	if retry := spaLatestBegin(latestReq("n-5", page), "/_rpc/Search"); retry != nil || newer.superseded.Load() {
		t.Fatal("a re-send of the running call superseded it")
	}
	// A new page load (another nonce) is newer by arrival.
	reload := spaLatestBegin(latestReq("m-1", page), "/_rpc/Search")
	defer reload.end()
	if !newer.superseded.Load() {
		t.Fatal("a call after a reload did not supersede the running one")
	}
}

// The superseded answer keeps the security headers and a Set-Cookie.
func TestLatestRpcSupersededAnswerKeepsSecurityHeaders(t *testing.T) {
	latestSetup(t, "Search")
	c := spaLatestBegin(latestReq("h-1", strings.Repeat("34", 16)), "/_rpc/Search")
	defer c.end()
	c.superseded.Store(true)
	rec := httptest.NewRecorder()
	w := c.writer(rec)
	w.Header().Set("Content-Security-Policy", "default-src 'self'")
	w.Header().Set("Set-Cookie", "a=b")
	w.Header().Set("Content-Type", "application/json")
	w.Write([]byte(`{"x":1}`))
	if rec.Code != http.StatusConflict || rec.Header().Get("Content-Security-Policy") == "" || rec.Header().Get("Set-Cookie") == "" || rec.Header().Get("Content-Type") != "" || rec.Body.Len() != 0 {
		t.Fatalf("superseded answer: %d %v %q", rec.Code, rec.Header(), rec.Body.String())
	}
}

// A Task.spawn the arm starts outlives the call: a newer call does not stop it.
func TestLatestRpcSpawnOutlivesTheCall(t *testing.T) {
	latestSetup(t, "Search")
	c := spaLatestBegin(latestReq("s-1", strings.Repeat("56", 16)), "/_rpc/Search")
	defer c.end()
	restore := c.enter()
	defer restore()
	done := make(chan bool, 1)
	release := make(chan struct{})
	task := func() any {
		<-release
		done <- spaSupersedeContext() == nil
		return Ok[any, any](struct{}{})
	}
	_ = anyTaskInvoke(Task_spawn(task))
	c.superseded.Store(true)
	c.cancel()
	close(release)
	if !<-done {
		t.Fatal("the spawned task still carries the latest-wins context")
	}
}

func TestSesRegionIsARegionName(t *testing.T) {
	for _, r := range []string{"eu-west-2", "us-east-1"} {
		if !sesRegionValid(r) {
			t.Fatalf("%q refused", r)
		}
	}
	for _, r := range []string{"x.evil.example/", "eu-west-2.attacker", "", "EU", "a/b", strings.Repeat("a", 40)} {
		if sesRegionValid(r) {
			t.Fatalf("%q accepted", r)
		}
	}
}
