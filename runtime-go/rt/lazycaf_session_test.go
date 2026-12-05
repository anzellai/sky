package rt

import (
	"context"
	"sync"
	"testing"
	"time"
)

// A CAF first forced inside a Sky.Live session must not belong to it: its
// computation sees no session stamp, and the caller's stamp is restored after.
func TestLazyCaf_ComputesOutsideTheForcingSession(t *testing.T) {
	sess := &liveSession{}
	setGoroutineLiveSession(sess)
	defer clearGoroutineLiveSession()

	var cell LazyCaf[bool]
	sawSession := cell.Get(func() bool { return currentLiveSession() != nil })
	if sawSession {
		t.Fatal("the CAF computation ran with the forcing session's stamp; a handle it opens would be owned by that session")
	}
	if currentLiveSession() != sess {
		t.Fatal("the caller's session stamp must be restored after the CAF is forced")
	}
}

// Outside any session nothing changes.
func TestLazyCaf_NoSessionIsUnchanged(t *testing.T) {
	clearGoroutineLiveSession()
	var cell LazyCaf[int]
	calls := 0
	for i := 0; i < 3; i++ {
		if v := cell.Get(func() int { calls++; return 7 }); v != 7 {
			t.Fatalf("got %d", v)
		}
	}
	if calls != 1 || currentLiveSession() != nil {
		t.Fatalf("computed %d times, stamp %v", calls, currentLiveSession())
	}
}

// A CAF whose computation panics is not cached: the panic reaches the caller,
// the cell stays unset, and the next use runs the computation again (v0.33.0
// P6). Before, sync.Once marked the cell done on the panic, so every later
// use returned the zero value, a silent wrong answer.
func TestLazyCaf_PanicLeavesTheCellUnsetAndRetries(t *testing.T) {
	var cell LazyCaf[int]
	calls := 0
	compute := func() int {
		calls++
		if calls == 1 {
			panic("first try fails")
		}
		return 42
	}
	func() {
		defer func() {
			if r := recover(); r == nil {
				t.Fatal("the computation's panic must reach the caller")
			}
		}()
		cell.Get(compute)
	}()
	if v := cell.Get(compute); v != 42 {
		t.Fatalf("the second use must compute again, got %d", v)
	}
	if v := cell.Get(compute); v != 42 || calls != 2 {
		t.Fatalf("a computed cell is cached: got %d after %d calls", v, calls)
	}
}

// Concurrent first uses compute once (run under -race).
func TestLazyCaf_ConcurrentFirstUseComputesOnce(t *testing.T) {
	var cell LazyCaf[int]
	var mu sync.Mutex
	calls := 0
	var wg sync.WaitGroup
	for i := 0; i < 32; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if v := cell.Get(func() int { mu.Lock(); calls++; mu.Unlock(); return 9 }); v != 9 {
				t.Errorf("got %d", v)
			}
		}()
	}
	wg.Wait()
	if calls != 1 {
		t.Fatalf("computed %d times", calls)
	}
}

// A CAF first forced under a request's expired Sky deadline (Task.timeout)
// and trace is computed outside them: a `db = Task.run (Db.connect ())` must
// not fail for the whole process because the first request that used it had
// no time left, and the value must not carry that request's trace.
func TestLazyCaf_ComputesOutsideTheRequestDeadlineAndTrace(t *testing.T) {
	ctx, cancel := withSkyDeadline(WithRequestID(context.Background(), "req-1"), time.Nanosecond)
	defer cancel()
	time.Sleep(time.Millisecond)
	SetGoroutineTraceContext(ctx)
	defer ClearGoroutineTraceContext()
	if _, ok := currentSkyDeadline(); !ok {
		t.Fatal("setup: the caller has a deadline")
	}

	var cell LazyCaf[string]
	got := cell.Get(func() string {
		if _, ok := currentSkyDeadline(); ok {
			return "saw the caller's deadline"
		}
		if CurrentRequestID() != "" {
			return "saw the caller's request id"
		}
		return "clean"
	})
	if got != "clean" {
		t.Fatal(got)
	}
	if _, ok := currentSkyDeadline(); !ok || CurrentRequestID() != "req-1" {
		t.Fatal("the caller's deadline and trace must be restored after the CAF is forced")
	}
}
