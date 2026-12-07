//go:build !wasm

package stackhi

// shallowMaxDepth on a native target: encoding/json's own decode limit. No
// JSON document Go reads is deeper, and the goroutine stack (up to 512 MiB)
// holds a standard-library walk of it many times over.
const (
	shallowMaxDepth     = 10000
	shallowMaxDepthText = "10000"
)
