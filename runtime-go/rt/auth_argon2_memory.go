//go:build !js

package rt

// auth_argon2_memory.go — the memory Std.Auth's Argon2id hashes run in
// (#558).
//
// One hash at the defaults needs 19 MiB. x/crypto's IDKey allocates that on
// the Go heap, so while hashes run it counts as live heap, and the next GC
// goal is that live heap times (1 + GOGC/100): with GOGC=400 and the six
// hashes argon2Gate lets run at once, a burst of sign-ins set a goal of
// about 600 MB, and the RSS stayed there after the burst, because an idle
// process does not reach its goal and so does not collect.
//
// Now each hash runs in a region outside the Go heap (an anonymous mmap on
// unix, auth_argon2_memory_unix.go). The GC never counts it, so it adds no
// heap goal. A finished hash's region is unmapped at once, except one that
// waits for the next hash (argon2FreeKeep), and that one is unmapped once no
// hash has started for argon2IdleRelease: the memory goes back to the OS,
// and with it the password-derived data (on unix; the heap fallback of other
// platforms leaves it to the GC). argon2Gate still
// bounds how many regions exist at once. The Argon2id parameters are
// unchanged (argon2mem is x/crypto's code, checked against its output).

import (
	"sync"
	"time"

	"sky-app/rt/argon2mem"
)

// argon2IdleRelease is how long free regions wait for another hash before
// they are unmapped.
var argon2IdleRelease = 2 * time.Second

type argon2Regions struct {
	mu   sync.Mutex
	free [][]byte
	// mapped is the number of regions that exist (in use or free), and
	// mappedBytes their size: the gauges a test and the gate read.
	mapped      int
	mappedBytes int
	gen         uint64
	timer       *time.Timer
}

var argon2Mem = &argon2Regions{}

// get returns a region of at least n bytes: a free one of that size, else a
// new one.
func (a *argon2Regions) get(n int) []byte {
	a.mu.Lock()
	a.gen++
	for i, r := range a.free {
		if len(r) == n {
			a.free = append(a.free[:i:i], a.free[i+1:]...)
			a.mu.Unlock()
			return r
		}
	}
	a.mapped++
	a.mappedBytes += n
	a.mu.Unlock()
	return argon2MapRegion(n)
}

// argon2FreeKeep is how many finished regions wait for the next hash. A
// region past it is unmapped at once, so the memory a burst mapped goes
// back to the OS as its hashes finish, not argon2IdleRelease later.
const argon2FreeKeep = 1

// put returns a region to the free list and arms the idle release.
func (a *argon2Regions) put(r []byte) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if len(a.free) >= argon2FreeKeep {
		a.mapped--
		a.mappedBytes -= len(r)
		argon2UnmapRegion(r)
		return
	}
	a.free = append(a.free, r)
	gen := a.gen
	if a.timer != nil {
		a.timer.Stop()
	}
	a.timer = time.AfterFunc(argon2IdleRelease, func() { a.releaseIfIdle(gen) })
}

// releaseIfIdle unmaps every free region when no hash started since gen.
func (a *argon2Regions) releaseIfIdle(gen uint64) {
	a.mu.Lock()
	if a.gen != gen {
		a.mu.Unlock()
		return
	}
	free := a.free
	a.free = nil
	for _, r := range free {
		a.mapped--
		a.mappedBytes -= len(r)
	}
	a.mu.Unlock()
	for _, r := range free {
		argon2UnmapRegion(r)
	}
}

// stats reports the regions that exist and their bytes.
func (a *argon2Regions) stats() (int, int) {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.mapped, a.mappedBytes
}

// argon2IDKeyOffHeap is argon2.IDKey, run in a region outside the Go heap.
func argon2IDKeyOffHeap(pw, salt []byte, time, memory uint32, threads uint8, keyLen uint32) []byte {
	n := argon2mem.MemoryBlocks(memory, threads) * 1024
	r := argon2Mem.get(n)
	defer argon2Mem.put(r)
	return argon2mem.IDKeyInto(r, pw, salt, time, memory, threads, keyLen)
}
