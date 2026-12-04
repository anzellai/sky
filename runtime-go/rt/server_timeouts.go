//go:build !js

package rt

// server_timeouts.go — the Sky.Http.Server timeouts (v0.32.6, P7).
//
// <PREFIX-less> SKY_HTTP_READ_HEADER_TIMEOUT, SKY_HTTP_READ_TIMEOUT,
// SKY_HTTP_WRITE_TIMEOUT and SKY_HTTP_IDLE_TIMEOUT set the server's timeouts
// as Go durations ("45s", "5m"). Before v0.32.6 "0" turned a timeout off,
// which let one slow client hold a connection and a goroutine for ever. Now
// a value of 0 or less, or one that does not parse, is refused (logged once,
// the default kept), and a value under the floor is raised to the floor: a
// timeout of a few milliseconds would cut off every real client. A longer
// timeout stays possible, for a handler that streams or waits on a slow
// upstream.

import (
	"fmt"
	"time"

	"sky-app/rt/procenv"
)

// serverTimeoutFloor is the shortest timeout an operator may set.
const serverTimeoutFloor = time.Second

// serverTimeout reads one timeout variable: the default when unset, the
// value when it is a duration of at least the floor, the floor when it is
// shorter, and the default (logged once) when it is 0, negative or not a
// duration.
func serverTimeout(key string, def time.Duration) time.Duration {
	StackGuard()
	v := procenv.Getenv(key)
	if v == "" {
		return def
	}
	d, err := time.ParseDuration(v)
	if err != nil || d <= 0 {
		logOnce("timeout-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%q is refused: a timeout must be a duration above 0 "+
				"(a timeout cannot be turned off); the default %s stays\n", key, v, def)
		})
		return def
	}
	if d < serverTimeoutFloor {
		logOnce("timeout-floor-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%s is under the floor of %s; %s is used\n", key, d, serverTimeoutFloor, serverTimeoutFloor)
		})
		return serverTimeoutFloor
	}
	return d
}
