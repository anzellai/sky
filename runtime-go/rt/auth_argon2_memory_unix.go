//go:build unix && !js

package rt

import "syscall"

// argon2MapRegion maps n bytes of anonymous memory outside the Go heap. A
// failed map (address space, a container limit) falls back to the heap, so
// a hash never fails for want of a mapping.
func argon2MapRegion(n int) []byte {
	b, err := syscall.Mmap(-1, 0, n, syscall.PROT_READ|syscall.PROT_WRITE, syscall.MAP_ANON|syscall.MAP_PRIVATE)
	if err != nil {
		return make([]byte, n)
	}
	return b
}

// argon2UnmapRegion gives a region back to the OS. A heap fallback region is
// left to the GC (Munmap refuses it).
func argon2UnmapRegion(b []byte) {
	_ = syscall.Munmap(b)
}
