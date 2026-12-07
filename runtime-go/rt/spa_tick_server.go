//go:build !js

// spa_tick_server.go — the server half of Sky.Spa ticks (v0.33.0 P3,
// docs/skyspa/auto-split.md §30).
//
// A server Msg that only a `Sub.every` / `Sub.everyWithTime` tick builds
// reaches the server once per interval from an honest page. Two checks keep a
// client from abusing it:
//
//   - Spacing. Spa_trustTick refuses such a Msg from one page sooner than the
//     spacing the build derived (half the smallest literal interval, or a
//     50 ms floor) after the last one it accepted: 429 with Retry-After. A
//     retry of the accepted request (the same `?rid=`) passes. The page is
//     named by its page token's page id, else its RPC key, else the client
//     address: the key only spaces requests, it grants nothing.
//   - The clock. A Msg argument that holds the tick time as is
//     (`Sub.everyWithTime 1000 Tick`) is replaced, in the generated backend,
//     by Spa_trustClock: the server's own clock, never the client's.
//
// The spacing state is in memory, per process, bounded: two generations of
// at most spaTickKeysMax keys each, the older dropped when the newer fills
// or after spaTickGeneration.

package rt

import (
	"encoding/base64"
	"strconv"
	"sync"
	"sync/atomic"
	"time"
)

const (
	// spaTickKeysMax bounds the keys of one generation of spacing state.
	spaTickKeysMax = 16384
	// spaTickGeneration is how long a generation lives.
	spaTickGeneration = time.Minute
)

type spaTickSeen struct {
	at  time.Time
	rid string
}

type spaTickLimiter struct {
	mu        sync.Mutex
	cur, prev map[string]spaTickSeen
	started   time.Time
}

var spaTicks = &spaTickLimiter{cur: map[string]spaTickSeen{}, prev: map[string]spaTickSeen{}}

// spaTickRefusedCount counts ticks refused for their spacing (tests).
var spaTickRefusedCount atomic.Int64

// allow records a tick of key at now and says whether it is spaced enough.
// wait is how long the caller should wait when it is not.
func (l *spaTickLimiter) allow(key, rid string, spacing time.Duration, now time.Time) (ok bool, wait time.Duration) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if now.Sub(l.started) >= spaTickGeneration || len(l.cur) >= spaTickKeysMax {
		l.prev, l.cur, l.started = l.cur, make(map[string]spaTickSeen, len(l.cur)/2), now
	}
	last, seen := l.cur[key]
	if !seen {
		last, seen = l.prev[key]
	}
	if seen && rid != "" && rid == last.rid {
		return true, 0 // a retry of the accepted request
	}
	if seen && now.Sub(last.at) < spacing && !now.Before(last.at) {
		return false, spacing - now.Sub(last.at)
	}
	l.cur[key] = spaTickSeen{at: now, rid: rid}
	return true, 0
}

// spaTickPageKey names the page a request comes from, for spacing only.
func spaTickPageKey(r SkyRequest) string {
	if tok := spaHeader(r, spaPageHeader); tok != "" {
		if b, err := base64.RawURLEncoding.DecodeString(tok); err == nil && len(b) >= 16 {
			return "p:" + hexLower(b[:16])
		}
	}
	if k := spaHeader(r, spaRpcKeyHeader); spaRpcKeyValid(k) {
		return "k:" + k
	}
	return "a:" + rateLimitKeyOfSky(r)
}

// Spa_trustTick — `Spa_trustTick : Request -> String -> Int -> Result
// Response ()`. Ok when the tick Msg `ctor` from this page is at least
// `spacingMs` after the last one accepted; else 429 with Retry-After and no
// values, logged as `spa.tick` (rate-limited like the other bounds).
func Spa_trustTick(req, ctor, spacingMs any) any {
	StackGuard()
	r, ok := asSkyRequest(req)
	if !ok {
		return Ok[any, any](struct{}{})
	}
	return spaTrustTickAt(r, AsString(ctor), time.Duration(AsInt(spacingMs))*time.Millisecond, time.Now())
}

func spaTrustTickAt(r SkyRequest, ctor string, spacing time.Duration, now time.Time) any {
	if spacing <= 0 {
		return Ok[any, any](struct{}{})
	}
	key := ctor + "\x00" + spaTickPageKey(r)
	ok, wait := spaTicks.allow(key, spaRequestRid(r), spacing, now)
	if ok {
		return Ok[any, any](struct{}{})
	}
	spaTickRefusedCount.Add(1)
	spaCapNote(r.Path, "tick-spacing", now)
	secs := int((wait + time.Second - 1) / time.Second)
	if secs < 1 {
		secs = 1
	}
	resp := spaRefusal(429, "spa_tick", "this tick came too soon", false).(SkyResponse)
	return Err[any, any](withResponseHeader(resp, "Retry-After", strconv.Itoa(secs)))
}

// Spa_trustClock — `Spa_trustClock : () -> Int`. The server's clock, unix
// milliseconds: the time a tick Msg carries on the server (the test clock
// under `sky test`, as Time.now).
func Spa_trustClock(_ any) any {
	if testClockActive() {
		return int(testNowMillis())
	}
	return int(time.Now().UnixMilli())
}
