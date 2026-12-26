//go:build js

package rt

import "testing"

// runAloneForAllocs runs the body in place under js/wasm, which has no
// subprocess (alloc_alone_test.go explains the helper).
func runAloneForAllocs(t *testing.T) bool { return true }
