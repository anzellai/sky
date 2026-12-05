//go:build !js

package rt

// test_mode_bind.go — test mode serves on loopback only (v0.32.6).
//
// Test mode (SKY_TEST_MODE) turns on test seams: a seeded Random and Uuid
// (with SKY_TEST_SEED), a fixed clock, mocked outbound HTTP and a bcrypt cost
// of 4. prod_refusals.go refuses them in a production process, but with ENV
// unset an app with SKY_HOST=0.0.0.0 and SKY_TEST_MODE=1 served those seams
// to every machine that could reach it: predictable ids and tokens, cheap
// password hashes. A listener in test mode now refuses to bind an address
// other than loopback. `sky test` and `sky fuzz` bind loopback (the dev
// default), so they are not affected. There is no opt-out: a test that needs
// another machine to reach the app runs it without test mode.

import "fmt"

// testModePublicBindError is the refusal for a listener that would bind
// bindHost while test mode is on, or nil.
func testModePublicBindError(bindHost string, testMode bool) error {
	if !testMode || isLoopbackBindHost(bindHost) {
		return nil
	}
	where := bindHost
	if where == "" {
		where = "all interfaces"
	}
	return fmt.Errorf("refusing to start: test mode (SKY_TEST_MODE) is on and the server would bind %s, "+
		"which other machines can reach. Test mode uses a seeded Random and Uuid, mocked HTTP and a low bcrypt "+
		"cost, which are unsafe off this machine. Set SKY_HOST=127.0.0.1 (or unset SKY_HOST) for a test run, "+
		"or unset SKY_TEST_MODE to serve the app", where)
}

// refuseTestModePublicBind is testModePublicBindError for the running
// process. Every listener calls it before it binds.
func refuseTestModePublicBind(bindHost string) error {
	return testModePublicBindError(bindHost, testModeActive())
}
