//go:build wasm

package stackhi

// shallowMaxDepth on wasm. A standard-library walk (fmt, encoding/json, gob,
// xml, reflect.DeepEqual) has no guard, so Host cannot unwind the host
// engine's stack in it (host_wasm.go): the nesting bound is what keeps it
// under a browser's stack of about 1 MiB.
//
// Measured on go1.27.3 js/wasm under Node 26.12.1 with --stack-size=984 (a
// browser's stack), as Shallow levels a walk reached before "RangeError:
// Maximum call stack size exceeded" (stackhi_test.go builds the same shapes):
//
//	walk                []any{map{"k": v}}  *struct chain  []any{v}
//	encoding/json       7,565               9,030          7,780
//	fmt %v / %+v        6,940               (no descent)   6,940
//	reflect.DeepEqual   6,237               6,257          6,237
//	encoding/gob        (refused at once)   9,616          (refused at once)
//	encoding/xml        -                   7,350          -
//
// The worst is reflect.DeepEqual, 6,237 levels, about 161 engine bytes a
// level. 2000 levels take about 322 KiB, a third of a 984 KiB stack, which
// leaves room for the frames a guard allows before it unwinds (at most about
// 150 KiB, host_wasm.go) and for the host's own frames: a margin of more
// than 3x on the walk itself. TestAValueAtTheShallowBoundWalksUnderABrowserStack
// runs each walk at this bound inside a guarded recursion; CI runs it under
// Node with --stack-size=984.
const (
	shallowMaxDepth     = 2000
	shallowMaxDepthText = "2000"
)
