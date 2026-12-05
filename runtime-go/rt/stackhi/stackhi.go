//go:build 386 || amd64 || arm || arm64 || loong64 || mips || mipsle || mips64 || mips64le || ppc64 || ppc64le || riscv64 || s390x || wasm

// Package stackhi reads the high bound of the running goroutine's stack.
//
// The Sky runtime's stack guard (rt/stack_guard.go) measures the bytes a
// goroutine's stack holds as Hi() minus the address of a local variable. Go
// has no public API for the bound, so Hi reads it from the goroutine's
// runtime.g (its first field is the stack, {lo, hi uintptr}, so hi is at
// offset 8 on a 64-bit target and on wasm, 4 on a 32-bit one). Every GOARCH
// Go supports has a file: amd64 and 386 read g from thread-local storage,
// every other target from its g register (arm R10, arm64 R28, riscv64 X27,
// ppc64 R30, s390x R13, loong64 R22, mips R30). The package has no cgo: rt
// itself uses cgo on darwin, and Go refuses assembly in a cgo package.
//
// Measured on darwin/arm64, linux and darwin amd64 (also -race, PIE and a cgo
// callback on a C thread), js/wasm, and in the release job under qemu-user on
// linux 386, arm, riscv64, ppc64le, s390x, loong64 and mipsle. The runtime
// checks the answer once at start (rt.stackSelfTest) and falls back to depth
// counters, loudly, when it does not hold.
package stackhi

// Hi is the high address of the running goroutine's stack. 0 means the
// target has no implementation (see stackhi_other.go).
//
//go:noescape
func Hi() uintptr

// Supported reports whether Hi has an implementation on this target.
const Supported = true
