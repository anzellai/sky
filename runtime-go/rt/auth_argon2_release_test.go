//go:build !js

package rt

// #558: a burst of Std.Auth password hashes (19 MiB each, on the Go heap)
// must not leave the process at the burst's peak. When the last hash
// finishes and none follows, the runtime collects and returns the memory to
// the OS. At most one default hash per CPU runs at once.

import (
	"runtime"
	"sync"
	"testing"
	"time"
)

func TestArgon2BurstGivesItsMemoryBack(t *testing.T) {
	prevSettle, prevEvery := argon2SettleDelay, argon2ReleaseEvery
	argon2SettleDelay, argon2ReleaseEvery = 50*time.Millisecond, 0
	t.Cleanup(func() { argon2SettleDelay, argon2ReleaseEvery = prevSettle, prevEvery })

	runtime.GC()
	var before runtime.MemStats
	runtime.ReadMemStats(&before)
	argon2ReleaseMu.Lock()
	releases := argon2Releases
	argon2ReleaseMu.Unlock()

	const hashes = 12
	var wg sync.WaitGroup
	for i := 0; i < hashes; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if _, err := argon2Hash("correct horse battery", argon2Defaults); err != nil {
				t.Error(err)
			}
		}()
	}
	wg.Wait()

	// The heap the burst grew must go back to the OS once it is over: the
	// retained heap (in use or idle but not released) ends within 24 MiB of
	// where it started. Without the release a 12-hash burst kept over 200 MiB.
	const slack = 24 << 20
	deadline := time.Now().Add(5 * time.Second)
	for {
		var ms runtime.MemStats
		runtime.ReadMemStats(&ms)
		held := int64(ms.HeapSys - ms.HeapReleased)
		base := int64(before.HeapSys - before.HeapReleased)
		if held-base <= slack {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("after a %d-hash burst the heap still holds %d MiB more than before (slack %d MiB)",
				hashes, (held-base)>>20, slack>>20)
		}
		time.Sleep(20 * time.Millisecond)
	}
	argon2ReleaseMu.Lock()
	got := argon2Releases - releases
	argon2ReleaseMu.Unlock()
	if got < 1 {
		t.Fatal("the end of the burst must run one release")
	}
}

// A hash that starts within the settle delay cancels the release, so a
// steady stream of sign-ins never pays for a GC.
func TestArgon2ReleaseWaitsForTheBurstToEnd(t *testing.T) {
	prevSettle, prevEvery, prevFn := argon2SettleDelay, argon2ReleaseEvery, argon2ReleaseFn
	argon2SettleDelay, argon2ReleaseEvery = 200*time.Millisecond, 0
	calls := make(chan struct{}, 8)
	argon2ReleaseFn = func() { calls <- struct{}{} }
	t.Cleanup(func() { argon2SettleDelay, argon2ReleaseEvery, argon2ReleaseFn = prevSettle, prevEvery, prevFn })

	g := &kibGate{capacity: 4}
	g.release(g.acquire(1)) // empties: a release is armed
	held := g.acquire(1)    // a new hash starts before it fires
	time.Sleep(300 * time.Millisecond)
	select {
	case <-calls:
		t.Fatal("a release ran while a hash was running")
	default:
	}
	g.release(held)
	select {
	case <-calls:
	case <-time.After(2 * time.Second):
		t.Fatal("the release must run once the gate stays empty")
	}
}

// No more default hashes at once than CPUs, within the 128 MiB budget.
func TestArgon2GateCapacityFollowsCPUs(t *testing.T) {
	for _, c := range []struct{ procs, want int }{
		{1, argon2DefaultMemoryKiB},
		{2, 2 * argon2DefaultMemoryKiB},
		{4, 4 * argon2DefaultMemoryKiB},
		{64, argon2MemoryBudgetKiB},
		{0, argon2DefaultMemoryKiB},
	} {
		if got := argon2GateCapacityKiB(c.procs); got != c.want {
			t.Fatalf("procs %d: capacity %d KiB, want %d", c.procs, got, c.want)
		}
	}
}
