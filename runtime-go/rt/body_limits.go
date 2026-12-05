//go:build !js

package rt

// body_limits.go — request body limits by route kind (v0.32.6, P7).
//
// Before v0.32.6 every Sky.Http.Server route, every App.api route and every
// Sky.Spa `/_rpc/<Msg>` read up to 32 MiB into memory, whatever the route
// took. Now each request gets the limit of its route kind:
//
//	kind                        default                    raised by
//	Sky.Live /_sky/event        5 MiB                      Live.withMaxBodyBytes ([live] maxBodyBytes, legacy)
//	Sky.Spa /_rpc/<Msg>         max(1 MiB, 3,000,000)      App.withMaxBody (the split emits 3,000,000 per route)
//	Sky.Spa upload Msg          25 MiB                     App.withMaxUpload (the split emits it per route)
//	App.api / Server.api        1 MiB                      App.withMaxBody, Server.withMaxBody (route)
//	Server.get/post/… route     1 MiB                      Server.withMaxBody (route), Server.withDefaultMaxBody
//	upload route (multipart)    its Server.withMaxUpload   capped by Server.withDefaultMaxUpload / App.withMaxUpload
//	multipart on another route  1 MiB, no files parsed     Server.withMaxUpload on the route
//
// The precedence is code builder > operator env > safe default, and the env
// may only LOWER a limit: the effective limit is min(builder or default, env).
// <PREFIX>_MAX_BODY_BYTES lowers the body limits, <PREFIX>_MAX_UPLOAD_BYTES the
// upload limits; <PREFIX>_LIVE_MAX_BODY_BYTES lowers the Sky.Live event limit.
//
// Every refusal happens before app code runs: a declared Content-Length over
// the limit is refused before the body is read (413), a body that grows past
// it while it is read is refused the moment it does (413), and the 413 names
// the route and the builder that raises its limit.
//
// The body admission budget: the bytes of request bodies the process holds in
// memory at one time are bounded (default a quarter of the Go memory limit,
// at least 64 MiB). A request whose body would pass the budget is answered
// 503 with Retry-After before it is read.
//
// The read deadline: a body must arrive at a minimum throughput (8 KiB/s
// after a 10 s grace). A client that sends a large body slowly (a slow-POST
// attack holds a goroutine and a connection per request) is cut off with 408.

