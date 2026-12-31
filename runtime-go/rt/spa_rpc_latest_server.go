//go:build !js

package rt

// spa_rpc_latest_server.go — the server half of App.withLatestRpc (#561,
// spa_rpc_latest.go): a registry of the running latest-wins RPCs, keyed by
// page and Msg, and the cancellation that reaches outbound HTTP and the
// database.

import (
	"context"
	"database/sql"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

func init() { spaSpawnDetach = spaDetachSupersede }

// spaDetachSupersede removes the latest-wins context from the calling
// goroutine (a Task.spawn): work an arm spawns outlives its call, and a newer
// call does not stop it. It returns the function that restores the stamp.
func spaDetachSupersede() func() {
	prev := CurrentTraceContext()
	if prev.Value(spaSupersedeKey{}) == nil {
		return func() {}
	}
	SetGoroutineTraceContext(context.WithValue(prev, spaSupersedeKey{}, nil))
	return func() { SetGoroutineTraceContext(prev) }
}

// spaSupersededHeader marks the answer of a superseded call.
const spaSupersededHeader = "X-Sky-Rpc-Superseded"

// spaSupersedeKey carries a latest-wins call's context on the goroutine's
// trace context. The value survives context.WithoutCancel, so it reaches the
// goroutines a Task.parallel / spawn / timeout starts (task_go_ctx.go).
type spaSupersedeKey struct{}

// spaLatestCall is one running latest-wins RPC.
type spaLatestCall struct {
	key string
	// nonce and seq come from the request id (`<nonce>-<seq>`, one nonce per
	// page load, seq rising per RPC: spa_rpcqueue.go). They order two calls
	// of one page by the order the client issued them, not by arrival.
	nonce      string
	seq        int
	ctx        context.Context
	cancel     context.CancelFunc
	superseded atomic.Bool
}

var spaLatest = struct {
	mu sync.Mutex
	m  map[string]*spaLatestCall
}{m: map[string]*spaLatestCall{}}

// spaLatestKey is the page a call comes from (every session cookie and the
// page's RPC key) and its route. "" when the request names no page: it then
// runs as a plain RPC.
func spaLatestKey(r *http.Request, route string) string {
	var b strings.Builder
	for _, name := range []string{hostCookiePrefix + spaSessionCookieName, spaSessionCookieName, spaLegacySessionCookieName} {
		if ck, err := r.Cookie(name); err == nil && ck.Value != "" {
			b.WriteString(name + "=" + ck.Value + "\x00")
		}
	}
	if k := r.Header.Get(spaRpcKeyHeader); spaRpcKeyValid(k) {
		b.WriteString(spaRpcKeyHeader + "=" + k + "\x00")
	}
	if b.Len() == 0 {
		return ""
	}
	return b.String() + "\x00" + route
}

// spaRpcMsgName is the Msg constructor of an `/_rpc/<Msg>` route.
func spaRpcMsgName(route string) string {
	i := strings.LastIndexByte(route, '/')
	if i < 0 || !strings.HasPrefix(route, "/_rpc/") {
		return ""
	}
	return route[i+1:]
}

// spaRidOrder splits a request id `<nonce>-<seq>`. ok is false for any other
// shape.
func spaRidOrder(rid string) (nonce string, seq int, ok bool) {
	i := strings.LastIndexByte(rid, '-')
	if i <= 0 || i == len(rid)-1 {
		return "", 0, false
	}
	n, err := strconv.Atoi(rid[i+1:])
	if err != nil || n < 0 {
		return "", 0, false
	}
	return rid[:i], n, true
}

// spaLatestBegin registers a latest-wins call and cancels the call it
// replaces. nil when the route is not latest-wins, the request names no page,
// or it re-sends the running call (the same request id: a retry, which the
// dedupe cache answers). A call the client issued BEFORE the running one
// (it arrived late) is registered already superseded: it runs no work that
// counts and answers 409, and the running call goes on.
func spaLatestBegin(r *http.Request, route string) *spaLatestCall {
	StackGuard()
	if !spaLatestRpcOn(spaRpcMsgName(route)) {
		return nil
	}
	key := spaLatestKey(r, route)
	if key == "" {
		return nil
	}
	nonce, seq, ordered := spaRidOrder(r.URL.Query().Get("rid"))
	ctx, cancel := context.WithCancel(context.Background())
	c := &spaLatestCall{key: key, nonce: nonce, seq: seq, ctx: ctx, cancel: cancel}
	spaLatest.mu.Lock()
	old := spaLatest.m[key]
	if old != nil && ordered && old.nonce == nonce {
		if seq == old.seq {
			spaLatest.mu.Unlock()
			cancel()
			return nil
		}
		if seq < old.seq {
			spaLatest.mu.Unlock()
			c.superseded.Store(true)
			cancel()
			return c
		}
	}
	spaLatest.m[key] = c
	spaLatest.mu.Unlock()
	if old != nil {
		old.superseded.Store(true)
		old.cancel()
	}
	return c
}

// end removes the call when it is still the newest. It does not cancel the
// call's context: a Task.spawn the arm started may outlive the request, and
// only a newer call stops it.
func (c *spaLatestCall) end() {
	StackGuard()
	spaLatest.mu.Lock()
	if spaLatest.m[c.key] == c {
		delete(spaLatest.m, c.key)
	}
	spaLatest.mu.Unlock()
}

// enter stamps the calling goroutine with the call's context and returns the
// function that restores the stamp.
func (c *spaLatestCall) enter() func() {
	prev := CurrentTraceContext()
	SetGoroutineTraceContext(context.WithValue(prev, spaSupersedeKey{}, c.ctx))
	return func() { SetGoroutineTraceContext(prev) }
}

// writer answers 409 with X-Sky-Rpc-Superseded for a superseded call, in place
// of whatever the handler writes. The client drops that answer.
func (c *spaLatestCall) writer(w http.ResponseWriter) http.ResponseWriter {
	return &spaLatestWriter{ResponseWriter: w, call: c}
}

type spaLatestWriter struct {
	http.ResponseWriter
	call    *spaLatestCall
	wrote   bool
	discard bool
}

func (w *spaLatestWriter) WriteHeader(code int) {
	StackGuard()

	if w.wrote {
		return
	}
	w.wrote = true
	if w.call.superseded.Load() {
		w.discard = true
		// The body is dropped, so its headers go; the security headers and
		// any Set-Cookie the arm wrote stay.
		h := w.ResponseWriter.Header()
		for _, k := range []string{"Content-Type", "Content-Length", "Content-Encoding", "Etag", "Last-Modified"} {
			h.Del(k)
		}
		h.Set(spaSupersededHeader, "1")
		h.Set("Cache-Control", "no-store")
		w.ResponseWriter.WriteHeader(http.StatusConflict)
		return
	}
	w.ResponseWriter.WriteHeader(code)
}

func (w *spaLatestWriter) Write(b []byte) (int, error) {
	StackGuard()

	if !w.wrote {
		w.WriteHeader(http.StatusOK)
	}
	if w.discard {
		return len(b), nil
	}
	return w.ResponseWriter.Write(b)
}

func (w *spaLatestWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

// spaSupersedeContext is the latest-wins context of the calling goroutine,
// nil outside a latest-wins call.
func spaSupersedeContext() context.Context {
	if c, ok := CurrentTraceContext().Value(spaSupersedeKey{}).(context.Context); ok {
		return c
	}
	return nil
}

// spaWithSupersede ties ctx to the goroutine's latest-wins call: the returned
// context is cancelled when a newer call supersedes it. Outside such a call it
// returns ctx and a no-op.
func spaWithSupersede(ctx context.Context, cancel context.CancelFunc) (context.Context, context.CancelFunc) {
	StackGuard()

	sc := spaSupersedeContext()
	if sc == nil {
		return ctx, cancel
	}
	cctx, ccancel := context.WithCancel(ctx)
	if sc.Err() != nil {
		// Already superseded: cancelled now, not from AfterFunc's goroutine.
		ccancel()
	}
	stop := context.AfterFunc(sc, ccancel)
	return cctx, func() {
		StackGuard()

		stop()
		ccancel()
		cancel()
	}
}

// spaRpcCodeSuperseded is the failure of a call made after its RPC was
// superseded.
const spaRpcCodeSuperseded = "Superseded"

// spaSupersededRefusal refuses an outbound call or a statement once the
// goroutine's latest-wins call is superseded. nil means go on.
func spaSupersededRefusal(op string) any {
	sc := spaSupersedeContext()
	if sc == nil || sc.Err() == nil {
		return nil
	}
	f := DomainFailure{Domain: "rpc", Code: spaRpcCodeSuperseded, RetryAfterMs: -1}.With("op", op)
	return Err[any, any](ErrDomain(errKindConflict, op+": stopped, a newer call of the same Msg replaced this one (App.withLatestRpc)", f))
}

// dbCtxCapable is the context form of dbExecutor (*sql.DB, *sql.Tx,
// txExecutor).
type dbCtxCapable interface {
	ExecContext(ctx context.Context, query string, args ...any) (sql.Result, error)
	QueryContext(ctx context.Context, query string, args ...any) (*sql.Rows, error)
	QueryRowContext(ctx context.Context, query string, args ...any) *sql.Row
}

// dbSupersedeExecutor runs each statement with the latest-wins context, so a
// superseded call's query stops.
type dbSupersedeExecutor struct {
	inner dbCtxCapable
	ctx   context.Context
}

func (e dbSupersedeExecutor) Exec(query string, args ...any) (sql.Result, error) {
	return e.inner.ExecContext(e.ctx, query, args...)
}

func (e dbSupersedeExecutor) Query(query string, args ...any) (*sql.Rows, error) {
	return e.inner.QueryContext(e.ctx, query, args...)
}

func (e dbSupersedeExecutor) QueryRow(query string, args ...any) *sql.Row {
	return e.inner.QueryRowContext(e.ctx, query, args...)
}

// dbWithSupersede wraps ex when the goroutine runs a latest-wins call.
func dbWithSupersede(ex dbExecutor) dbExecutor {
	sc := spaSupersedeContext()
	if sc == nil {
		return ex
	}
	if c, ok := ex.(dbCtxCapable); ok {
		return dbSupersedeExecutor{inner: c, ctx: sc}
	}
	return ex
}
