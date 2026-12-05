//go:build !wasm

package rt

// stackCapBytes is the Go stack cap set at start: 512 MiB.
const stackCapBytes = 1 << 29