import (
	"errors"
	"fmt"
	"io"
	"math"
	"net/http"
	"runtime/debug"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

const (
	// defaultMaxBody is the body limit of an App.api / Server route.
	defaultMaxBody int64 = 1 << 20
	// undeclaredMultipartMax is the limit of a multipart request to a route
	// that declared no upload (Server.withMaxUpload).
	undeclaredMultipartMax int64 = 1 << 20
	// liveEventMaxBodyDefault is the Sky.Live event limit.
	liveEventMaxBodyDefault int64 = 5 << 20
)

// routeKind is the kind of a route, which picks its default and the builder
// a 413 names.
type routeKind int

const (
	kindServer routeKind = iota // Server.get / post / …
	kindApi                     // App.api / Server.api
	kindRpc                     // Server.rpc (every Sky.Spa /_rpc/<Msg>)
	kindEvent                   // Sky.Live /_sky/event
)

// routeRef names a route: its method and pattern as registered (the key of
// RouteSecurityConfig) and its kind.
type routeRef struct {
	method  string
	pattern string
	kind    routeKind
}

func (r routeRef) String() string {
	m := r.method
	if m == "" || m == "*" {
		m = "ANY"
	}
	return m + " " + r.pattern
}

// bodyPlan is what one request may send.
type bodyPlan struct {
	route routeRef
	// limit is the largest body, in bytes.
	limit int64
	// upload is true on a route that declared uploads (Server.withMaxUpload,
	// or a Sky.Spa upload Msg): a multipart body is parsed into files.
	upload bool
	// multipart is true when the request is multipart/form-data.
	multipart bool
	// builder names the builder that raises the limit, for the 413.
	builder string
}

// envLowerLimit reads an operator limit that may only lower the code's
// value. A value that is not a whole number of 1 or more is ignored and
// logged once.
func envLowerLimit(name string, v string, set bool) (int64, bool) {
	StackGuard()
	if !set || strings.TrimSpace(v) == "" {
		return 0, false
	}
	n, err := strconv.ParseInt(strings.TrimSpace(v), 10, 64)
	if err != nil || n < 1 {
		logOnce("env-limit-"+name, func() {
			fmt.Printf("[sky.http] WARNING: %s is not a whole number of bytes of 1 or more; it is ignored "+
				"(an operator limit may only lower the app's limit, and cannot turn it off)\n", name)
		})
		return 0, false
	}
	return n, true
}

// envBodyCap is <PREFIX>_MAX_BODY_BYTES (lowers every body limit).
func envBodyCap() (int64, bool) {
	v, ok := skyLookupEnv("MAX_BODY_BYTES")
	return envLowerLimit(skyEnvName("MAX_BODY_BYTES"), v, ok)
}

// envUploadCap is <PREFIX>_MAX_UPLOAD_BYTES (lowers every upload limit).
func envUploadCap() (int64, bool) {
	v, ok := skyLookupEnv("MAX_UPLOAD_BYTES")
	return envLowerLimit(skyEnvName("MAX_UPLOAD_BYTES"), v, ok)
}

func minLimit(a int64, b int64, bSet bool) int64 {
	if bSet && b < a {
		return b
	}
	return a
}

// isMultipartRequest reports a multipart/form-data body.
func isMultipartRequest(r *http.Request) bool {
	ct := strings.ToLower(r.Header.Get("Content-Type"))
	return strings.HasPrefix(strings.TrimSpace(ct), "multipart/form-data")
}

// planBody computes the limit of one request to route.
func planBody(route routeRef, multipart bool) bodyPlan {
	app := AppSecurityConfig()
	rs := RouteSecurityConfig(route.method, route.pattern)
	p := bodyPlan{route: route, multipart: multipart}
	switch {
	case route.kind == kindEvent:
		// The event limit comes from the Live app (liveApp.maxBodyBytes);
		// the caller sets it.
		p.limit = liveEventMaxBodyDefault
		p.builder = "Live.withMaxBodyBytes"
	case rs.MaxUploadSet:
		p.upload = true
		p.limit = rs.MaxUpload
		if app.MaxUploadSet && app.MaxUpload < p.limit {
			p.limit = app.MaxUpload
		}
		if route.kind == kindRpc {
			p.builder = "App.withMaxUpload"
		} else {
			p.builder = "Server.withMaxUpload"
		}
		cap, ok := envUploadCap()
		p.limit = minLimit(p.limit, cap, ok)
		return p
	case route.kind == kindRpc:
		// A Sky.Spa RPC never takes less than the whole-model ceiling the
		// split emits per route (3,000,000 bytes); App.withMaxBody may raise
		// it.
		p.limit = defaultMaxBody
		if app.MaxBodySet {
			p.limit = app.MaxBody
		}
		if rs.MaxBodySet && rs.MaxBody > p.limit {
			p.limit = rs.MaxBody
		}
		p.builder = "App.withMaxBody"
	default:
		p.limit = defaultMaxBody
		if app.MaxBodySet {
			p.limit = app.MaxBody
		}
		if rs.MaxBodySet {
			p.limit = rs.MaxBody
		}
		if route.kind == kindApi {
			p.builder = "App.withMaxBody (or Server.withMaxBody on the route)"
		} else {
			p.builder = "Server.withMaxBody"
		}
	}
	if multipart && !p.upload && route.kind != kindEvent {
		// Multipart on a route that declared no upload: read as a plain
		// body of at most 1 MiB, no files.
		if p.limit > undeclaredMultipartMax {
			p.limit = undeclaredMultipartMax
		}
		p.builder = "Server.withMaxUpload (the route takes no upload)"
	}
	cap, ok := envBodyCap()
	p.limit = minLimit(p.limit, cap, ok)
	return p
}

// maxBodyCeiling is the largest body limit any route of this process may
// have: the bound of a read made before the route is known (the CSRF form
// token of a url-encoded POST).
func maxBodyCeiling() int64 {
	ceiling := defaultMaxBody
	app := AppSecurityConfig()
	if app.MaxBodySet && app.MaxBody > ceiling {
		ceiling = app.MaxBody
	}
	routeSecurityMu.RLock()
	for _, rs := range routeSecurity {
		if rs.MaxBodySet && rs.MaxBody > ceiling {
			ceiling = rs.MaxBody
		}
		if rs.MaxUploadSet && rs.MaxUpload > ceiling {
			ceiling = rs.MaxUpload
		}
	}
	routeSecurityMu.RUnlock()
	return ceiling
}

// ── Refusals ──────────────────────────────────────────────────────────

// refuseTooLarge answers 413, naming the route, the limit and the builder
// that raises it. The connection is closed: the rest of the body is not
// read.
func refuseTooLarge(w http.ResponseWriter, p bodyPlan) {
	h := w.Header()
	h.Set("Content-Type", "application/json")
	h.Set("Cache-Control", "no-store")
	h.Set("Connection", "close")
	w.WriteHeader(http.StatusRequestEntityTooLarge)
	reason := fmt.Sprintf("the request body of %s is larger than its limit of %d bytes", p.route, p.limit)
	hint := "Raise the limit in code with " + p.builder + ". An operator variable may only lower it."
	if p.builder == "" {
		hint = "This is a fixed limit of a runtime endpoint."
	}
	fmt.Fprintf(w, `{"status":"too_large","reason":%q,"hint":%q}`, reason, hint)
}

// refuseBody answers a refusal with a status, a Retry-After and a reason.
func refuseBody(w http.ResponseWriter, status int, code, reason string, retryAfterMs int64) {
	h := w.Header()
	h.Set("Content-Type", "application/json")
	h.Set("Cache-Control", "no-store")
	if retryAfterMs > 0 {
		h.Set("Retry-After", retryAfterSeconds(retryAfterMs))
	}
	if status == http.StatusRequestTimeout {
		h.Set("Connection", "close")
	}
	w.WriteHeader(status)
	fmt.Fprintf(w, `{"status":%q,"reason":%q}`, code, reason)
}

// ── The body admission budget ─────────────────────────────────────────

// bodyBudgetFloor is the smallest budget.
const bodyBudgetFloor int64 = 64 << 20

var (
	bodyBytesInFlight atomic.Int64
	// bodyBudgetOverride replaces the budget in tests (0: none).
	bodyBudgetOverride atomic.Int64
)

// bodyBudget is the bytes of request bodies the process may hold at one
// time: a quarter of the Go memory limit (GOMEMLIMIT, which the runtime
// derives when the operator sets none), at least 64 MiB. With no memory
// limit, 1 GiB.
func bodyBudget() int64 {
	if o := bodyBudgetOverride.Load(); o > 0 {
		return o
	}
	lim := debug.SetMemoryLimit(-1)
	if lim <= 0 || lim == math.MaxInt64 {
		return 1 << 30
	}
	b := lim / 4
	if b < bodyBudgetFloor {
		b = bodyBudgetFloor
	}
	return b
}

// bodyReservation is a share of the budget, given back by release.
type bodyReservation struct {
	n        int64
	released atomic.Bool
}

func (r *bodyReservation) release() {
	if r == nil || r.n == 0 || !r.released.CompareAndSwap(false, true) {
		return
	}
	bodyBytesInFlight.Add(-r.n)
}

// admitBody runs before the body is read. It refuses a declared
// Content-Length over the limit (413) and a body the budget cannot hold
// (503), and reserves the budget for the rest. ok false: the answer is
// written.
func admitBody(w http.ResponseWriter, r *http.Request, p bodyPlan) (*bodyReservation, bool) {
	if r.ContentLength > p.limit {
		refuseTooLarge(w, p)
		return nil, false
	}
	if r.Body == nil || r.Body == http.NoBody || r.ContentLength == 0 {
		return &bodyReservation{}, true
	}
	// A body streamed to disk (an upload) holds little memory: its files
	// are bounded by the disk quota instead (uploads.go).
	if p.upload && p.multipart {
		return &bodyReservation{}, true
	}
	n := r.ContentLength
	if n < 0 { // chunked: the most it may grow to
		n = p.limit
	}
	budget := bodyBudget()
	if bodyBytesInFlight.Add(n) > budget {
		bodyBytesInFlight.Add(-n)
		refuseBody(w, http.StatusServiceUnavailable, "overloaded",
			fmt.Sprintf("the server holds its limit of %d bytes of request bodies; retry", budget), 1000)
		return nil, false
	}
	return &bodyReservation{n: n}, true
}

// ── Reading a body ────────────────────────────────────────────────────

var (
	errBodyTooLarge = errors.New("request body too large")
	errBodySlow     = errors.New("request body below the minimum throughput")
)

// The minimum throughput of a body: after bodyReadGrace, at least
// bodyMinBytesPerSecond on average. Variables so tests can shorten them.
var (
	bodyReadGrace         = 10 * time.Second
	bodyMinBytesPerSecond = int64(8 << 10)
)

// limitedBody counts the bytes read from src, refuses a byte past limit,
// and moves the connection's read deadline so the body arrives at the
// minimum throughput. limit may be raised once the route is known.
type limitedBody struct {
	src   io.Reader
	n     int64
	limit int64
	// tee, when not nil, keeps a copy of every byte read (the CSRF prefix
	// read of a multipart body, which is handed on whole).
	tee   *teeBuf
	rc    *http.ResponseController
	start time.Time
	err   error
}

// teeBuf is a bounded copy of the first bytes of a body.
type teeBuf struct{ b []byte }

func newLimitedBody(w http.ResponseWriter, src io.Reader, limit int64) *limitedBody {
	lb := &limitedBody{src: src, limit: limit, start: time.Now()}
	if w != nil {
		lb.rc = http.NewResponseController(w)
	}
	return lb
}

func (l *limitedBody) setLimit(n int64) { l.limit = n }

func (l *limitedBody) Read(p []byte) (int, error) {
	StackGuard()
	if l.err != nil {
		return 0, l.err
	}
	// Allow one byte past the limit, to tell "exactly the limit" from "over".
	if room := l.limit - l.n + 1; int64(len(p)) > room {
		if room <= 0 {
			l.err = errBodyTooLarge
			return 0, l.err
		}
		p = p[:room]
	}
	if l.rc != nil {
		secs := float64(l.n+int64(len(p))) / float64(bodyMinBytesPerSecond)
		deadline := l.start.Add(bodyReadGrace + time.Duration(secs*float64(time.Second)))
		_ = l.rc.SetReadDeadline(deadline)
	}
	n, err := l.src.Read(p)
	l.n += int64(n)
	if l.tee != nil && n > 0 {
		l.tee.b = append(l.tee.b, p[:n]...)
	}
	if l.n > l.limit {
		l.err = errBodyTooLarge
		return n - int(l.n-l.limit), l.err
	}
	if err != nil && err != io.EOF && isTimeoutErr(err) {
		l.err = errBodySlow
		return n, l.err
	}
	return n, err
}

// done clears the read deadline the reads set, so a handler that streams a
// response is not cut off by it.
func (l *limitedBody) done() {
	if l.rc != nil {
		_ = l.rc.SetReadDeadline(time.Time{})
	}
}

func isTimeoutErr(err error) bool {
	var te interface{ Timeout() bool }
	return errors.As(err, &te) && te.Timeout()
}

// readBodyErr answers a failed body read: 413 when too large, 408 when too
// slow, 400 otherwise.
func readBodyErr(w http.ResponseWriter, p bodyPlan, err error) {
	var mbe *http.MaxBytesError
	switch {
	case errors.Is(err, errBodyTooLarge) || errors.As(err, &mbe):
		refuseTooLarge(w, p)
	case errors.Is(err, errBodySlow) || isTimeoutErr(err):
		refuseBody(w, http.StatusRequestTimeout, "too_slow",
			fmt.Sprintf("the request body of %s arrived below the minimum throughput of %d bytes per second", p.route, bodyMinBytesPerSecond), 0)
	default:
		refuseBody(w, http.StatusBadRequest, "bad_body", "the request body could not be read", 0)
	}
}

// readRuntimeBodyRaw reads the body of one of the runtime's own endpoints
// (/_sky/rotate, /_sky/sse-ticket, the observability ingest, the
// Std.Ai.Device fallback call) under the rules of an app route (v0.32.6
// P15a2): at most `limit` bytes (errBodyTooLarge past it) and the minimum
// throughput (errBodySlow below it). These endpoints used to read through
// http.MaxBytesReader only, so a body sent one byte at a time held the
// connection with no bound: the Sky.Live listener has no ReadTimeout (its
// SSE stream is open-ended).
func readRuntimeBodyRaw(w http.ResponseWriter, r *http.Request, limit int64) ([]byte, error) {
	if r.Body == nil || r.Body == http.NoBody {
		return nil, nil
	}
	if r.ContentLength > limit {
		return nil, errBodyTooLarge
	}
	lb := newLimitedBody(w, r.Body, limit)
	defer lb.done()
	return io.ReadAll(lb)
}

// readRuntimeBody is readRuntimeBodyRaw that writes the refusal (413, 408,
// 400) itself. ok false: the answer is written.
func readRuntimeBody(w http.ResponseWriter, r *http.Request, limit int64) ([]byte, bool) {
	b, err := readRuntimeBodyRaw(w, r, limit)
	if err != nil {
		readBodyErr(w, bodyPlan{route: routeRef{method: r.Method, pattern: r.URL.Path, kind: kindServer}, limit: limit}, err)
		return nil, false
	}
	return b, true
}

// readWholeBody reads a body under its plan. ok false: the answer is
// written.
func readWholeBody(w http.ResponseWriter, r *http.Request, p bodyPlan) ([]byte, bool) {
	if r.Body == nil || r.Body == http.NoBody {
		return nil, true
	}
	lb := newLimitedBody(w, r.Body, p.limit)
	defer lb.done()
	b, err := io.ReadAll(lb)
	if err != nil {
		readBodyErr(w, p, err)
		return nil, false
	}
	return b, true
}
