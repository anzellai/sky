//go:build !amd64 && !arm64 && !wasm

package stackhi

// Hi has no implementation on this target: it reports 0 and the runtime
// keeps its depth counters (rt/rec_depth.go).
func Hi() uintptr { return 0 }

// Supported reports whether Hi has an implementation on this target.
const Supported = false
