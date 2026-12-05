package rt

// rate_keys.go — the bounded per-key state every rate limiter keeps (v0.32.6).
//
// A limiter keyed by client address used to keep a plain map that only grew:
// a client that sends each request from a new address (an IPv6 /64 holds 2^64
// of them, and before v0.32.6 a forged X-Forwarded-For was enough) added one
// entry per request until the process ran out of memory. boundedKeys keeps at
// most `max` keys, drops the least recently used one past that, and sweeps
// keys idle for longer than `idle` (whose state has decayed back to "fresh",
// so dropping one changes no answer).

import (
	"container/list"
	"sync"
	"time"
)

// rateLimitMaxKeys is the default bound of one limiter's keys.
const rateLimitMaxKeys = 100_000

type boundedEntry[V any] struct {
	key  string
	last time.Time
	v    V
}

// boundedKeys is an LRU map of per-key state with an idle sweep. Safe for
// concurrent use.
type boundedKeys[V any] struct {
	mu   sync.Mutex
	max  int
	idle time.Duration
	ll   *list.List // front = most recent
	m    map[string]*list.Element
}

func newBoundedKeys[V any](max int, idle time.Duration) *boundedKeys[V] {
	if max < 1 {
		max = rateLimitMaxKeys
	}
	return &boundedKeys[V]{max: max, idle: idle, ll: list.New(), m: map[string]*list.Element{}}
}

// with runs f on key's state (fresh is true for a new or swept key) under the
// lock and returns its answer. The key becomes the most recent.
func (b *boundedKeys[V]) with(key string, now time.Time, f func(v *V, fresh bool) bool) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.sweepLocked(now)
	if el, ok := b.m[key]; ok {
		e := el.Value.(*boundedEntry[V])
		e.last = now
		b.ll.MoveToFront(el)
		return f(&e.v, false)
	}
	e := &boundedEntry[V]{key: key, last: now}
	b.m[key] = b.ll.PushFront(e)
	for b.ll.Len() > b.max {
		old := b.ll.Back()
		b.ll.Remove(old)
		delete(b.m, old.Value.(*boundedEntry[V]).key)
	}
	return f(&e.v, true)
}

// sweepLocked drops the keys idle for longer than b.idle. The list is in
// recency order, so it stops at the first key that is still active.
func (b *boundedKeys[V]) sweepLocked(now time.Time) {
	if b.idle <= 0 {
		return
	}
	cut := now.Add(-b.idle)
	for {
		old := b.ll.Back()
		if old == nil {
			return
		}
		e := old.Value.(*boundedEntry[V])
		if !e.last.Before(cut) {
			return
		}
		b.ll.Remove(old)
		delete(b.m, e.key)
	}
}

// len is the number of keys held.
func (b *boundedKeys[V]) len() int {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.ll.Len()
}

// reset drops every key.
func (b *boundedKeys[V]) reset() {
	b.mu.Lock()
	b.ll.Init()
	b.m = map[string]*list.Element{}
	b.mu.Unlock()
}
