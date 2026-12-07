//go:build !js

package rt

// server_timeouts.go — the HTTP server timeouts (v0.33.0, P7).
//
// Four timeouts guard a listener against slow clients: the time to send the
// request headers (the slow-header, or Slowloris, guard), the time to read
// the whole request, the time to write the response, and how long an idle
// keep-alive connection stays open. Defaults: 10 s, 30 s, 30 s and 120 s.
//
// The precedence is code > default, then the env may only SHORTEN:
//
//   - Code: `App.withServerTimeouts { readHeader, read, write, idle }` (in
//     milliseconds; `Live.withServerTimeouts` and `Server.withServerTimeouts`
//     are the same setting). A longer timeout is a legitimate need (a handler
//     that streams, or waits on a slow upstream), so it is set in code, where
//     a reviewer sees it. A value under the 1 s floor fails the start.
//   - Env: SKY_HTTP_READ_HEADER_TIMEOUT, SKY_HTTP_READ_TIMEOUT,
//     SKY_HTTP_WRITE_TIMEOUT and SKY_HTTP_IDLE_TIMEOUT, as Go durations
//     ("45s", "5m"). A value is taken only when it is no longer than the
//     code-or-default value. A longer one is refused (logged once, the
//     effective value kept): before v0.33.0 SKY_HTTP_READ_HEADER_TIMEOUT=24h
//     turned the slow-header guard off in all but name. A value of 0 or less,
//     or one that does not parse, is refused the same way ("0" once turned a
//     timeout off). A value under the 1 s floor is raised to the floor: a
//     timeout of a few milliseconds would cut off every real client.
//
// Which listener takes which timeout:
//
//   - `Server.listen` / `Server.listenWith` (and so a Sky.Spa backend, whose
//     `/_rpc` and `App.api` routes it serves): all four.
//   - The Sky.Live listener (`web`, `tablet`, `desktop`, and the `App.api`
//     routes of those apps): the header and idle timeouts only. Its event
//     stream stays open for as long as the page is, so a read or write
//     timeout would cut every page off; the read and write values do not
//     apply there.

import (
	"fmt"
	"time"

	"sky-app/rt/procenv"
)

// serverTimeoutFloor is the shortest timeout code or an operator may set.
const serverTimeoutFloor = time.Second

// serverTimeoutSet is the four resolved timeouts.
type serverTimeoutSet struct {
	readHeader, read, write, idle time.Duration
}

// resolveServerTimeouts applies code > default, then the env (shorten only),
// to each timeout.
func resolveServerTimeouts(s AppSecurity) serverTimeoutSet {
	StackGuard()
	base := serverTimeoutSet{
		readHeader: serverReadHeaderTimeout,
		read:       serverReadTimeout,
		write:      serverWriteTimeout,
		idle:       serverIdleTimeout,
	}
	if s.ServerTimeoutsSet {
		base = serverTimeoutSet{
			readHeader: time.Duration(s.ServerReadHeaderTimeoutMs) * time.Millisecond,
			read:       time.Duration(s.ServerReadTimeoutMs) * time.Millisecond,
			write:      time.Duration(s.ServerWriteTimeoutMs) * time.Millisecond,
			idle:       time.Duration(s.ServerIdleTimeoutMs) * time.Millisecond,
		}
	}
	return serverTimeoutSet{
		readHeader: serverTimeout("SKY_HTTP_READ_HEADER_TIMEOUT", base.readHeader),
		read:       serverTimeout("SKY_HTTP_READ_TIMEOUT", base.read),
		write:      serverTimeout("SKY_HTTP_WRITE_TIMEOUT", base.write),
		idle:       serverTimeout("SKY_HTTP_IDLE_TIMEOUT", base.idle),
	}
}

// liveListenerTimeouts is the Sky.Live listener's header and idle timeouts:
// the same setting as Server.listen's (it has no read or write timeout).
func liveListenerTimeouts() (readHeader, idle time.Duration) {
	t := resolveServerTimeouts(AppSecurityConfig())
	return t.readHeader, t.idle
}

// serverTimeout reads one timeout variable against the effective value eff
// (the code value, else the default): eff when unset; the value when it is a
// duration no longer than eff; the floor when it is shorter than the floor;
// eff (logged once) when it is longer than eff, 0, negative or not a
// duration.
func serverTimeout(key string, eff time.Duration) time.Duration {
	StackGuard()
	v := procenv.Getenv(key)
	if v == "" {
		return eff
	}
	d, err := time.ParseDuration(v)
	if err != nil || d <= 0 {
		logOnce("timeout-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%q is refused: a timeout must be a duration above 0 "+
				"(a timeout cannot be turned off); %s stays\n", key, v, eff)
		})
		return eff
	}
	if d > eff {
		logOnce("timeout-longer-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%s is refused: the environment may only shorten a "+
				"server timeout, and the app's is %s (set a longer one in code with "+
				"App.withServerTimeouts); %s stays\n", key, d, eff, eff)
		})
		return eff
	}
	if d < serverTimeoutFloor {
		logOnce("timeout-floor-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%s is under the floor of %s; %s is used\n", key, d, serverTimeoutFloor, serverTimeoutFloor)
		})
		return serverTimeoutFloor
	}
	return d
}

// httpEnvTimeout is an OUTBOUND timeout (SKY_HTTP_CLIENT_TIMEOUT,
// SKY_HTTP_STREAM_HEADER_TIMEOUT) under the same rule as the server ones:
// the env may only shorten `eff`, the code-or-default value, and 0, a
// negative value and a value that does not parse are refused (logged once,
// `eff` kept). Before v0.33.0 "0" turned the timeout off and any longer value
// was taken. An `eff` of 0 is a code value of "no timeout" (Http.withTimeout
// 0): any valid env value is shorter and is taken.
func httpEnvTimeout(key string, eff time.Duration) time.Duration {
	StackGuard()
	v := procenv.Getenv(key)
	if v == "" {
		return eff
	}
	d, err := time.ParseDuration(v)
	if err != nil || d <= 0 {
		logOnce("timeout-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%q is refused: a timeout must be a duration above 0 "+
				"(a timeout cannot be turned off); %s stays\n", key, v, timeoutText(eff))
		})
		return eff
	}
	if eff > 0 && d > eff {
		logOnce("timeout-longer-"+key, func() {
			fmt.Printf("[sky.http] WARNING: %s=%s is refused: the environment may only shorten an "+
				"outbound timeout, and the app's is %s (set a longer one in code with "+
				"Http.withTimeout); %s stays\n", key, d, eff, eff)
		})
		return eff
	}
	return d
}

func timeoutText(d time.Duration) string {
	if d == 0 {
		return "no timeout"
	}
	return d.String()
}
