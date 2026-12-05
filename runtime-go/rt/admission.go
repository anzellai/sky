package rt

// admission.go — server admission control (Std.Admission).
//
//	Admission_install : Int -> Int -> Int -> Bool
//	                    -> (Request -> String -> String -> Int -> Int -> Task Error Int)
//	                    -> Task Error ()
//
// A burst of requests used to queue inside the process: every `/_rpc/<Msg>`
// (Sky.Spa) and every `App.api` / `Server.api` route ran its handler at once,
// with no bound. The gate below gives each route class (Rpc, Api) a limit on
// the requests it runs at the same time. A request over the limit is refused
// at once with 503 and a Retry-After, before its body is read and before any
// app code runs (admission_http.go). An optional hook, written in Sky, runs
// next: it reads the request (its session cookie, a header) and the load
// (`inFlight`, `limit`) and answers Admit, Throttle (429) or Shed (503).
//
// The default is no limit and no hook. One policy per process: the last
// `install` wins (an App runs it at boot). The operator's
// SKY_ADMISSION_RPC_LIMIT / SKY_ADMISSION_API_LIMIT may only lower the code's
// limit, or set one where the code set none (code > env > default, env only
// lowers; v0.32.6). Adaptive limiting (a limit that moves with latency) is not
// provided. The bytes of request bodies in flight have their own bound, from
// the Go memory limit (body_limits.go), which holds on every route.
//
// This file has no build tag: the policy state is plain atomics, so a wasm
// client that links Std.App still builds. The HTTP half is admission_http.go.

