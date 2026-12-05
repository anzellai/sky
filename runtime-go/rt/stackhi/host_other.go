//go:build !wasm

package stackhi

// Host bounds the host engine's own stack on wasm (host_wasm.go). A native
// target has one stack, which Guard's byte budget already bounds: Host does
// nothing and the compiler inlines it away.
func Host(hi, used uintptr) {}
