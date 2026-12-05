//go:build !js

package rt

import "testing"

// A desktop app's window closes when its Live server stops (SIGTERM,
// SIGINT, SIGHUP). Before v0.32.6 the server drained and the window stayed
// open on a dead page, so the process never exited and a second signal or
// SIGKILL was needed.
func TestDesktopWindowClosesOnceWhenTheServerStops(t *testing.T) {
	calls := 0
	setDesktopWindowClose(func() { calls++ })
	closeDesktopWindow()
	closeDesktopWindow()
	if calls != 1 {
		t.Fatalf("the window close ran %d times, want 1", calls)
	}
	// No window registered (a plain Sky.Live server): nothing to close.
	closeDesktopWindow()
	setDesktopWindowClose(func() { calls++ })
	setDesktopWindowClose(nil)
	closeDesktopWindow()
	if calls != 1 {
		t.Fatalf("a cleared window close still ran (%d calls)", calls)
	}
}
