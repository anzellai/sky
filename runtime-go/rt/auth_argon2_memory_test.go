//go:build !js

package rt

// #558: a burst of Std.Auth password hashes must not grow the Go heap (each
// default hash needs 19 MiB, and on the heap that memory set the next GC
// goal, so a burst left the RSS at hundreds of MB). The hashes run in memory
// outside the heap, at most one default hash per CPU at once, and that
// memory goes back to the OS when hashing stops.

import (
	"runtime"
	"sync"
	"testing"
	"time"
)

func TestArgon2BurstDoesNotGrowTheGoHeap(t *testing.T) {
	prevIdle := argon2IdleRelease
	argon2IdleRelease = 200 * time.Millisecond
	t.Cleanup(func() { argon2IdleRelease = prevIdle })

	runtime.GC()
	var before runtime.MemStats
	runtime.ReadMemStats(&before)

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

	var after runtime.MemStats
	runtime.ReadMemStats(&after)
	// The heap may grow by small allocations; one default hash's memory
	// (19 MiB) on the heap is already more than this.
	const slackBytes = 16 << 20
	if grew := int64(after.HeapSys) - int64(before.HeapSys); grew > slackBytes {
		t.Fatalf("%d hashes grew the Go heap by %d MiB (HeapSys); Argon2id memory must stay off the heap",
			hashes, grew>>20)
	}
	if grew := int64(after.TotalAlloc) - int64(before.TotalAlloc); grew > slackBytes {
		t.Fatalf("%d hashes allocated %d MiB on the Go heap; Argon2id memory must stay off the heap",
			hashes, grew>>20)
	}

	// As the burst's hashes finish, their regions go back at once: one waits
	// for the next hash.
	if n, _ := argon2Mem.stats(); n > argon2FreeKeep {
		t.Fatalf("after the burst %d regions are still mapped, want at most %d", n, argon2FreeKeep)
	}
	// The last one goes back to the OS once hashing stops.
	deadline := time.Now().Add(5 * time.Second)
	for {
		n, b := argon2Mem.stats()
		if n == 0 && b == 0 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("after the burst %d regions (%d MiB) are still mapped", n, b>>20)
		}
		time.Sleep(20 * time.Millisecond)
	}
}

// The off-heap key is the same key: a hash made now verifies, and a stored
// hash from x/crypto's IDKey (any earlier Sky) still verifies.
func TestArgon2OffHeapKeyVerifies(t *testing.T) {
	h, err := argon2Hash("correct horse battery", argon2Defaults)
	if err != nil {
		t.Fatal(err)
	}
	if ok, _ := verifyPasswordHash("correct horse battery", h); !ok {
		t.Fatal("a fresh hash must verify")
	}
	if ok, _ := verifyPasswordHash("wrong horse battery", h); ok {
		t.Fatal("a wrong password must not verify")
	}
	// Made by v0.35.5 (x/crypto argon2.IDKey) for this password.
	const old = "$argon2id$v=19$m=19456,t=2,p=1$MDEyMzQ1Njc4OWFiY2RlZg$69I7qCjDTsQwhQqFvpQJiqEI0lGQvxC84fXE0Ktxca4"
	if ok, _ := verifyPasswordHash("correct horse battery", old); !ok {
		t.Fatal("a hash x/crypto made must still verify")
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
