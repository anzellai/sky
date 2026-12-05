//go:build !wasm && !386 && !arm && !mips && !mipsle

package rt

// stackCapBytes is the Go stack cap set at start on a 64-bit target: 512 MiB.
const stackCapBytes = 1 << 29
