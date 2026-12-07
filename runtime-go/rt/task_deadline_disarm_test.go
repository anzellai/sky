//go:build !js

package rt

import (
	"context"
	"testing"
	"time"
)

// When the Sky deadline fires as an open finishes, time.AfterFunc's Stop can
// return false before the callback has cancelled the request (it runs in its
// own goroutine). disarm must then cancel at once, so the caller's
// `ctx.Err() != nil` check after disarm sees the deadline and fails the open.
// Without it, the open returns Ok and the late callback cuts the stream
// (Http.Stream.open, Std.Ai stream opens).
func TestCancelAtDeadline_FiredTimerCancelsBeforeDisarmReturns(t *testing.T) {
	dctx, dcancel := withSkyDeadline(context.Background(), time.Hour)
	defer dcancel()
	SetGoroutineTraceContext(dctx)
	defer ClearGoroutineTraceContext()

	prev := deadlineAfterFunc
	deadlineAfterFunc = func(d time.Duration, f func()) streamTimer {
		go func() { time.Sleep(50 * time.Millisecond); f() }()
		return pendingStreamTimer{}
	}
	t.Cleanup(func() { deadlineAfterFunc = prev })

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	disarm := skyCancelAtDeadline(cancel)
	disarm()
	if ctx.Err() == nil {
		t.Fatal("the deadline timer fired (Stop returned false), but the request was not cancelled when disarm returned: the open would return Ok and the late callback would cut it")
	}
}
