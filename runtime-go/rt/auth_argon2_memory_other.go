//go:build !unix && !js

package rt

// Without mmap (Windows) the region is heap memory: it is reused across a
// burst and dropped to the GC after argon2IdleRelease.
func argon2MapRegion(n int) []byte { return make([]byte, n) }

func argon2UnmapRegion([]byte) {}
