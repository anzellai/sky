//go:build 386 || arm || mips || mipsle

package rt

// stackCapBytes is the Go stack cap set at start on a 32-bit target: 128 MiB,
// the same figure as wasm. Go's own cap there is 250 MB, and a 32-bit address
// space has room for few stacks of 512 MiB, so the cap stays below both.
const stackCapBytes = 1 << 27
