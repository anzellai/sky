package rt

import (
	"sync"
	"sync/atomic"
)

// LazyCaf is the memo cell behind a top-level Sky binding (a CAF — Constant
// Applicative Form). A zero-parameter top-level binding is a single VALUE, not
// a function: `db = Task.run (Db.connect ())` is one handle, `apiKey =
// System.getenv "K" |> Task.run |> Result.withDefault ""` is one string. The
// compiler emits each such binding as
//
//	var Foo_bar__caf rt.LazyCaf[T]
//	func Foo_bar__cafInit() T { <body> }
//	func Foo_bar() T { return Foo_bar__caf.Get(Foo_bar__cafInit) }
//
// The body is a named function, never a closure literal inside the accessor:
// Go inlines the one-line accessor into every caller, and a closure literal
// would be copied (and compiled) once per call site, with every closure
// nested in it. A function passed by name is compiled once.
//
// so every reference resolves to the SAME value, computed exactly once, on
// first use. This is the "memoised handle" contract (CLAUDE.md Cardinal Rule
// 4): without it a `db` binding re-ran `Db.connect ()` on every query, opening
// a fresh *sql.DB pool per reference — a connection/handle leak, and (under
// WAL) a read-your-own-write hazard.
//
// Lazy (first-use), not init()-time, so a binding that reads runtime env
// (`System.getenv`) observes the value present when the program actually uses
// it, and CAF ordering resolves itself without an init dependency graph.
//
// Thread-safe: a mutex guards the single computation and an atomic done flag
// is the fast path; concurrent first uses block until it completes, then all
// observe the cached value.
//
// A computation that PANICS caches nothing (v0.32.6): the panic reaches the
// caller, the cell stays unset, and the next use computes again. sync.Once,
// used before, marks the cell done even when its function panics, so every
// later use returned the zero value: a silent wrong answer (an empty API key,
// a nil handle) for the life of the process after one transient failure.
//
// The compiler NEVER memoises a self-referential binding (`conn = case … of
// Err _ -> conn`) — that would re-enter the cell's lock and deadlock — so
// `compute` here is guaranteed not to call back into the same cell.
type LazyCaf[T any] struct {
	done atomic.Bool
	mu   sync.Mutex
	val  T
}

// Get returns the cell's value, running compute once across all callers and
// all goroutines (again only after a computation that panicked).
//
// The computation runs outside the calling request's scope
// (runOutsideRequestScope): with the Sky.Live session stamp, the Sky deadline
// (Task.timeout) and the trace context CLEARED. A CAF is one value for the
// whole process, but it is forced lazily, on whichever goroutine uses it
// first. When that was a Sky.Live session's goroutine, a handle the CAF
// opened (`shell = Task.run (Process.spawn …)`, a watcher, a WebSocket) was
// owned by that one session: closed when the session ended, and refused to
// every other session. A request whose deadline had passed made the CAF's
// own outbound call fail, and that failure became the value for every later
// request; its trace made the process value a span of one request. Clearing
// them makes the value process-owned, the same as if `main` had forced it.
// The caller's stamps are restored afterwards.
func (c *LazyCaf[T]) Get(compute func() T) T {
	if c.done.Load() {
		return c.val
	}
	return c.force(compute)
}

// force is Get's slow path: compute under the lock, unless another goroutine
// finished while this one waited.
func (c *LazyCaf[T]) force(compute func() T) T {
	StackGuard()
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.done.Load() {
		return c.val
	}
	var v T
	runOutsideRequestScope(func() { StackGuard(); v = compute() })
	c.val = v
	c.done.Store(true)
	return c.val
}
