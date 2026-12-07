//go:build !386 && !amd64 && !arm && !arm64 && !loong64 && !mips && !mipsle && !mips64 && !mips64le && !ppc64 && !ppc64le && !riscv64 && !s390x && !wasm

package stackhi

// Hi has no implementation on this target: it reports 0 and the runtime
// keeps its depth counters (rt/rec_depth.go). Every GOARCH Go supports today
// has an implementation (stackhi.go); this file is for a new one.
func Hi() uintptr { return 0 }

// Supported reports whether Hi has an implementation on this target.
const Supported = false
