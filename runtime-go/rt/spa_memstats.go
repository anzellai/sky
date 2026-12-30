package rt

import (
	"runtime"
	"strconv"
	"strings"
)

// spaMemStatsJSON renders the parts of runtime.MemStats that split a Sky.Spa
// client's wasm memory (spa_memstats_wasm.go): numbers only, a fixed key
// order, no allocation beyond the one string. Portable so it is host-tested.
func spaMemStatsJSON(m *runtime.MemStats) string {
	StackGuard()
	var b strings.Builder
	b.Grow(256)
	b.WriteByte('{')
	field := func(name string, v uint64, last bool) {
		b.WriteByte('"')
		b.WriteString(name)
		b.WriteString(`":`)
		b.WriteString(strconv.FormatUint(v, 10))
		if !last {
			b.WriteByte(',')
		}
	}
	field("goSys", m.Sys, false)
	field("heapAlloc", m.HeapAlloc, false)
	field("heapInuse", m.HeapInuse, false)
	field("heapIdle", m.HeapIdle, false)
	field("heapReleased", m.HeapReleased, false)
	field("heapSys", m.HeapSys, false)
	field("stackSys", m.StackSys, false)
	field("otherSys", m.MSpanSys+m.MCacheSys+m.BuckHashSys+m.GCSys+m.OtherSys, false)
	field("totalAlloc", m.TotalAlloc, false)
	field("numGC", uint64(m.NumGC), true)
	b.WriteByte('}')
	return b.String()
}
