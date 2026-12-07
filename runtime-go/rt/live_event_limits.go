//go:build !js

package rt

// live_event_limits.go — the Sky.Live event endpoint's limits (v0.33.0, P7).
//
// The body limit. `/_sky/event` keeps 5 MiB by default (a `Ui.onFile` /
// `Ui.onImage` file rides it as a base64 data URL). `Live.withMaxBodyBytes`
// (and the legacy `[live] maxBodyBytes` key of sky.toml, which the prologue
// seeds) set it; the operator's <PREFIX>_LIVE_MAX_BODY_BYTES may only LOWER
// it. Before v0.33.0 the operator variable won outright, so it could also
// raise the limit.
//
// The event rate. Each session may send events at `App.withEventRate`'s rate
// (default 300 per second on average, bursts up to 600). The default sits
// above what the client itself sends at most: a Canvas pointermove is
// coalesced to one per animation frame (scene_client.go), which is 240 per
// second on a 240 Hz display, `onInput` is debounced to 150 ms, and a held
// key repeats at about 30 per second. Events over the rate get 429 with
// Retry-After, and the client drops them (X-Sky-Live).

import (
	"fmt"
	"math"
	"net/http"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

// operatorLimit is a setting's value as the OPERATOR set it (the shell or
// .env), never the value the prologue seeded from sky.toml or a
// Sky.Config.withX wrote.
func operatorLimit(name string) (string, bool) {
	v, set := lookupEnvRaw(name)
	if !set || v == "" || isSeededDefault(name) || isConfigApplied(name) {
		return "", false
	}
	return v, true
}

// codeLimitValue is a setting's value from code: the explicit builder
// argument, else a Sky.Config.withX value, else the seeded sky.toml value.
func codeLimitValue(name, builderVal string) string {
	if builderVal != "" {
		return builderVal
	}
	v, set := lookupEnvRaw(name)
	if set && v != "" && (isConfigApplied(name) || isSeededDefault(name)) {
		return v
	}
	return ""
}

// resolveLowerOnlyLimit resolves a byte limit: code (or def), lowered by an
// operator value. An operator value that would raise the limit, or is not a
// whole number of 1 or more, is ignored and logged once.
// name is the full variable name (skyEnvName of a literal).
func resolveLowerOnlyLimit(name, builderVal string, def int64) int64 {
	return resolveLowerOnlyLimitFor(name, builderVal, def, "Live.withMaxBodyBytes")
}

// resolveLowerOnlyLimitFor is resolveLowerOnlyLimit whose raise warning names
// the code builder that sets the limit.
func resolveLowerOnlyLimitFor(name, builderVal string, def int64, builder string) int64 {
	StackGuard()
	code := def
	if n, err := strconv.ParseInt(strings.TrimSpace(codeLimitValue(name, builderVal)), 10, 64); err == nil && n > 0 {
		code = n
	}
	v, ok := operatorLimit(name)
	if !ok {
		return code
	}
	n, err := strconv.ParseInt(strings.TrimSpace(v), 10, 64)
	if err != nil || n < 1 {
		logOnce("env-lower-"+name, func() {
			fmt.Printf("[sky.live] WARNING: %s is not a whole number of bytes of 1 or more; it is ignored\n", name)
		})
		return code
	}
	if n > code {
		logOnce("env-raise-"+name, func() {
			fmt.Printf("[sky.live] WARNING: %s=%d would raise the app's limit of %d bytes; an operator "+
				"variable may only lower it, so %d stays. Raise it in code with %s.\n",
				name, n, code, code, builder)
		})
		return code
	}
	return n
}

// ── Event rate ────────────────────────────────────────────────────────

const (
	defaultEventRatePerSecond = 300
	defaultEventRateBurst     = 600
)

type eventBucket struct {
	tokens float64
	last   time.Time
}

var (
	liveEventBuckets = newBoundedKeys[eventBucket](rateLimitMaxKeys, 10*time.Minute)
	// liveEventRateOverride replaces the rate in tests ("per burst"; nil: none).
	liveEventRateOverride atomic.Pointer[[2]int]
)

// eventRate is the rate in force: App.withEventRate, else the default.
func eventRate() (perSecond, burst int) {
	if o := liveEventRateOverride.Load(); o != nil {
		return o[0], o[1]
	}
	s := AppSecurityConfig()
	if s.EventRateSet {
		return s.EventRatePerSecond, s.EventRateBurst
	}
	return defaultEventRatePerSecond, defaultEventRateBurst
}

// allowEvents takes n tokens from the session's bucket. When it cannot, it
// returns the wait until it could.
func allowEvents(sid string, n int, now time.Time) (bool, time.Duration) {
	StackGuard()
	per, burst := eventRate()
	if n < 1 {
		n = 1
	}
	if n > burst {
		n = burst
	}
	var wait time.Duration
	ok := liveEventBuckets.with(sid, now, func(b *eventBucket, fresh bool) bool {
		if fresh {
			b.tokens = float64(burst)
			b.last = now
		}
		b.tokens = math.Min(float64(burst), b.tokens+now.Sub(b.last).Seconds()*float64(per))
		b.last = now
		if b.tokens >= float64(n) {
			b.tokens -= float64(n)
			return true
		}
		wait = time.Duration((float64(n) - b.tokens) / float64(per) * float64(time.Second))
		return false
	})
	return ok, wait
}

// refuseEventRate answers an event over the session's rate.
func refuseEventRate(w http.ResponseWriter, wait time.Duration) {
	h := w.Header()
	h.Set("X-Sky-Live", "1")
	h.Set("Retry-After", retryAfterSeconds(wait.Milliseconds()))
	h.Set("Content-Type", "application/json")
	h.Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusTooManyRequests)
	per, burst := eventRate()
	fmt.Fprintf(w, `{"status":"throttled","reason":%q,"hint":%q}`,
		fmt.Sprintf("this session sent events faster than %d per second (bursts of %d)", per, burst),
		"Raise the rate in code with App.withEventRate.")
}
