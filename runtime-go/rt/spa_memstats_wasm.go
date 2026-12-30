//go:build js && wasm

package rt

import (
	"runtime"
	"syscall/js"
)

// spa_memstats_wasm.go — `globalThis.__skyMemStats()`, the Go side of a
// Sky.Spa client's wasm memory (issue #547).
//
// The browser sees one number, the byte length of the instance's linear
// memory, and that memory never shrinks. This reader splits it: the Go heap in
// use, the heap the runtime holds, the goroutine stacks, the runtime's own
// structures, and the collector's count. scripts/spa-memory-verify.mjs reads
// it beside the linear memory, so a regression names the part that grew. It
// returns numbers only, never program data.
func init() {
	StackGuard()
	js.Global().Set("__skyMemStats", js.FuncOf(func(this js.Value, args []js.Value) any {
		var m runtime.MemStats
		runtime.ReadMemStats(&m)
		return spaMemStatsJSON(&m)
	}))
}