import (
	"fmt"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

// admissionClass is a route class. Its name is the Sky `RouteClass`
// constructor in lower case, which the hook adapter reads back.
type admissionClass int

const (
	admissionRpc admissionClass = iota
	admissionApi
	admissionClasses
)

func (c admissionClass) String() string {
	if c == admissionApi {
		return "api"
	}
	return "rpc"
}

// envLimit is the operator variable of a class's limit
// (SKY_ADMISSION_RPC_LIMIT / SKY_ADMISSION_API_LIMIT), and whether it is set.
// Each read names its suffix as a literal, so the config-surface census sees
// it.
func (c admissionClass) envLimit() (string, bool) {
	if c == admissionApi {
		return skyLookupEnv("ADMISSION_API_LIMIT")
	}
	return skyLookupEnv("ADMISSION_RPC_LIMIT")
}

// admissionDefaultRetryAfterMs is the Retry-After of a refusal when the
// policy names none.
const admissionDefaultRetryAfterMs = 1000

type admissionGate struct {
	inFlight [admissionClasses]atomic.Int64
	// codeLimit is the limit the installed policy names (0: none).
	codeLimit [admissionClasses]atomic.Int64
	// limit is the effective limit: the operator's variable, else codeLimit.
	limit        [admissionClasses]atomic.Int64
	retryAfterMs atomic.Int64
	// hook is the Sky hook adapter (nil: no hook), read per request.
	hook atomic.Pointer[admissionHook]
	// envOnce resolves the operator variables for a process that never
	// installs a policy (a plain server with only the variables set).
	envOnce sync.Once
}

type admissionHook struct{ fn any }

var admission = newAdmissionGate()

func newAdmissionGate() *admissionGate {
	g := &admissionGate{}
	g.retryAfterMs.Store(admissionDefaultRetryAfterMs)
	return g
}

// resolveLimits recomputes the effective limits. The operator variable may
// only LOWER the code's limit, or set one where the code set none (v0.32.6):
// the effective limit is min(code, env). A value of 0, "off", anything that
// is not a whole number of 1 or more, and a value above the code's limit are
// ignored and logged once. (Before v0.32.6 the variable won outright: it
// could raise the code's limit, and 0 turned the gate off.)
func (g *admissionGate) resolveLimits() {
	for c := admissionClass(0); c < admissionClasses; c++ {
		lim := g.codeLimit[c].Load()
		if v, ok := c.envLimit(); ok {
			lim = admissionEnvLimit(lim, v, "SKY_ADMISSION_"+strings.ToUpper(c.String())+"_LIMIT")
		}
		g.limit[c].Store(lim)
	}
}

// admissionEnvLimit applies an operator value to the code's limit (0: none):
// it may only lower the limit, or set one where there is none. 0, "off", a
// value that is not a whole number of 1 or more, and a value above the
// code's limit leave the code's limit, logged once.
func admissionEnvLimit(code int64, v, name string) int64 {
	if strings.TrimSpace(v) == "" {
		return code
	}
	n, err := strconv.ParseInt(strings.TrimSpace(v), 10, 64)
	switch {
	case err != nil || n < 1:
		admissionWarnOnce(name+"-bad", fmt.Sprintf("[sky.admission] WARNING: %s=%q is ignored: it must be a whole number of 1 or more. "+
			"An operator variable may only lower the limit; it cannot turn the gate off.", name, v))
		return code
	case code > 0 && n > code:
		admissionWarnOnce(name+"-raise", fmt.Sprintf("[sky.admission] WARNING: %s=%d would raise the code's limit of %d; it is ignored "+
			"(an operator variable may only lower it). Raise it in code with Admission.withLimit.", name, n, code))
		return code
	}
	return n
}

var admissionWarned sync.Map

func admissionWarnOnce(key, msg string) {
	if _, dup := admissionWarned.LoadOrStore(key, true); !dup {
		fmt.Println(msg)
	}
}

// effectiveLimit is the class's limit, 0 when there is none.
func (g *admissionGate) effectiveLimit(c admissionClass) int64 {
	StackGuard()
	g.envOnce.Do(g.resolveLimits)
	return g.limit[c].Load()
}

// install sets the policy (the Sky `install`, and the tests).
func (g *admissionGate) install(rpcLimit, apiLimit, retryAfterMs int, hook any) {
	StackGuard()
	if rpcLimit < 0 {
		rpcLimit = 0
	}
	if apiLimit < 0 {
		apiLimit = 0
	}
	if retryAfterMs < 0 {
		retryAfterMs = 0
	}
	g.codeLimit[admissionRpc].Store(int64(rpcLimit))
	g.codeLimit[admissionApi].Store(int64(apiLimit))
	g.retryAfterMs.Store(int64(retryAfterMs))
	if hook != nil {
		g.hook.Store(&admissionHook{fn: hook})
	} else {
		g.hook.Store(nil)
	}
	g.envOnce.Do(func() {})
	g.resolveLimits()
}

// Admission_install is the kernel behind `Std.Admission.install`.
func Admission_install(rpcLimit, apiLimit, retryAfterMs, hasHook, hook any) any {
	return func() any {
		var h any
		if AsBool(hasHook) {
			h = hook
		}
		admission.install(AsInt(rpcLimit), AsInt(apiLimit), AsInt(retryAfterMs), h)
		return Ok[any, any](struct{}{})
	}
}

// admissionSpaSessions is set by a Sky.Spa split backend at boot
// (App.applyAdmission calls Admission_useSpaSessions before it installs the
// policy). Only then does the hook get the session of a verified `sky_spa`
// token; a plain Sky.Http.Server program has no runtime session.
var admissionSpaSessions atomic.Bool

// Admission_useSpaSessions : () -> Task Error ()
//
// Marks this process as a Sky.Spa split backend, so the admission hook gets
// the verified session id of the request's `sky_spa` token. Called by the
// generated backend's boot through App.applyAdmission.
func Admission_useSpaSessions(_ any) any {
	return func() any {
		admissionSpaSessions.Store(true)
		return Ok[any, any](struct{}{})
	}
}

// admissionDecision is a decoded hook answer. The Sky adapter encodes a
// Decision as one Int: -1 Admit, 2*ms Throttle ms, 2*ms+1 Shed ms.
type admissionDecision struct {
	status       int // 0 admit, 429, 503
	retryAfterMs int64
}

func decodeAdmissionDecision(code int) admissionDecision {
	if code < 0 {
		return admissionDecision{}
	}
	ms := int64(code / 2)
	if code%2 == 1 {
		return admissionDecision{status: 503, retryAfterMs: ms}
	}
	return admissionDecision{status: 429, retryAfterMs: ms}
}

// retryAfterSeconds renders milliseconds as a Retry-After value: whole
// seconds, rounded up.
func retryAfterSeconds(ms int64) string {
	if ms <= 0 {
		return "0"
	}
	return strconv.FormatInt((ms+999)/1000, 10)
}
