//go:build !js

package rt

// Gates for the server half of Sky.Spa ticks (spa_tick_server.go): a tick
// Msg from one page sooner than its spacing is refused (429, Retry-After, no
// values); a retry of the accepted request passes; two pages do not limit
// each other; the state is bounded; the clock is the server's.

import (
	"net/http"
	"strings"
	"testing"
	"time"
)

func tickReq(page, rid string) SkyRequest {
	return SkyRequest{Path: "/_rpc/Poll", Query: map[string]any{"rid": rid},
		Headers: map[string]any{spaRpcKeyHeader: page}}
}

func TestSpaTick_SpacingPerPage(t *testing.T) {
	spaTicks = &spaTickLimiter{cur: map[string]spaTickSeen{}, prev: map[string]spaTickSeen{}}
	now := time.Now()
	a := strings.Repeat("a", 32)
	b := strings.Repeat("b", 32)
	ok := func(r any) bool { return r.(SkyResult[any, any]).Tag == 0 }
	if !ok(spaTrustTickAt(tickReq(a, "a-1"), "Poll", 500*time.Millisecond, now)) {
		t.Fatal("the first tick passes")
	}
	before := spaTickRefusedCount.Load()
	res := spaTrustTickAt(tickReq(a, "a-2"), "Poll", 500*time.Millisecond, now.Add(100*time.Millisecond)).(SkyResult[any, any])
	if res.Tag == 0 {
		t.Fatal("a tick sooner than the spacing must be refused")
	}
	resp := res.ErrValue.(SkyResponse)
	if resp.Status != http.StatusTooManyRequests || canonicalHeaders(resp.Headers)["Retry-After"] == "" ||
		!strings.Contains(resp.Body, "spa_tick") {
		t.Fatalf("429 with Retry-After: %d %v %s", resp.Status, resp.Headers, resp.Body)
	}
	if spaTickRefusedCount.Load() != before+1 {
		t.Fatal("the refusal must be counted")
	}
	if !ok(spaTrustTickAt(tickReq(a, "a-1"), "Poll", 500*time.Millisecond, now.Add(150*time.Millisecond))) {
		t.Fatal("a retry of the accepted request passes")
	}
	if !ok(spaTrustTickAt(tickReq(b, "b-1"), "Poll", 500*time.Millisecond, now.Add(100*time.Millisecond))) {
		t.Fatal("another page is not limited by the first")
	}
	if !ok(spaTrustTickAt(tickReq(a, "a-3"), "Other", 500*time.Millisecond, now.Add(100*time.Millisecond))) {
		t.Fatal("another tick Msg is limited on its own")
	}
	if !ok(spaTrustTickAt(tickReq(a, "a-4"), "Poll", 500*time.Millisecond, now.Add(600*time.Millisecond))) {
		t.Fatal("a tick after the spacing passes")
	}
}

func TestSpaTick_StateIsBounded(t *testing.T) {
	spaTicks = &spaTickLimiter{cur: map[string]spaTickSeen{}, prev: map[string]spaTickSeen{}}
	now := time.Now()
	for i := 0; i < 3*spaTickKeysMax; i++ {
		spaTrustTickAt(tickReq("", ""), "Poll"+jsonInt(i), time.Second, now)
	}
	spaTicks.mu.Lock()
	n := len(spaTicks.cur) + len(spaTicks.prev)
	spaTicks.mu.Unlock()
	if n > 2*spaTickKeysMax {
		t.Fatalf("the tick state is bounded: %d", n)
	}
}

func TestSpaTick_ClockIsTheServers(t *testing.T) {
	before := time.Now().UnixMilli()
	got := Spa_trustClock(struct{}{}).(int)
	if int64(got) < before || int64(got) > time.Now().UnixMilli() {
		t.Fatalf("the clock must be the server's: %d", got)
	}
}
