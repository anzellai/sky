//go:build !js

package rt

// #558: the memory one Sky.Live session keeps (its model, its kept view
// tree, its handlers, its store copy) has a limit. A task-board page of 40
// rows, each with three buttons (200 elements), is the measured shape: it
// keeps 124 KiB (v0.35.7, Apple M1; the app of #558 keeps about 34 KiB of
// live heap per signed-in tab). A change that keeps more per session (a
// second copy of the tree, the rendered HTML, a buffer per session) goes
// over the limit and fails here.

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"runtime"
	"testing"
	"time"
)

// liveSessionHeapLimit is the live heap one session of the board page may
// keep, after a full GC.
const liveSessionHeapLimit = 160 << 10

func newBoardTestApp() *liveApp {
	app := newBindingTestApp("sky_sid")
	app.view = func(model any) any {
		rows := make([]any, 0, 40)
		for i := 0; i < 40; i++ {
			rows = append(rows, velement("li", nil, []any{
				vtext(fmt.Sprintf("Task %d: write the release notes", i)),
				velement("button", []any{eventPair{name: "click", msg: "Complete"}}, []any{vtext("Done")}),
				velement("button", []any{eventPair{name: "click", msg: "StartEdit"}}, []any{vtext("Edit")}),
				velement("button", []any{eventPair{name: "click", msg: "Delete"}}, []any{vtext("Delete")}),
			}))
		}
		return velement("main", nil, []any{
			velement("h1", nil, []any{vtext("Team tasks")}),
			velement("ul", nil, rows),
		})
	}
	app.store.Close()
	app.store = newMemoryStore(30 * time.Minute)
	return app
}

func TestLiveSessionHeapStaysUnderLimit(t *testing.T) {
	app := newBoardTestApp()
	defer app.store.Close()
	open := func(n int) {
		for i := 0; i < n; i++ {
			rr := httptest.NewRecorder()
			app.handleInitial(rr, httptest.NewRequest(http.MethodGet, "/", nil))
			if rr.Code != http.StatusOK {
				t.Fatalf("initial page: %d", rr.Code)
			}
		}
	}
	live := func() uint64 {
		runtime.GC()
		runtime.GC()
		var ms runtime.MemStats
		runtime.ReadMemStats(&ms)
		return ms.HeapAlloc
	}
	open(20) // warm the caches every session shares
	before := live()
	const sessions = 400
	open(sessions)
	after := live()
	per := (int64(after) - int64(before)) / sessions
	t.Logf("live heap per session: %d bytes (limit %d)", per, liveSessionHeapLimit)
	if per > liveSessionHeapLimit {
		t.Fatalf("one Sky.Live session keeps %d KiB of live heap, over the %d KiB limit", per>>10, liveSessionHeapLimit>>10)
	}
	runtime.KeepAlive(app)
}
