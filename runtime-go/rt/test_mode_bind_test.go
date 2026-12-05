//go:build !js

package rt

import (
	"fmt"
	"os"
	"strings"
	"testing"
	"time"
)

// v0.32.6: test mode (SKY_TEST_MODE: a seeded Random and Uuid, mocked HTTP, a
// bcrypt cost of 4) refuses to serve on an address other machines can reach.
// Before the fix only a production process refused it, so with ENV unset,
// SKY_HOST=0.0.0.0 and SKY_TEST_MODE=1 the app served those test seams to
// the network.

func TestTestModeRefusesPublicBind(t *testing.T) {
	for _, c := range []struct {
		host   string
		refuse bool
	}{
		{"127.0.0.1", false}, {"::1", false}, {"[::1]", false}, {"localhost", false},
		{"0.0.0.0", true}, {"", true}, {"::", true}, {"192.168.1.20", true},
	} {
		err := testModePublicBindError(c.host, true)
		if (err != nil) != c.refuse {
			t.Errorf("test mode, bind %q: refused=%v, want %v", c.host, err != nil, c.refuse)
		}
		if err != nil && (!strings.Contains(err.Error(), "SKY_TEST_MODE") || !strings.Contains(err.Error(), "SKY_HOST=127.0.0.1")) {
			t.Errorf("the refusal must name SKY_TEST_MODE and the fix, got %q", err)
		}
		if err := testModePublicBindError(c.host, false); err != nil {
			t.Errorf("outside test mode bind %q must not be refused, got %v", c.host, err)
		}
	}
}

func TestServerListenInTestModeRefusesPublicBind(t *testing.T) {
	clearBindEnv(t)
	t.Setenv("SKY_TEST_MODE", "1")
	os.Setenv("SKY_HOST", "0.0.0.0")
	resetTestModeForTest()
	t.Cleanup(resetTestModeForTest)

	done := make(chan any, 1)
	go func() { done <- Server_listen(0, []any{}).(func() any)() }()
	select {
	case res := <-done:
		if !isErrResult(res) {
			t.Fatalf("Server.listen in test mode on 0.0.0.0 should be an Err, got %v", res)
		}
		if msg := fmt.Sprint(res); !strings.Contains(msg, "SKY_TEST_MODE") {
			t.Fatalf("the Err must name SKY_TEST_MODE, got %s", msg)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("Server.listen in test mode started serving on 0.0.0.0, want a refusal")
	}
}
