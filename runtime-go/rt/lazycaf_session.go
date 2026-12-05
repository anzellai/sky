//go:build !js

package rt

import "context"

// runOutsideRequestScope runs f outside the calling request's scope: with the
// goroutine's Sky.Live session stamp and its trace context (which carries the
// Sky deadline of Task.timeout and the request id) cleared, and restores both
// afterwards, also when f panics (LazyCaf.Get: a CAF is process-owned, never
// owned by, timed by or traced as the request that first forced it).
func runOutsideRequestScope(f func()) {
	if sess := currentLiveSession(); sess != nil {
		clearGoroutineLiveSession()
		defer setGoroutineLiveSession(sess)
	}
	if v, ok := goroutineCtx.Load(currentGoroutineID()); ok && v != nil {
		ClearGoroutineTraceContext()
		if prev, ok := v.(context.Context); ok {
			defer SetGoroutineTraceContext(prev)
		}
	}
	f()
}
