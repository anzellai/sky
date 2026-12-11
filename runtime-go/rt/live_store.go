//go:build !js

// live_store.go — SessionStore abstraction + memory / SQLite / Postgres /
// Redis implementations. The store persists the raw Go `any` model +
// rendered VNode tree between HTTP requests for the same session id.
//
// Wire protocol: every Session is encoded with encoding/gob. Gob handles
// arbitrary Go values without needing a schema, including the compiled
// ADT struct types. Concrete types seen in one binary will always round-
// trip back to the same concrete types because the gob stream embeds
// the type descriptors on first encode.
//
// Selected via sky.toml (or Live.app config):
//   store     = "memory" | "sqlite" | "postgres" | "redis"
//   storePath = "sessions.db"                    (sqlite)
//            = "postgres://user:pass@host/db"    (postgres)
//            = "redis://:password@host:6379/0"   (redis; or bare "host:6379")
//   ttl       = "30m"                            (Go duration or bare-int seconds; default 30m)

package rt

import (
	"bytes"
	"context"
	crand "crypto/rand"
	"database/sql"
	"encoding/base64"
	"encoding/gob"
	"errors"
	"fmt"
	"log"
	"os"
	"reflect"
	"sky-app/rt/dbshare"
	"sky-app/rt/periodic"
	"sky-app/rt/procenv"
	"sky-app/rt/telemetry"
	"strconv"
	"strings"
	"sync"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"
	"github.com/redis/go-redis/v9"
	_ "modernc.org/sqlite"
)

// gob can't serialise interface values unless each concrete type at the
// interface boundary has been registered. The Sky compiler mints a fresh
// Go struct type for every record-alias (`Model_R`, `Shape_R`, …) and
// every ADT constructor (`Msg_Increment`, …), so we can't statically
// list them at runtime-link time. gobRegisterAll walks a value and
// registers every named struct it sees and every concrete type it finds
// behind an interface (gobRegisterBoundaryType).
var (
	gobRegMu      sync.Mutex
	gobRegistered = map[reflect.Type]bool{}
)

func gobRegisterAll(v any) {
	gobRegMu.Lock()
	defer gobRegMu.Unlock()
	rv := reflect.ValueOf(v)
	// The value itself is encoded behind an interface (a session's Model, a
	// pub/sub payload), so its own type is a boundary too.
	if rv.IsValid() {
		gobRegisterBoundaryType(rv.Type())
	}
	walkGob(rv)
}

// gobBoundaryNeedsRegister reports whether a value of type t, found behind an
// interface, needs its type registered with gob. Every kind gob can encode
// does, named or not: a struct, an unnamed slice / map / array
// (`[]rt.T3[string,string,string]` in a Std.I18n.Text payload), a named basic
// kind (a generated enum). An unnamed basic kind (int, string, …) gob already
// knows. A pointer, func, chan or interface is never registered here: Sky
// data holds none, gob cannot encode the last three, and registering `*T`
// next to `T` makes gob.Register panic on every encode.
func gobBoundaryNeedsRegister(t reflect.Type) bool {
	switch t.Kind() {
	case reflect.Struct, reflect.Slice, reflect.Map, reflect.Array:
		return true
	case reflect.Ptr, reflect.Func, reflect.Chan, reflect.UnsafePointer, reflect.Interface, reflect.Invalid:
		return false
	default:
		return t.PkgPath() != ""
	}
}

// gobRegisterBoundaryType registers t if a value of it behind an interface
// needs it. A failed registration is NOT cached as done (see
// tryGobRegisterVal). Called under gobRegMu.
func gobRegisterBoundaryType(t reflect.Type) {
	if gobRegistered[t] || !gobBoundaryNeedsRegister(t) {
		return
	}
	if tryGobRegisterVal(reflect.Zero(t).Interface()) {
		gobRegistered[t] = true
	}
}

// GobRegisterTypeGraph walks a TYPE definition tree (not a value) and
// registers every concrete Sky wrapper instantiation it finds. Unlike
// the value-walker, this catches SkyMaybe[User_R] even when the init
// model has Nothing (which is SkyMaybe[any]{Tag:1} at runtime).
func GobRegisterTypeGraph(root reflect.Type) {
	gobRegMu.Lock()
	defer gobRegMu.Unlock()
	seen := map[reflect.Type]bool{}
	walkGobType(root, seen)
}

// RegisterSkyGobTypes registers a whole-binary list of Sky-minted zero-values
// (every record-alias struct + ADT constructor struct + generated enum) with
// gob, and the Go type of every payload field of a `rt.SkyADT` constructor the
// program has (given as a nil pointer, `(*[]rt.T3[string, string, string])(nil)`,
// because an enum or an interface has no `T{}` form). A SkyADT keeps its payload
// in `Fields []any`, so that payload is behind an interface and its static type
// is not on the model's type graph. Each entry's own type (pointer removed) is
// registered whatever its kind, then its type graph is walked. So a session
// that stores one of these in an `any`-typed Model field both ENCODES and, after
// a process restart, DECODES. The compiler emits this into main.go's boot so
// EVERY process has the registration independent of the init value's reachable
// type graph — an `any` field that is nil at init hides its future concrete type
// from the boot walk (its static type is interface{}), and gob's name→type
// registry is process-local, so the decoding process must have registered the
// type itself. Idempotent + nil-safe; walks each value's full type graph under
// the shared gob mutex, and (via tryGobRegisterVal) never caches a failed
// registration.
func RegisterSkyGobTypes(vals []any) {
	gobRegMu.Lock()
	defer gobRegMu.Unlock()
	seen := map[reflect.Type]bool{}
	for _, v := range vals {
		if v == nil {
			continue
		}
		t := reflect.TypeOf(v)
		for t.Kind() == reflect.Ptr {
			t = t.Elem()
		}
		gobRegisterBoundaryType(t)
		walkGobType(t, seen)
	}
}

// tryGobRegisterVal registers v's type with gob, recovering from gob.Register's
// panic (a conflicting name→type, or an unnamed type). Returns true ONLY if
// registration succeeded. Callers must set their `gobRegistered[t]` dedup flag
// on true only — otherwise a panicked (failed) registration gets cached as
// "done", so the type is never actually registered, every later encodeSession
// that names it fails, and the session silently drops to memory-only. Must be
// called under gobRegMu (gob.Register mutates a process-global registry and is
// not concurrent-safe).
func tryGobRegisterVal(v any) (ok bool) {
	defer func() {
		if r := recover(); r != nil {
			ok = false
		}
	}()
	gob.Register(v)
	return true
}

func walkGobType(t reflect.Type, seen map[reflect.Type]bool) {
	StackGuard()
	for t.Kind() == reflect.Ptr {
		t = t.Elem()
	}
	if seen[t] {
		return
	}
	seen[t] = true

	if isSkyWrapperType(t) && !gobRegistered[t] {
		if tryGobRegisterVal(reflect.Zero(t).Interface()) {
			gobRegistered[t] = true
		}
	}

	if t.PkgPath() != "" && t.Kind() == reflect.Struct && !gobRegistered[t] {
		if tryGobRegisterVal(reflect.Zero(t).Interface()) {
			gobRegistered[t] = true
		}
	}

	switch t.Kind() {
	case reflect.Struct:
		for i := 0; i < t.NumField(); i++ {
			walkGobType(t.Field(i).Type, seen)
		}
	case reflect.Slice, reflect.Array:
		walkGobType(t.Elem(), seen)
	case reflect.Map:
		walkGobType(t.Key(), seen)
		walkGobType(t.Elem(), seen)
	}
}

func isSkyWrapperType(t reflect.Type) bool {
	name := t.Name()
	return strings.HasPrefix(name, "SkyMaybe[") ||
		strings.HasPrefix(name, "SkyResult[") ||
		strings.HasPrefix(name, "SkyTuple2[") ||
		strings.HasPrefix(name, "SkyTuple3[") ||
		strings.HasPrefix(name, "SkyTask[")
}

// Audit P2-5: pre-register the Sky-canonical container types so
// gob can encode them at an `any` interface boundary. Without
// these, encoding a `map[string]any` top-level model (the typical
// Sky.Live shape pre-typed-codegen) fails with "gob: type not
// registered for interface: map[string]interface {}".
func init() {
	// SkyADT is a runtime carrier, including builtin Decimal/Money values.
	// A static any field hides it from the generated model-type boot walk;
	// registering only while encoding cannot restore a fresh process's session.
	gob.Register(SkyADT{})
	gob.Register(map[string]any{})
	gob.Register([]any{})
	gob.Register(SkyMaybe[any]{})
	gob.Register(SkyResult[any, any]{})
	gob.Register(SkyTuple2{})
	gob.Register(SkyTuple3{})
}

func walkGob(v reflect.Value) {
	walkGobSeen(v, make(map[uintptr]bool, 16), 0)
}

// walkGobSeen registers every concrete type the value holds behind an
// interface. Called under gobRegMu.
//
// It walks each INSTANCE of a type that can hold an interface, not just the
// first instance of each type. The walk used to skip any struct TYPE it had
// already seen, which is wrong for the runtime's generic carriers: the outer
// `Money` and the inner `Decimal__Internal` box are both SkyADT, so the second
// was skipped and the decimal.Decimal in its `Fields []any` was never
// registered — a model holding a Money could not be stored by any DB-backed
// session store. A struct type with NO interface anywhere in its type graph
// needs no per-instance walk (its field types are static, and gob only needs
// registration at an interface boundary), so that case still returns at once
// and a list of 10,000 plain records costs one type check each.
//
// Cycles: Sky values are immutable trees, but a model may carry an opaque FFI
// handle (`*sql.DB`, an SDK client) whose internals form pointer cycles. Each
// pointer / map / slice backing array is visited once, and the depth cap
// stays as a backstop.
func walkGobSeen(v reflect.Value, seenRefs map[uintptr]bool, depth int) {
	StackGuard()
	if !v.IsValid() || depth > 64 {
		return
	}
	switch v.Kind() {
	case reflect.Interface:
		if !v.IsNil() {
			// The dynamic type behind the interface is what gob must know,
			// whatever its kind: an unnamed slice or map in a SkyADT's
			// Fields as much as a named struct.
			gobRegisterBoundaryType(v.Elem().Type())
			walkGobSeen(v.Elem(), seenRefs, depth+1)
		}
	case reflect.Ptr:
		if v.IsNil() || seenRefs[v.Pointer()] {
			return
		}
		seenRefs[v.Pointer()] = true
		walkGobSeen(v.Elem(), seenRefs, depth+1)
	case reflect.Struct:
		t := v.Type()
		if t.PkgPath() != "" && !gobRegistered[t] {
			if tryGobRegisterVal(reflect.New(t).Elem().Interface()) {
				gobRegistered[t] = true
			}
		}
		// A Dict or a Set encodes itself (GobEncode); what gob needs
		// registered are the values it holds.
		if d, ok := reflectDictOf(v); ok {
			d.dictRangeAny(func(_ string, x any) bool {
				// A `SkyDict[any]` value is behind an interface.
				if x != nil {
					gobRegisterBoundaryType(reflect.TypeOf(x))
				}
				walkGobSeen(reflect.ValueOf(x), seenRefs, depth+1)
				return true
			})
			return
		}
		if !gobTypeHoldsInterface(t) {
			return
		}
		for i := 0; i < v.NumField(); i++ {
			walkGobSeen(v.Field(i), seenRefs, depth+1)
		}
	case reflect.Slice:
		if v.Len() == 0 || !gobTypeHoldsInterface(v.Type().Elem()) {
			return
		}
		if seenRefs[v.Pointer()] {
			return
		}
		seenRefs[v.Pointer()] = true
		for i := 0; i < v.Len(); i++ {
			walkGobSeen(v.Index(i), seenRefs, depth+1)
		}
	case reflect.Array:
		if !gobTypeHoldsInterface(v.Type().Elem()) {
			return
		}
		for i := 0; i < v.Len(); i++ {
			walkGobSeen(v.Index(i), seenRefs, depth+1)
		}
	case reflect.Map:
		if v.IsNil() || !gobTypeHoldsInterface(v.Type().Elem()) || seenRefs[v.Pointer()] {
			return
		}
		seenRefs[v.Pointer()] = true
		it := v.MapRange()
		for it.Next() {
			walkGobSeen(it.Value(), seenRefs, depth+1)
		}
	}
}

// gobHoldsIface caches gobTypeHoldsInterface. Guarded by gobRegMu (every
// caller walks under it).
var gobHoldsIface = map[reflect.Type]bool{}

// gobTypeHoldsInterface reports whether a value of type t can hold an
// interface value anywhere inside it — the only place gob needs a concrete
// type registered. Only a top-level answer is cached: a result computed while
// a recursive type was still in progress is not final.
func gobTypeHoldsInterface(t reflect.Type) bool {
	if r, ok := gobHoldsIface[t]; ok {
		return r
	}
	r := gobHoldsIfaceWalk(t, map[reflect.Type]bool{})
	gobHoldsIface[t] = r
	return r
}

func gobHoldsIfaceWalk(t reflect.Type, visiting map[reflect.Type]bool) bool {
	StackGuard()
	if r, ok := gobHoldsIface[t]; ok {
		return r
	}
	if visiting[t] {
		return false // the cycle itself adds nothing; its other fields decide
	}
	visiting[t] = true
	switch t.Kind() {
	case reflect.Interface:
		return true
	case reflect.Ptr, reflect.Slice, reflect.Array:
		return gobHoldsIfaceWalk(t.Elem(), visiting)
	case reflect.Map:
		return gobHoldsIfaceWalk(t.Key(), visiting) || gobHoldsIfaceWalk(t.Elem(), visiting)
	case reflect.Struct:
		for i := 0; i < t.NumField(); i++ {
			if gobHoldsIfaceWalk(t.Field(i).Type, visiting) {
				return true
			}
		}
	}
	return false
}

func cryptoRandRead(b []byte) (int, error) { return crand.Read(b) }
func urlBase64(b []byte) string            { return base64.RawURLEncoding.EncodeToString(b) }

// logOnce: emit a log message at most once per key across the process
// lifetime. Used to avoid log spam when a per-session operation fails
// repeatedly (one message on first keystroke is enough).
var (
	logOnceMu   sync.Mutex
	logOnceKeys = map[string]bool{}
)

func logOnce(key string, fn func()) {
	logOnceMu.Lock()
	seen := logOnceKeys[key]
	if !seen {
		logOnceKeys[key] = true
	}
	logOnceMu.Unlock()
	if !seen {
		fn()
	}
}

// reportSessionSaveFailure is the ONE place a durable session store decides how
// loudly a failed write is reported. All three backends route here, and
// `TestEverySessionStoreReportsSaveFailuresThroughTheBoundedPath` holds them to
// it — only the SQLite path can be driven end-to-end by a unit test, so the
// other two are held by reachability rather than by hope.
//
// TWO STATES, and the whole point is that they are not the same event.
//
// `closed` is true only after the shutdown RELEASE phase has closed the store,
// which is a single fact about a process that is on its way out. Every handler
// goroutine still in flight across `srv.Close()` then arrives here with the same
// news, and a bare log line per arrival put one `failed to save session` in the
// log per draining session — a burst, in the last second of a deploy, that reads
// to whoever is watching exactly like the data loss it is NOT. (It is not: `Set`
// is synchronous, so every session written before the close is on disk, and the
// write that failed here was going to die with the process either way. That is
// asserted, not assumed, in live_store_late_write_test.go.) One line, naming the
// cause, is the whole of the information.
//
// `closed` false is ordinary operation — a full disk, a revoked permission, a
// Postgres gone away — and there the repetition IS the signal: a store failing
// every write is a different event from a store that failed one, and a bound
// that leaked into this branch would trade a burst of shutdown noise for a blind
// spot in production. So this branch is unchanged and logs every time.
func reportSessionSaveFailure(kind, sid string, closed bool, err error) {
	StackGuard()
	if closed {
		logOnce("late-write-"+kind, func() {
			log.Printf("[sky.live] %s: session %s was not saved — the store was closed by the "+
				"shutdown release phase (%v). The process is terminating and this write would "+
				"not have outlived it; sessions written before the close are durable. Further "+
				"late writes on this store are not logged.", kind, sid, err)
		})
		return
	}
	log.Printf("[sky.live] %s: failed to save session %s: %v", kind, sid, err)
}

// stringField: read a named record field and return its string form, or
// "" when the field is absent / nil.
//
// Audit P3-4: used for Live app config (Store backend name, StorePath).
// Sky type system guarantees these are String at the source level; we
// still fall back to %v if the boundary hands us a non-string so a
// mis-encoded config surfaces as a visibly-wrong path rather than a
// runtime panic. No secret material flows here.
func stringField(cfg any, name string) string {
	v := fieldOrNil(cfg, name)
	if v == nil {
		return ""
	}
	if s, ok := v.(string); ok {
		return s
	}
	return fmt.Sprintf("%v", stackShallow(v))
}

// parseTTL — take the first parseable of an ordered list of candidate layer
// values, else `def`. Each layer accepts EITHER a Go-duration string
// ("30m", "24h", "1h30m") OR a bare integer interpreted as seconds.
// Empty or unparseable values fall through to the next layer.
//
// The ORDER of `vals` is not this function's business and never was: it is
// `configLayers` (live_config_precedence.go) that decides which layer outranks
// which, for every Sky.Live setting at once. This used to take `(envVal,
// tomlVal)` positionally, which quietly made the parser the place the
// precedence lived — and made `live.ttl`'s order impossible to change without
// editing a function whose name says it only parses.
//
// History: the pre-fix implementation read only the env var AND
// accepted only bare-integer seconds via strconv.Atoi.  So both
// `SKY_LIVE_TTL=24h` AND any `ttl = "24h"` in sky.toml's [live]
// section silently fell back to the 30-minute default — at odds
// with the documented `30m`-style default in CLAUDE.md.  This
// helper makes the documented shape the canonical one while
// preserving bare-integer-seconds for backward compatibility.
func parseTTL(vals []string, def time.Duration) time.Duration {
	for _, raw := range vals {
		s := strings.TrimSpace(raw)
		if s == "" {
			continue
		}
		// Duration-string form first (more specific — "24h" parses
		// as duration, NOT as the integer 24).
		if d, err := time.ParseDuration(s); err == nil && d > 0 {
			return d
		}
		// Bare-integer fallback — interpreted as seconds.
		if secs, err := strconv.Atoi(s); err == nil && secs > 0 {
			return time.Duration(secs) * time.Second
		}
		// Unparseable at this layer — fall through to the next.
	}
	return def
}

// slidingCookieMaxAgeSeconds — the browser Max-Age for a cookie that guards a
// SLIDING server-side session.
//
// The invariant: a cookie must never expire while the session it identifies is
// still alive. Sky.Live sessions slide WITHOUT BOUND — every store Get/Set
// touches lastSeen, and so does the SSE heartbeat (handleSSE, every
// sseHeartbeatInterval), so a tab sitting IDLE with an open SSE keeps its
// server session alive indefinitely. The browser cookie, by contrast, is only
// re-issued on a full page GET (sessionIDNamed) or an event POST (handleEvent)
// — neither of which happens while the tab is idle. There is no third
// mechanism: an SSE stream's headers are written once, at connect, so the
// heartbeat physically cannot re-issue a cookie mid-stream.
//
// Keying Max-Age to the session TTL therefore breaks exactly the case the
// sliding TTL exists to support. With ttl=30m, a tab idle 31m under a live SSE
// has a server session that is demonstrably ALIVE and a browser that has
// silently dropped its cookie. The next click POSTs with no cookie,
// boundSessionID fails, writeSessionLost returns X-Sky-Status: session-lost,
// the client hard-reloads, and the user's Model (cart / auth / half-filled
// form) is gone. That is the "idle 20-30min → disconnected → refresh fixes it"
// incident. It was reported and fixed once for the __sky_csrf cookie (bug #11)
// and left unfixed on the sky_sid cookie __sky_csrf guards — the SAME defect,
// one layer down, so the gate that caught the 403 then caught the session-lost.
//
// Neither cookie's LIFETIME is a security control:
//   - sky_sid is an opaque 128-bit random handle, HttpOnly. The session's real
//     expiry is enforced SERVER-side by the store's TTL reap; presenting a sid
//     whose session was reaped yields writeSessionLost → the client re-mints.
//     A cookie that outlives its session is therefore inert, and that path is
//     already the designed, tested recovery.
//   - __sky_csrf's security is the cookie==header double-submit match, not a
//     short cookie lifetime.
//
// So both use a long fixed floor decoupled from the session TTL, never below a
// longer configured TTL.
func slidingCookieMaxAgeSeconds(ttl time.Duration) int {
	const floorSeconds = 30 * 24 * 3600 // 30 days — outlives any realistic idle-slide
	if s := int(ttl.Seconds()); s > floorSeconds {
		return s
	}
	return floorSeconds
}

// parseIdleEvict — take the first parseable of an ordered list of candidate
// layer values, mirroring parseTTL's duration/seconds parsing and, through the
// shared `configLayers`, its precedence. Differs in ONE way: an EXPLICIT
// "0" / "off" / "none" / "disable(d)" returns 0 (idle-evict OFF — fall back to
// the classic all-within-TTL memCache), whereas parseTTL would treat 0 as
// unparseable and fall through to the default. This lets an operator turn the
// feature off via SKY_LIVE_IDLE_EVICT=0.
func parseIdleEvict(vals []string, def time.Duration) time.Duration {
	for _, raw := range vals {
		s := strings.TrimSpace(raw)
		if s == "" {
			continue
		}
		switch strings.ToLower(s) {
		case "0", "off", "none", "disable", "disabled":
			return 0
		}
		if d, err := time.ParseDuration(s); err == nil && d > 0 {
			return d
		}
		if secs, err := strconv.Atoi(s); err == nil && secs > 0 {
			return time.Duration(secs) * time.Second
		}
		// Unparseable at this layer — fall through to the next.
	}
	return def
}

// defaultIdleEvict — the tiered-session-cache idle-evict default (5m). A
// session with no active SSE that hasn't been touched for this long is dropped
// from a durable store's in-RAM memCache (blob kept on disk to the full TTL).
const defaultIdleEvict = 5 * time.Minute

// SessionStore: common interface for the three backends. The runtime
// reads/writes via `Get`, `Set`, `Delete`, and generates IDs via
// `NewID`. Callers are responsible for per-session locking (the runtime
// uses a SessionLocker to serialise event handling + SSE writes).
//
// Cycle 3 P46 (pub/sub) — SessionStore also exposes a Broker accessor.
// The v0.15.x default impl returns an in-process *topicRegistry shared
// across all sessions on the app; v0.16+ cross-process backends (Redis
// Pub/Sub, Cloud Pub/Sub, Postgres LISTEN/NOTIFY, NATS JetStream — see
// docs/skylive/pubsub-design.md §11.2.5) override Broker() to return
// their own implementation. The Broker interface lives in
// runtime-go/rt/live_topics.go.
type SessionStore interface {
	Get(sid string) (*liveSession, bool)
	Set(sid string, sess *liveSession)
	Delete(sid string)
	NewID() string
	// Close tears the store down: it stops the background cleanup /
	// idle-evict goroutines and releases the backing handle.
	//
	// IDEMPOTENT. Close has more than one plausible caller — a shutdown
	// hook, an explicit teardown in the app that owns the store, a test
	// harness swapping a store out — and a teardown method that panics
	// the second time it is called is a process kill in the window where
	// the process is supposed to be exiting cleanly. Every backend gates
	// its channel close behind a sync.Once and returns the FIRST close's
	// error to every caller. `TestSessionStoreCloseIsIdempotent` proves
	// the behaviour and `TestLiveStoreClosesLifecycleChannelsUnderOnce`
	// proves no future backend can drop the guard.
	Close() error
	// Broker returns the pub/sub broker bound to this store. v0.15.x
	// default: in-process *topicRegistry. Future cross-process
	// backends override.
	Broker() Broker
	// Ping reports store health for /_sky/readyz. Durable backends ping
	// the underlying DB/client (a dead backend → readyz 503 so the
	// orchestrator stops routing to a broken replica); the in-memory
	// store is always healthy and returns nil. Wired in chooseStore via
	// RegisterReadinessProbe — the fix for the "readyz lies while the
	// store is down / silently fell back to memory" class.
	Ping() error

	// Session-id rotation (live_session_rotation.go, live_store_rotation.go).
	//
	// rekeySession moves the live session object from oldSid to newSid
	// WITHOUT tearing it down (Delete would markDone it and end its SSE
	// connections). The caller holds sess.mu and sess.storeMu.
	rekeySession(oldSid, newSid string, sess *liveSession)
	// putAlias records what became of a retired id (moved, or ended). It
	// lives as long as a session would, in the store itself, so every
	// replica sharing the store resolves it.
	putAlias(oldSid string, a sessionAlias)
	// getAlias reads a retired id's record.
	getAlias(oldSid string) (sessionAlias, bool)
	// putAliasUntil is putAlias with an explicit expiry, and it returns the
	// write error. The Sky.Spa sign-out record (spa_session_revocation.go)
	// must outlive the store TTL: it lives as long as the signed token it
	// ends, and the caller must know when the record was not written.
	putAliasUntil(oldSid string, a sessionAlias, exp time.Time) error
	// lookupAlias is getAlias that tells "no record" (false, nil) apart from
	// "the store could not answer" (an error), so a check that must fail
	// closed can do so.
	lookupAlias(oldSid string) (sessionAlias, bool, error)
}

// ═════════════════════════════════════════════════════════════════════
// Memory store — default; in-process, lost on restart.
// ═════════════════════════════════════════════════════════════════════

type memoryStore struct {
	mu       sync.RWMutex
	sessions map[string]*liveSession
	// aliases — retired session ids (live_store_rotation.go). Under mu.
	aliases map[string]memAlias
	// states — per-session state records (session_state_store.go). Under mu.
	states map[string]memState
	// pageVersions — Sky.Spa signed-value version records
	// (spa_version_record.go). Under mu.
	pageVersions map[string]memState
	// pageSids — per signed session, the keys of its version records
	// (the per-session page bound, spa_version_record.go). Under mu.
	pageSids map[string]map[string]struct{}
	ttl      time.Duration
	stop     chan struct{}
	// closeOnce guards `stop` so a second Close cannot panic. Same
	// mechanism as jobs.Worker.Stop. See SessionStore.Close.
	closeOnce sync.Once
	// broker — pub/sub registry. Cycle 3 P46. Default in-process
	// *topicRegistry; future cross-process tiers swap the pointer.
	// Stored as the Broker interface so test fixtures + memory-store
	// alternatives slot in via the SAME field.
	broker Broker
	// reserved — slots the session cap (conn_caps.go) holds for sessions
	// being created. Under mu.
	reserved int
}

func newMemoryStore(ttl time.Duration) *memoryStore {
	s := &memoryStore{
		sessions: map[string]*liveSession{},
		ttl:      ttl,
		stop:     make(chan struct{}),
		broker:   newTopicRegistry(0),
	}
	go s.cleanupLoop()
	return s
}

func (s *memoryStore) Broker() Broker { return s.broker }

// Ping — the in-memory store is always healthy.
func (s *memoryStore) Ping() error { return nil }

// sessionPresence is the optional "is this id a session" check of a store.
// A durable store answers it from its memory cache or with a one-row query,
// without decoding the session (no model load). The admission hook uses it
// (liveAdmissionSession).
type sessionPresence interface {
	Has(sid string) bool
}

// storeHasSession reports whether the store holds sid: through Has when the
// store implements it, else through Get (the memory store, whose Get is a
// map read).
func storeHasSession(st SessionStore, sid string) bool {
	if sid == "" || st == nil {
		return false
	}
	if p, ok := st.(sessionPresence); ok {
		return p.Has(sid)
	}
	_, ok := st.Get(sid)
	return ok
}

func (s *memoryStore) Get(sid string) (*liveSession, bool) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	sess, ok := s.sessions[sid]
	if ok {
		// Task #326: atomic.Int64 store keeps Get race-free under the
		// RLock-only gate. Two concurrent Get calls used to race on the
		// `sess.lastSeen` struct field (visible under `go test -race
		// -run TestConcurrentEventsSerialise`); the atomic field
		// closes that without escalating Get to a write lock.
		sess.touchLastSeen()
	}
	return sess, ok
}

func (s *memoryStore) Set(sid string, sess *liveSession) {
	// Never re-insert an evicted (corpse) pointer — mirrors the durable
	// stores' guard (sqliteStore.Set fix #2). A revocation eviction sets
	// `evicted` before Delete; a late async dispatch's Set (handleEvent,
	// runPerformBody, a tick) that raced the evict must NOT resurrect the
	// markDone'd session into the live map.
	if sess.evicted.Load() {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if sess.evicted.Load() {
		return // re-check under the lock — mutually exclusive with the evict
	}
	if sess.quietWrite.Load() {
		// A quiet write (a server tick, a Cmd.perform result) updates a
		// session the store holds and never creates one. Checked under the
		// lock the reaper holds, so a tick that races the reap cannot put
		// the expired session back.
		if _, held := s.sessions[sid]; !held {
			return
		}
	}
	touchUnlessQuiet(sess)
	s.sessions[sid] = sess
	// A new session gives back its cap slot under the lock that inserts it,
	// so it never counts as a session and a reservation at once.
	if slot := sess.capSlot.Swap(nil); slot != nil && slot.s == s {
		slot.consumeLocked()
	}
}

// touchUnlessQuiet slides the session's TTL on a store write, unless the write
// is a quiet one (liveSession.quietWrite): a model change the server made on
// its own is not activity.
func touchUnlessQuiet(sess *liveSession) {
	if !sess.quietWrite.Load() {
		sess.touchLastSeen()
	}
}

// quietExpiry is the key expiry of a store with native per-key TTL (redis):
// the full TTL for a write the client caused, what is left of it for a quiet
// one, so a quiet write never extends the session.
func quietExpiry(sess *liveSession, ttl time.Duration) time.Duration {
	if !sess.quietWrite.Load() {
		return ttl
	}
	left := ttl - time.Since(sess.lastSeenTime())
	if left < time.Second {
		return time.Second
	}
	return left
}

func (s *memoryStore) Delete(sid string) {
	s.mu.Lock()
	sess := s.sessions[sid]
	delete(s.sessions, sid)
	s.mu.Unlock()
	// Cycle 3 P36 / Gap C4: signal terminal teardown OUTSIDE the
	// store lock so any Time.every / runPerformBody goroutine that
	// is currently blocked on `sess.mu` can resolve (close is
	// idempotent via doneOnce so concurrent Delete + cleanupLoop
	// can't double-close).
	if sess != nil {
		sess.markDone()
	}
}

func (s *memoryStore) NewID() string { return generateSkySessionID() }

func (s *memoryStore) Close() error {
	StackGuard()
	s.closeOnce.Do(func() { close(s.stop) })
	return nil
}

// cleanupLoop — the memory store's TTL reap. Same per-cycle recover as its two
// SQL siblings: this loop also evicts the pointers that own Time.every
// goroutines, so one panic here strands both the sessions and their tickers for
// the process lifetime.
func (s *memoryStore) cleanupLoop() {
	defer recoverGoroutine("memory session store cleanup")
	periodic.Every(periodic.Config{
		Name:     "live.session-cleanup.memory",
		Interval: cleanupIntervalFor(s.ttl),
		Stop:     s.stop,
		Report:   periodicReport,
		Work: func(now time.Time) error {
			// Cycle 3 P36 / Gap C4: collect expired sessions under
			// the lock, but signal their terminal teardown OUTSIDE
			// the lock — markDone is fast (a sync.Once gate + a
			// close on an unbuffered channel) but conceptually it
			// hands control to whatever goroutines are blocked on
			// `sess.done`, and we don't want to hold `s.mu` while
			// those resume.
			s.mu.Lock()
			var expired []*liveSession
			for id, sess := range s.sessions {
				if now.Sub(sess.lastSeenTime()) > s.ttl {
					expired = append(expired, sess)
					delete(s.sessions, id)
				}
			}
			s.reapAliasesLocked(now)
			s.reapStatesLocked(now)
			s.reapPageVersionsLocked(now)
			s.mu.Unlock()
			for _, sess := range expired {
				sess.markDone()
			}
			return nil
		},
	})
}

// ═════════════════════════════════════════════════════════════════════
// SQLite store — persistent sessions on disk, zero-op setup.
// Uses modernc.org/sqlite (pure Go, no CGO).
// ═════════════════════════════════════════════════════════════════════

type sqliteStore struct {
	db   *sql.DB
	ttl  time.Duration
	stop chan struct{}
	// closeOnce + closeErr make Close idempotent: the channel is closed
	// once and every caller gets the FIRST db.Close()'s verdict, not a
	// panic and not a second driver-level error. See SessionStore.Close.
	closeOnce sync.Once
	closeErr  error
	// idleEvict — tiered-session-cache idle-evict window (0 disables). When
	// 0 < idleEvict < ttl, cleanupLoop drops a session's live memCache pointer
	// after this idle window with no active SSE while KEEPING its blob on disk
	// to the full ttl, and Get resurrects it from disk on the next access.
	// See docs/skylive/tiered-session-cache.md.
	idleEvict time.Duration
	// memCache is a pointer cache so sessions that fail to gob-encode
	// (anonymous struct types the Sky compiler emits for records) still
	// behave correctly within a single process. Restart forgets them,
	// which is the same trade-off the memoryStore makes.
	memMu    sync.RWMutex
	memCache map[string]*liveSession
	// broker — pub/sub registry. Cycle 3 P46.
	broker Broker
	// state — the per-session state table, created on first use
	// (session_state_store.go).
	state stateTable
	// pageV — the Sky.Spa signed-value version table, created on first use
	// (spa_version_record.go).
	pageV stateTable
}

func (s *sqliteStore) Broker() Broker { return s.broker }

// Ping — health-check the sqlite handle for /_sky/readyz.
func (s *sqliteStore) Ping() error {
	StackGuard()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	return s.db.PingContext(ctx)
}

func newSQLiteStore(path string, ttl, idleEvict time.Duration) (*sqliteStore, error) {
	db, err := sql.Open("sqlite", path)
	if err != nil {
		return nil, err
	}
	// SQLite concurrency defaults — the same three-part config Db.connect
	// applies (v0.17.10). WITHOUT these the session store was fragile under
	// the Sky.Live load pattern: every request reads + writes the session, so
	// the default unbounded pool opened many modernc connections against one
	// WAL file. Under navigation load those contend on the WAL writer lock and
	// stall (the "page transition hangs" symptom); at open time a lock held by
	// a still-exiting previous process surfaced as the bare `unable to open
	// database file (14)` and dropped the WHOLE store to memory, silently
	// losing session persistence.
	//
	//   MaxOpenConns=1 — SQLite has a single global writer; serialising on one
	//   connection removes the multi-conn WAL contention entirely.
	//   busy_timeout=5000 — wait out a transient lock (fast restart, a
	//   concurrent write) instead of erroring immediately.
	//   synchronous=NORMAL — safe under WAL, cheaper commits.
	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)
	for _, pragma := range []string{
		"PRAGMA busy_timeout=5000",
		"PRAGMA journal_mode=WAL",
		"PRAGMA synchronous=NORMAL",
	} {
		if _, pErr := db.Exec(pragma); pErr != nil {
			// A PRAGMA failure must NOT nuke the whole store — a path that
			// rejects WAL (NFS/SMB, :memory:) still works in rollback-journal
			// mode. Warn and carry on; only a genuine open/CREATE failure below
			// falls back to memory.
			// rtWarn, not Log_warn: the kernel returns a Task (a `func() any`),
			// so as a bare statement this message was built and dropped. The
			// loop deliberately carries on, so that dead warning was the only
			// thing standing between an operator and a session store running
			// silently without the concurrency configuration above — the exact
			// configuration v0.17.10 added to stop it stalling under load.
			rtWarn("live session store: " + pragma + " failed: " + pErr.Error())
		}
	}
	if _, err := db.Exec(`
		CREATE TABLE IF NOT EXISTS sky_sessions (
			sid        TEXT PRIMARY KEY,
			blob       BLOB NOT NULL,
			last_seen  INTEGER NOT NULL
		)`); err != nil {
		db.Close()
		return nil, err
	}
	if _, err := db.Exec(qSqliteCreateAliases); err != nil {
		db.Close()
		return nil, err
	}
	s := &sqliteStore{
		db:        db,
		ttl:       ttl,
		idleEvict: idleEvict,
		stop:      make(chan struct{}),
		memCache:  map[string]*liveSession{},
		broker:    newTopicRegistry(0),
	}
	go s.cleanupLoop()
	return s, nil
}

// Has reports whether the store holds sid, without decoding it.
func (s *sqliteStore) Has(sid string) bool {
	s.memMu.RLock()
	_, ok := s.memCache[sid]
	s.memMu.RUnlock()
	if ok {
		return true
	}
	var one int
	return s.db.QueryRow(`SELECT 1 FROM sky_sessions WHERE sid = ?`, sid).Scan(&one) == nil
}

func (s *sqliteStore) Get(sid string) (*liveSession, bool) {
	// Memory cache hit: current-process sessions we couldn't encode.
	//
	// fix #4: touch lastSeen INSIDE the RLock (was: RUnlock then touch). The
	// touch must be mutually exclusive with the idle-evict re-check — fix #1's
	// re-validate-under-memMu.Lock is what makes it airtight, but keeping the
	// touch under the RLock closes the "read observes the pointer, evict pass
	// then deletes, read returns a corpse" window at the store boundary.
	s.memMu.RLock()
	if sess, ok := s.memCache[sid]; ok {
		// L4: a read slides the TTL, matching memoryStore.Get. Without this,
		// only writes (events) kept a DB-backed session alive, so a read-heavy
		// idle session (dashboard, SSE-only) got evicted under a live view.
		sess.touchLastSeen()
		s.memMu.RUnlock()
		return sess, true
	}
	s.memMu.RUnlock()
	var blob []byte
	err := s.db.QueryRow(`SELECT blob FROM sky_sessions WHERE sid = ?`, sid).Scan(&blob)
	if err != nil {
		return nil, false
	}
	// Decode OFF-lock (before taking memMu) so a ~37KB gob decode doesn't
	// serialize every other memMu reader/writer behind it.
	sess, err := decodeSession(blob)
	if err != nil {
		log.Printf("[sky.live] sqlite: failed to decode session %s: %v", sid, err)
		return nil, false
	}
	// fix #7: touch to NOW — decodeSession seeds lastSeen from the (stale)
	// blob, so a resurrect that skipped this would be born-idle and get
	// re-evicted on the very next tick (thrash).
	sess.touchLastSeen()
	// Single-flight re-insert (fix #1 / G1): the first caller inserts the
	// decoded pointer; a concurrent caller that resurrected first wins and we
	// use ITS pointer — two concurrent Gets for an evicted session share ONE
	// live pointer, never two split-brain copies each spawning goroutines.
	s.memMu.Lock()
	if existing, ok := s.memCache[sid]; ok {
		s.memMu.Unlock()
		existing.touchLastSeen()
		return existing, true
	}
	s.memCache[sid] = sess
	s.memMu.Unlock()
	// Touch last_seen on disk so the TTL reap doesn't delete the blob under a
	// freshly-resurrected session.
	reportSessionWriteError("live.session-touch.sqlite", sid,
		execIgnoringRows(s.db, `UPDATE sky_sessions SET last_seen = ? WHERE sid = ?`,
			sess.lastSeenTime().Unix(), sid))
	return sess, true
}

func (s *sqliteStore) Set(sid string, sess *liveSession) {
	StackGuard()
	// fix #2: never re-insert an evicted (corpse) pointer. An abandoned
	// session's late async result (runPerformBody / Time.every tick /
	// subscriber dispatch) arriving after the idle-evict pass markDone'd this
	// pointer must be DROPPED — resurrecting the corpse into memCache would
	// split-brain against the fresh pointer a later Get decodes from disk.
	if sess.evicted.Load() {
		return
	}
	// Task #326: atomic.Int64 store — safe to write from any goroutine
	// without holding s.memMu (sibling memCache readers under RLock no
	// longer race on the field).
	touchUnlessQuiet(sess)
	// Always keep the live pointer in memory so intra-process requests
	// find the session even when the value isn't gob-encodable.
	s.memMu.Lock()
	if sess.evicted.Load() {
		// Re-check under memMu (fix #2 TOCTOU): the idle-evict pass sets
		// `evicted` UNDER memMu.Lock, so a Set that passed the pre-lock atomic
		// check can still race the evict and re-insert the markDone'd corpse.
		// Re-checking here — mutually exclusive with the evict's set+delete —
		// closes it: the corpse never re-enters memCache.
		s.memMu.Unlock()
		return
	}
	s.memCache[sid] = sess
	s.memMu.Unlock()
	blob, err := encodeSession(sess)
	if err != nil {
		// Log ONCE per session (not every event) — the alternative is
		// spamming logs for every onInput keystroke.
		telemetry.Default().Inc("sky_live_session_encode_fail_total", map[string]string{"store": "sqlite"})
		logOnce("sqlite-encode-"+sid, func() {
			log.Printf("[sky.live] sqlite: session %s not persistable (%v); using in-memory fallback", sid, err)
		})
		return
	}
	_, err = s.db.Exec(`
		INSERT INTO sky_sessions (sid, blob, last_seen) VALUES (?, ?, ?)
		ON CONFLICT(sid) DO UPDATE SET blob=excluded.blob, last_seen=excluded.last_seen`,
		sid, blob, sess.lastSeenTime().Unix())
	if err != nil {
		reportSessionSaveFailure("sqlite", sid, s.isClosed(), err)
	}
}

// isClosed reports whether the release phase has already closed this store.
//
// Read off `stop`, which `Close` closes BEFORE `db.Close()`, so a Set racing the
// close either sees the store open and gets a real error, or sees it closed —
// never sees it open after the handle is gone. Non-blocking, no new field, no
// lock on the write path.
func (s *sqliteStore) isClosed() bool {
	select {
	case <-s.stop:
		return true
	default:
		return false
	}
}

func (s *sqliteStore) Delete(sid string) {
	s.memMu.Lock()
	sess := s.memCache[sid]
	delete(s.memCache, sid)
	s.memMu.Unlock()
	// Cycle 3 P36 / Gap C4: signal terminal teardown for the in-memory
	// pointer so any subscription goroutine bound to it exits. The
	// blob in SQLite owns no goroutines (it's just a checkpoint), so
	// only the live pointer needs the signal.
	if sess != nil {
		sess.markDone()
	}
	reportSessionWriteError("live.session-delete.sqlite", sid,
		execIgnoringRows(s.db, `DELETE FROM sky_sessions WHERE sid = ?`, sid))
}

func (s *sqliteStore) NewID() string { return generateSkySessionID() }

func (s *sqliteStore) Close() error {
	StackGuard()
	s.closeOnce.Do(func() {
		close(s.stop)
		s.closeErr = s.db.Close()
	})
	return s.closeErr
}

// idleEvictPass performs one tiered-session-cache idle-evict sweep over a
// durable store's memCache (see docs/skylive/tiered-session-cache.md). It is
// store-agnostic: `persist` writes a FRESH blob + last_seen for one candidate
// to the backing store, and is invoked OUTSIDE both memMu and sess.mu.
//
// Lock-order invariant (grill fix #3): at most ONE of {memMu, sess.mu} is ever
// held at a time. encodeSession runs under sess.mu with memMu released;
// markDone runs with BOTH released. The only nested acquisition is
// memMu → sseConnMu (via hasSSEConnOtherThan in the re-check), which is acyclic
// (sseConnMu is a leaf lock, never taken before memMu anywhere).
//
// Race safety:
//   - fix #1 (evict vs in-flight Get / SSE-connect): the candidate is
//     re-validated (same pointer, still idle, still no SSE) under the SAME
//     memMu.Lock that deletes it. A Get that touched lastSeen, or an SSE that
//     registered, in the snapshot→delete window flips the re-check → no evict.
//   - fix #5 (stale-blob overwrite): the pre-evict persist is only "the final
//     word" when the re-check PASSES, and the re-check passing implies NO
//     Set/dispatch touched lastSeen since `now` (every mutation touches it) —
//     so no concurrent disk write exists to clobber. A persist that DID race a
//     dispatch is followed by a failed re-check (session stays live) and the
//     live session's next Set corrects the disk blob.
//   - fix #6 (encode-fail): a session whose model can't gob-encode is the
//     memCache-ONLY copy; it is NEVER evicted (kept to the full TTL).
//   - fix #8 (fresh last_seen at evict): persist re-arms the disk row's
//     last_seen so the TTL reap doesn't delete a resurrectable blob.
func idleEvictPass(
	now time.Time,
	idleEvict time.Duration,
	memMu *sync.RWMutex,
	memCache map[string]*liveSession,
	persist func(sid string, blob []byte, lastSeenUnix int64),
) {
	idleCut := now.Add(-idleEvict)
	// Phase 1: snapshot candidates under RLock — idle AND no active SSE.
	memMu.RLock()
	type cand struct {
		sid  string
		sess *liveSession
	}
	var cands []cand
	for sid, sess := range memCache {
		if sess.lastSeenTime().Before(idleCut) && !sess.hasSSEConnOtherThan("") {
			cands = append(cands, cand{sid, sess})
		}
	}
	memMu.RUnlock()
	for _, c := range cands {
		// fix #6+#8: persist a FRESH blob under sess.mu BEFORE evicting;
		// skip on encode-fail (keep in memCache to the full TTL).
		c.sess.mu.Lock()
		blob, err := encodeSession(c.sess)
		ls := c.sess.lastSeenTime().Unix()
		c.sess.mu.Unlock()
		if err != nil {
			continue // encode-fail → keep in memCache to TTL (no evict)
		}
		// persist (disk write OUTSIDE memMu and sess.mu)
		// Session-id rotation: a session re-keyed since the snapshot above
		// must not be written back under its retired id. storeMu makes the
		// check and the write one step against the rotation's re-key.
		c.sess.storeMu.Lock()
		if cur := c.sess.currentSID(); cur != "" && cur != c.sid {
			c.sess.storeMu.Unlock()
			continue
		}
		persist(c.sid, blob, ls)
		c.sess.storeMu.Unlock()
		// fix #1: atomic re-check + delete under memMu.Lock (takes sseConnMu
		// via hasSSEConnOtherThan here — memMu→sseConnMu, acyclic; NO sess.mu,
		// NO markDone under memMu).
		var evict *liveSession
		memMu.Lock()
		if cur, ok := memCache[c.sid]; ok && cur == c.sess &&
			c.sess.lastSeenTime().Before(idleCut) && !c.sess.hasSSEConnOtherThan("") {
			c.sess.evicted.Store(true)
			delete(memCache, c.sid)
			evict = c.sess
		}
		memMu.Unlock()
		if evict != nil {
			evict.markDone() // fix #3: markDone OUTSIDE memMu
		}
	}
}

// liveStoreExecer is the one method the session-cleanup loop needs from its
// store. A narrow interface rather than *sql.DB so the regression gates can
// inject an Exec that panics or fails — the two behaviours the loop has to
// survive, and neither reachable through a real driver on demand.
type liveStoreExecer interface {
	Exec(query string, args ...any) (sql.Result, error)
}

// liveStoreCleanupInterval is the session-cleanup period.
//
// A CONST, and the loops take their interval as a PARAMETER rather than
// reading this directly, so the regression gates can drive several cycles in
// milliseconds — the defect is only visible ACROSS cycles, which is what made
// it invisible — without mutating process-wide state.
//
// It was briefly a `var` the gates reassigned, which is the shape the
// analytics pruner's interval still has. That works there because its loop
// starts once at init; here three stores start cleanup loops and the runtime's
// own tests start more, so a gate lowering the global raced every concurrent
// `runCleanupLoop` reading it. `go test -race ./rt/` reported the race, and
// only under the full suite — in isolation the gate passed.
const liveStoreCleanupInterval = 60 * time.Second

// cleanupIntervalFor is the reap period for a store whose sessions live ttl.
//
// It is liveStoreCleanupInterval, shortened to half the TTL for a TTL under two
// minutes (never under one second). A session is reaped at most one period
// after it expires, so with a fixed 60 s period a 2 s TTL kept every expired
// session, its Model and its Sub tickers alive for up to 31 times its TTL. The
// leak gate (docs/tooling/leak-gate.md) runs with a short TTL and asserts the
// goroutines and the heap return to baseline after the sessions expire.
func cleanupIntervalFor(ttl time.Duration) time.Duration {
	if ttl <= 0 || ttl/2 >= liveStoreCleanupInterval {
		return liveStoreCleanupInterval
	}
	if half := ttl / 2; half > time.Second {
		return half
	}
	return time.Second
}

// The session-cleanup statements, named so the gates assert on the exact
// string the loop executes rather than a copy that could drift.
const (
	qSqliteReapSessions   = `DELETE FROM sky_sessions WHERE last_seen < ?`
	qPostgresReapSessions = `DELETE FROM sky_sessions WHERE last_seen < $1`

	qSqlitePersistEvicted = `
				INSERT INTO sky_sessions (sid, blob, last_seen) VALUES (?, ?, ?)
				ON CONFLICT(sid) DO UPDATE SET blob=excluded.blob, last_seen=excluded.last_seen`
	qPostgresPersistEvicted = `
				INSERT INTO sky_sessions (sid, blob, last_seen) VALUES ($1, $2, $3)
				ON CONFLICT (sid) DO UPDATE SET blob = EXCLUDED.blob, last_seen = EXCLUDED.last_seen`
)

// execIgnoringRows runs a statement whose RowsAffected nobody needs and
// returns only its error.
//
// It exists so that "this write's row count is uninteresting" and "this
// write's failure is uninteresting" stop being the same line of Go.
// `_, _ = db.Exec(...)` says both at once, and only the first was ever meant:
// the second is what let a session store that could not write a single row
// look exactly like one that was working.
func execIgnoringRows(db liveStoreExecer, query string, args ...any) error {
	_, err := db.Exec(query, args...)
	return err
}

// reportSessionWriteError logs a failed session-store write. These sites sit
// on SessionStore interface methods that return nothing, so logging is the
// only channel available — but it is a channel, which is the whole point
// against a discarded error.
//
// A failure here is not cosmetic. A dropped `last_seen` touch means the TTL
// reap deletes a session that is actively in use; a dropped DELETE means a
// signed-out session's blob stays readable on disk.
func reportSessionWriteError(op, sid string, err error) {
	if err == nil {
		return
	}
	logStructured("warn", op+".failed",
		"detail", "a session-store write failed; session state on disk is now out of step with memory",
		"sid", sid,
		"error", err.Error())
}

// reapExpiredSessions deletes the session rows older than the cutoff and
// REPORTS what happened. Shared by both SQL stores so the two cannot drift.
func reapExpiredSessions(db liveStoreExecer, query string, cutoffUnix int64) error {
	if _, err := db.Exec(query, cutoffUnix); err != nil {
		return fmt.Errorf("reaping expired sessions: %w — sessions older than the "+
			"TTL are still on disk", err)
	}
	return nil
}

// evictExpiredFromCache drops the live pointers whose last_seen is before the
// cutoff and signals their terminal teardown. markDone runs OUTSIDE memMu.
func evictExpiredFromCache(memMu *sync.RWMutex, memCache map[string]*liveSession, cutoff time.Time) {
	memMu.Lock()
	var expired []*liveSession
	for sid, sess := range memCache {
		if sess.lastSeenTime().Before(cutoff) {
			expired = append(expired, sess)
			delete(memCache, sid)
		}
	}
	memMu.Unlock()
	for _, sess := range expired {
		sess.markDone()
	}
}

func (s *sqliteStore) cleanupLoop() {
	defer recoverGoroutine("sqlite session store cleanup")
	s.runCleanupLoop(s.db, cleanupIntervalFor(s.ttl))
}

// runCleanupLoop is the session-cleanup ticker, taking its execer as a
// parameter so the regression gate can drive the REAL loop with a database
// that fails or panics. See liveStoreExecer.
//
// The recover is per cycle (periodic.Every → periodic.Guard). This loop
// previously had none: one panic out of the driver ended it for the process
// lifetime, and because it also evicts the memCache pointers that OWN the
// Time.every goroutines, a dead cleanup loop means sessions never expire on
// disk AND their subscription goroutines run forever. It compounds with the
// Time.every defect rather than merely sitting beside it.
func (s *sqliteStore) runCleanupLoop(db liveStoreExecer, interval time.Duration) {
	periodic.Every(periodic.Config{
		Name:     "live.session-cleanup.sqlite",
		Interval: interval,
		Stop:     s.stop,
		Report:   periodicReport,
		Work:     func(now time.Time) error { return s.cleanupOnce(db, now) },
	})
}

// cleanupOnce is ONE cleanup cycle: reap expired rows on disk, evict the
// matching live pointers, then run the idle-evict pass.
//
// It RETURNS its error. `_, _ = s.db.Exec(...)` made a permissions failure, a
// locked database and a dropped table indistinguishable from a successful
// zero-row delete — a store that had never once reaped a session looked
// exactly like a healthy one, while sessions accumulated on disk forever.
//
// The reap failing does NOT skip the eviction work: the two halves fix
// different leaks (disk rows vs live goroutine-owning pointers), so a failure
// in one must not silently cancel the other. Both errors are joined.
func (s *sqliteStore) cleanupOnce(db liveStoreExecer, now time.Time) error {
	cutoff := now.Add(-s.ttl)
	reapErr := reapExpiredSessions(db, qSqliteReapSessions, cutoff.Unix())
	reapErr = errors.Join(reapErr, execIgnoringRows(db, qSqliteReapAliases, now.Unix()))
	reapErr = errors.Join(reapErr, s.state.reap(db, qSqliteReapState, now))
	reapErr = errors.Join(reapErr, s.pageV.reap(db, qSqliteReapPageVersions, now))
	// Cycle 3 P36 / Gap C4: also evict the matching memCache entries and
	// signal terminal teardown. The memCache holds the LIVE pointer (the one
	// that owns Time.every goroutines); without this, a session whose blob
	// expires on disk still keeps its in-process pointer + subscription
	// goroutines alive for the lifetime of the process.
	evictExpiredFromCache(&s.memMu, s.memCache, cutoff)
	// Tiered-session-cache idle-evict pass (docs/skylive/
	// tiered-session-cache.md). Runs AFTER the TTL reap so an already-expired
	// session is reaped (blob deleted), not evicted (blob kept).
	return errors.Join(reapErr, s.idleEvictOnce(db, now))
}

// runIdleEvictOnce performs one tiered-session-cache idle-evict pass against
// the store's own database. Kept for the tests that call it directly.
func (s *sqliteStore) runIdleEvictOnce(now time.Time) { _ = s.idleEvictOnce(s.db, now) }

// idleEvictOnce is the idle-evict pass with its write errors COLLECTED rather
// than dropped. No-op unless 0 < idleEvict < ttl. The persist closure writes a
// FRESH blob + last_seen so the TTL reap doesn't delete a resurrectable blob
// (fix #8) — which is exactly why its failure matters: a discarded error here
// means the blob was never refreshed and the next reap deletes a session that
// was supposed to survive.
func (s *sqliteStore) idleEvictOnce(db liveStoreExecer, now time.Time) error {
	StackGuard()
	if s.idleEvict <= 0 || s.idleEvict >= s.ttl {
		return nil
	}
	var errs []error
	idleEvictPass(now, s.idleEvict, &s.memMu, s.memCache,
		func(sid string, blob []byte, lastSeenUnix int64) {
			if _, err := db.Exec(qSqlitePersistEvicted, sid, blob, lastSeenUnix); err != nil {
				errs = append(errs, fmt.Errorf("idle-evict persist of session %s: %w", sid, err))
			}
		})
	return errors.Join(errs...)
}

// ═════════════════════════════════════════════════════════════════════
// Postgres store — same schema, same blob-gob protocol, prod-ready.
// ═════════════════════════════════════════════════════════════════════

type postgresStore struct {
	db *sql.DB
	// pool is this store's reference into the shared registry. Closing the
	// store releases the reference; the underlying pool closes only when the
	// LAST consumer does. Closing `db` directly would take the pool out from
	// under analytics and telemetry, and the symptom — `sql: database is
	// closed` from a subsystem nobody asked to stop — would point at the
	// victim rather than at the cause.
	pool *dbshare.Handle
	ttl  time.Duration
	stop chan struct{}
	// closeOnce + closeErr — see SessionStore.Close. dbshare.Handle.Close
	// is already idempotent (refcounted); the bare channel close was not.
	closeOnce sync.Once
	closeErr  error
	// idleEvict — tiered-session-cache idle-evict window (0 disables). See
	// sqliteStore.idleEvict + docs/skylive/tiered-session-cache.md.
	idleEvict time.Duration
	memMu     sync.RWMutex
	memCache  map[string]*liveSession
	// broker — pub/sub registry. Cycle 3 P46.
	broker Broker
	// state — the per-session state table, created on first use
	// (session_state_store.go).
	state stateTable
	// pageV — the Sky.Spa signed-value version table, created on first use
	// (spa_version_record.go).
	pageV stateTable
}

func (s *postgresStore) Broker() Broker { return s.broker }

// Ping — health-check the postgres pool for /_sky/readyz.
func (s *postgresStore) Ping() error {
	StackGuard()
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	return s.db.PingContext(ctx)
}

// openPostgresSessionPool opens the session store's pool with its ceiling
// already applied.
//
// Split out from newPostgresStore for a testability reason worth stating: the
// CREATE TABLE below needs a live engine, so ANY gate that goes through
// newPostgresStore can only run under `-tags integration` against a real
// server — and that is exactly how the `applyTo` line came to be deletable with
// the whole default suite green. `sql.Open` does not dial, so the sizing IS
// assertable offline, but only if it is reachable without the DDL.
// The session store is the HOTTEST pool in a Sky.Live app — every request
// reads and writes its session — and until v0.20.3 it was the only one with no
// ceiling at all: Go's `MaxOpenConns` zero value is unlimited, so a traffic
// spike opened one PostgreSQL backend per concurrent request until the server
// answered `FATAL: sorry, too many clients already`, which fails the session
// lookup and therefore every request, not just the excess ones.
//
// It now takes its pool from the shared registry (see the dbshare package):
// when the session DSN resolves to the same string as the analytics or
// telemetry store's — the normal case under one `DATABASE_URL` — all three
// draw on ONE set of backends instead of three.
//
// UNCAPPED (`dbSessionShare` is 0), and that asymmetry is the design. This
// store is on the request path, so throttling it would be throttling the app.
// The two BACKGROUND writers carry the caps instead, and the shared pool is
// sized so that what those caps leave over is exactly the pool this store used
// to own outright (see dbSharedAuxPoolSizeFor). Sharing therefore costs the
// request path nothing, and it still cannot be starved.
func openPostgresSessionPool(connStr string) (*dbshare.Handle, error) {
	c := dbSharedAuxPoolConfig()
	return dbshare.Acquire("live-sessions", "pgx", connStr, dbshare.Config{
		MaxOpenConns:    c.MaxOpenConns,
		MaxIdleConns:    c.MaxIdleConns,
		ConnMaxLifetime: c.ConnMaxLifetime,
		ConnMaxIdleTime: c.ConnMaxIdleTime,
	}, dbSessionShare)
}

func newPostgresStore(connStr string, ttl, idleEvict time.Duration) (*postgresStore, error) {
	handle, err := openPostgresSessionPool(connStr)
	if err != nil {
		return nil, err
	}
	db := handle.DB()
	if _, err := db.Exec(`
		CREATE TABLE IF NOT EXISTS sky_sessions (
			sid        TEXT PRIMARY KEY,
			blob       BYTEA NOT NULL,
			last_seen  BIGINT NOT NULL
		)`); err != nil {
		// Release THIS consumer's reference, not the pool: another consumer
		// may already be serving requests through it.
		handle.Close()
		if pgTlsNotOffered(err) {
			return nil, pgTlsNotOfferedError(connStr, err)
		}
		return nil, err
	}
	if _, err := db.Exec(qPostgresCreateAliases); err != nil {
		handle.Close()
		return nil, err
	}
	s := &postgresStore{
		db:        db,
		pool:      handle,
		ttl:       ttl,
		idleEvict: idleEvict,
		stop:      make(chan struct{}),
		memCache:  map[string]*liveSession{},
		broker:    newTopicRegistry(0),
	}
	go s.cleanupLoop()
	return s, nil
}

// Has reports whether the store holds sid, without decoding it.
func (s *postgresStore) Has(sid string) bool {
	s.memMu.RLock()
	_, ok := s.memCache[sid]
	s.memMu.RUnlock()
	if ok {
		return true
	}
	var one int
	return s.db.QueryRow(`SELECT 1 FROM sky_sessions WHERE sid = $1`, sid).Scan(&one) == nil
}

func (s *postgresStore) Get(sid string) (*liveSession, bool) {
	// fix #4: touch lastSeen INSIDE the RLock (mutually exclusive with the
	// idle-evict re-check). See sqliteStore.Get.
	s.memMu.RLock()
	if sess, ok := s.memCache[sid]; ok {
		sess.touchLastSeen() // L4: a read slides the TTL, matching memoryStore.Get
		s.memMu.RUnlock()
		return sess, true
	}
	s.memMu.RUnlock()
	var blob []byte
	err := s.db.QueryRow(`SELECT blob FROM sky_sessions WHERE sid = $1`, sid).Scan(&blob)
	if err != nil {
		return nil, false
	}
	// Decode OFF-lock (before taking memMu).
	sess, err := decodeSession(blob)
	if err != nil {
		log.Printf("[sky.live] postgres: failed to decode session %s: %v", sid, err)
		return nil, false
	}
	// fix #7: touch to NOW so the resurrected session isn't born-idle.
	sess.touchLastSeen()
	// Single-flight re-insert (fix #1 / G1) — see sqliteStore.Get.
	s.memMu.Lock()
	if existing, ok := s.memCache[sid]; ok {
		s.memMu.Unlock()
		existing.touchLastSeen()
		return existing, true
	}
	s.memCache[sid] = sess
	s.memMu.Unlock()
	// fix #8: re-arm disk last_seen so the TTL reap doesn't delete the blob.
	reportSessionWriteError("live.session-touch.postgres", sid,
		execIgnoringRows(s.db, `UPDATE sky_sessions SET last_seen = $1 WHERE sid = $2`,
			sess.lastSeenTime().Unix(), sid))
	return sess, true
}

func (s *postgresStore) Set(sid string, sess *liveSession) {
	StackGuard()
	// fix #2: never re-insert an evicted (corpse) pointer. See sqliteStore.Set.
	if sess.evicted.Load() {
		return
	}
	touchUnlessQuiet(sess)
	s.memMu.Lock()
	if sess.evicted.Load() {
		// Re-check under memMu (fix #2 TOCTOU): the idle-evict pass sets
		// `evicted` UNDER memMu.Lock, so a Set that passed the pre-lock atomic
		// check can still race the evict and re-insert the markDone'd corpse.
		// Re-checking here — mutually exclusive with the evict's set+delete —
		// closes it: the corpse never re-enters memCache.
		s.memMu.Unlock()
		return
	}
	s.memCache[sid] = sess
	s.memMu.Unlock()
	blob, err := encodeSession(sess)
	if err != nil {
		telemetry.Default().Inc("sky_live_session_encode_fail_total", map[string]string{"store": "postgres"})
		logOnce("pg-encode-"+sid, func() {
			log.Printf("[sky.live] postgres: session %s not persistable (%v); using in-memory fallback", sid, err)
		})
		return
	}
	_, err = s.db.Exec(`
		INSERT INTO sky_sessions (sid, blob, last_seen) VALUES ($1, $2, $3)
		ON CONFLICT (sid) DO UPDATE SET blob = EXCLUDED.blob, last_seen = EXCLUDED.last_seen`,
		sid, blob, sess.lastSeenTime().Unix())
	if err != nil {
		reportSessionSaveFailure("postgres", sid, s.isClosed(), err)
	}
}

// isClosed — see sqliteStore.isClosed. `Close` closes `stop` before releasing
// the dbshare reference.
//
// Note what this does NOT mean on this backend: the pool is refcounted, so a
// closed session store whose pool still has an analytics or telemetry consumer
// leaves the underlying *sql.DB open and the late write SUCCEEDS. The predicate
// is about THIS store's contract, not about the handle underneath it.
func (s *postgresStore) isClosed() bool {
	select {
	case <-s.stop:
		return true
	default:
		return false
	}
}

func (s *postgresStore) Delete(sid string) {
	s.memMu.Lock()
	sess := s.memCache[sid]
	delete(s.memCache, sid)
	s.memMu.Unlock()
	// Cycle 3 P36 / Gap C4: see sqliteStore.Delete for rationale.
	if sess != nil {
		sess.markDone()
	}
	reportSessionWriteError("live.session-delete.postgres", sid,
		execIgnoringRows(s.db, `DELETE FROM sky_sessions WHERE sid = $1`, sid))
}

func (s *postgresStore) NewID() string { return generateSkySessionID() }

func (s *postgresStore) Close() error {
	StackGuard()
	s.closeOnce.Do(func() {
		close(s.stop)
		s.closeErr = s.pool.Close()
	})
	return s.closeErr
}

func (s *postgresStore) cleanupLoop() {
	defer recoverGoroutine("postgres session store cleanup")
	s.runCleanupLoop(s.db, cleanupIntervalFor(s.ttl))
}

// runCleanupLoop — see sqliteStore.runCleanupLoop.
func (s *postgresStore) runCleanupLoop(db liveStoreExecer, interval time.Duration) {
	periodic.Every(periodic.Config{
		Name:     "live.session-cleanup.postgres",
		Interval: interval,
		Stop:     s.stop,
		Report:   periodicReport,
		Work:     func(now time.Time) error { return s.cleanupOnce(db, now) },
	})
}

// cleanupOnce — see sqliteStore.cleanupOnce.
func (s *postgresStore) cleanupOnce(db liveStoreExecer, now time.Time) error {
	cutoff := now.Add(-s.ttl)
	reapErr := reapExpiredSessions(db, qPostgresReapSessions, cutoff.Unix())
	reapErr = errors.Join(reapErr, execIgnoringRows(db, qPostgresReapAliases, now.Unix()))
	reapErr = errors.Join(reapErr, s.state.reap(db, qPostgresReapState, now))
	reapErr = errors.Join(reapErr, s.pageV.reap(db, qPostgresReapPageVersions, now))
	// Cycle 3 P36 / Gap C4: also evict the matching memCache entries and
	// signal terminal teardown. See sqliteStore.cleanupOnce for the full
	// rationale.
	evictExpiredFromCache(&s.memMu, s.memCache, cutoff)
	return errors.Join(reapErr, s.idleEvictOnce(db, now))
}

// runIdleEvictOnce — see sqliteStore.runIdleEvictOnce.
func (s *postgresStore) runIdleEvictOnce(now time.Time) { _ = s.idleEvictOnce(s.db, now) }

// idleEvictOnce — see sqliteStore.idleEvictOnce.
func (s *postgresStore) idleEvictOnce(db liveStoreExecer, now time.Time) error {
	StackGuard()
	if s.idleEvict <= 0 || s.idleEvict >= s.ttl {
		return nil
	}
	var errs []error
	idleEvictPass(now, s.idleEvict, &s.memMu, s.memCache,
		func(sid string, blob []byte, lastSeenUnix int64) {
			if _, err := db.Exec(qPostgresPersistEvicted, sid, blob, lastSeenUnix); err != nil {
				errs = append(errs, fmt.Errorf("idle-evict persist of session %s: %w", sid, err))
			}
		})
	return errors.Join(errs...)
}

// ═════════════════════════════════════════════════════════════════════
// Redis store — multi-instance deployments (Cloud Run, ECS, k8s). Uses
// native Redis TTL for expiry, so there's no cleanup goroutine. Sessions
// are stored under key "sky:sess:<sid>" as a gob-encoded blob, the same
// wire format as SQLite/Postgres.
// ═════════════════════════════════════════════════════════════════════

type redisStore struct {
	client *redis.Client
	ttl    time.Duration
	// idleEvict — tiered-session-cache idle-evict window (0 disables). When
	// enabled a dedicated cleanupLoop drops idle no-SSE live pointers from
	// memCache while the Redis blob stays (its native TTL is re-armed on
	// evict). See docs/skylive/tiered-session-cache.md.
	idleEvict time.Duration
	ctx       context.Context
	cancel    context.CancelFunc
	memMu     sync.RWMutex
	memCache  map[string]*liveSession
	// broker — pub/sub registry. Cycle 3 P46. v0.15.x: still
	// in-process *topicRegistry; a v0.16+ RedisPubsubBroker would
	// override this field to use `redis.PSubscribe` for cross-process
	// fan-out (design doc §11.2.5 tier 1).
	broker Broker
	// closeOnce + closeErr — see SessionStore.Close. `cancel` is already
	// idempotent, but redis.Client.Close is not: a second call answers
	// "redis: client is closed", which reads to a caller as a teardown
	// FAILURE rather than as a teardown that already happened.
	closeOnce sync.Once
	closeErr  error
}

func (s *redisStore) Broker() Broker { return s.broker }

// Ping — health-check the redis client for /_sky/readyz.
func (s *redisStore) Ping() error {
	StackGuard()
	ctx, cancel := context.WithTimeout(s.ctx, 2*time.Second)
	defer cancel()
	return s.client.Ping(ctx).Err()
}

// redisKey: namespace session ids under a fixed prefix so the Redis
// instance can be shared with other workloads.
func redisKey(sid string) string { return "sky:sess:" + sid }

// newRedisStore: accepts either a full Redis URL
// ("redis://:password@host:6379/0") or a bare "host:port" address.
// Pings before returning so a misconfigured URL surfaces as a startup
// error rather than silently falling back to memory on first write.
func newRedisStore(addr string, ttl, idleEvict time.Duration) (*redisStore, error) {
	StackGuard()
	// One parser with the broker: rediss:// + sslrootcert, and the TLS
	// policy (data_tls.go, #415).
	opt, err := redisOptions(addr)
	if err != nil {
		return nil, err
	}
	client := redis.NewClient(opt)
	ctx, cancel := context.WithCancel(context.Background())
	pingCtx, pingCancel := context.WithTimeout(ctx, 5*time.Second)
	defer pingCancel()
	if err := client.Ping(pingCtx).Err(); err != nil {
		cancel()
		_ = client.Close()
		return nil, redisPingError(opt, err)
	}
	s := &redisStore{
		client:    client,
		ttl:       ttl,
		idleEvict: idleEvict,
		ctx:       ctx,
		cancel:    cancel,
		memCache:  map[string]*liveSession{},
		// Phase 2: multi-instance deploys use the cross-instance broker
		// so Cmd.publish / Sub.subscribeTopic (and same-user cross-session
		// sync) fan out across every instance, not just the publisher's.
		// Shares this store's *redis.Client (ownsClient=false) — the
		// store's Close owns the client. SKY_LIVE_BROKER=inprocess forces
		// the in-process registry back (escape hatch); see chooseBroker.
		broker: brokerForRedisStore(client),
	}
	// Redis has no TTL-reap cleanupLoop (native key TTL handles expiry), so
	// the idle-evict pass gets its own goroutine — started ONLY when enabled.
	// It drops idle no-SSE live pointers from memCache; the Redis blob stays
	// (re-armed to the full ttl on evict). Exits on ctx cancel (store Close).
	if idleEvict > 0 && idleEvict < ttl {
		go s.idleEvictLoop()
	}
	return s, nil
}

// Has reports whether the store holds sid, without reading its blob.
func (s *redisStore) Has(sid string) bool {
	s.memMu.RLock()
	_, ok := s.memCache[sid]
	s.memMu.RUnlock()
	if ok {
		return true
	}
	n, err := s.client.Exists(s.ctx, redisKey(sid)).Result()
	return err == nil && n > 0
}

func (s *redisStore) Get(sid string) (*liveSession, bool) {
	// fix #4: touch lastSeen INSIDE the RLock. See sqliteStore.Get.
	s.memMu.RLock()
	if sess, ok := s.memCache[sid]; ok {
		sess.touchLastSeen() // L4: a read slides the TTL, matching memoryStore.Get
		s.memMu.RUnlock()
		return sess, true
	}
	s.memMu.RUnlock()
	blob, err := s.client.Get(s.ctx, redisKey(sid)).Bytes()
	if err != nil {
		if !errors.Is(err, redis.Nil) {
			log.Printf("[sky.live] redis: get session %s: %v", sid, err)
		}
		return nil, false
	}
	// Decode OFF-lock (before taking memMu).
	sess, err := decodeSession(blob)
	if err != nil {
		log.Printf("[sky.live] redis: failed to decode session %s: %v", sid, err)
		return nil, false
	}
	// fix #7: touch to NOW so the resurrected session isn't born-idle.
	sess.touchLastSeen()
	// Single-flight re-insert (fix #1 / G1) — see sqliteStore.Get.
	s.memMu.Lock()
	if existing, ok := s.memCache[sid]; ok {
		s.memMu.Unlock()
		existing.touchLastSeen()
		return existing, true
	}
	s.memCache[sid] = sess
	s.memMu.Unlock()
	// Touch native TTL so an active session doesn't expire mid-conversation
	// (fix #8: re-arm so a resurrectable blob isn't expired by Redis).
	if err := s.client.Expire(s.ctx, redisKey(sid), s.ttl).Err(); err != nil {
		log.Printf("[sky.live] redis: refresh TTL for %s: %v", sid, err)
	}
	return sess, true
}

func (s *redisStore) Set(sid string, sess *liveSession) {
	StackGuard()
	// fix #2: never re-insert an evicted (corpse) pointer. See sqliteStore.Set.
	if sess.evicted.Load() {
		return
	}
	touchUnlessQuiet(sess)
	// Keep an in-process pointer so values that fail gob encoding
	// (closures, channels) still work within this instance. They won't
	// survive a restart or cross-instance routing, which is the same
	// trade-off SQLite/Postgres make.
	s.memMu.Lock()
	if sess.evicted.Load() {
		// Re-check under memMu (fix #2 TOCTOU): the idle-evict pass sets
		// `evicted` UNDER memMu.Lock, so a Set that passed the pre-lock atomic
		// check can still race the evict and re-insert the markDone'd corpse.
		// Re-checking here — mutually exclusive with the evict's set+delete —
		// closes it: the corpse never re-enters memCache.
		s.memMu.Unlock()
		return
	}
	s.memCache[sid] = sess
	s.memMu.Unlock()
	blob, err := encodeSession(sess)
	if err != nil {
		telemetry.Default().Inc("sky_live_session_encode_fail_total", map[string]string{"store": "redis"})
		logOnce("redis-encode-"+sid, func() {
			log.Printf("[sky.live] redis: session %s not persistable (%v); using in-memory fallback", sid, err)
		})
		return
	}
	if err := s.client.Set(s.ctx, redisKey(sid), blob, quietExpiry(sess, s.ttl)).Err(); err != nil {
		reportSessionSaveFailure("redis", sid, s.isClosed(), err)
	}
}

// isClosed — see sqliteStore.isClosed. This backend has no `stop` channel; its
// `Close` cancels the store context first, so the context IS the predicate, and
// it is the same thing that made the write fail.
func (s *redisStore) isClosed() bool { return s.ctx.Err() != nil }

func (s *redisStore) Delete(sid string) {
	s.memMu.Lock()
	sess := s.memCache[sid]
	delete(s.memCache, sid)
	s.memMu.Unlock()
	// Cycle 3 P36 / Gap C4: signal terminal teardown for the in-memory
	// pointer. Redis uses native TTL (no cleanupLoop), so per-key
	// expiry races with Redis itself; in-process memCache eviction is
	// what frees the Go-side goroutines.
	if sess != nil {
		sess.markDone()
	}
	if err := s.client.Del(s.ctx, redisKey(sid)).Err(); err != nil {
		log.Printf("[sky.live] redis: delete session %s: %v", sid, err)
	}
}

func (s *redisStore) NewID() string { return generateSkySessionID() }

func (s *redisStore) Close() error {
	StackGuard()
	s.closeOnce.Do(func() {
		StackGuard()
		s.cancel()
		// Close the broker BEFORE the client — the cross-instance broker's
		// Pub/Sub connection rides this client; tearing it down first stops
		// the receive loop cleanly. The broker shares the client
		// (ownsClient=false) so it won't double-close it.
		if s.broker != nil {
			_ = s.broker.Close()
		}
		s.closeErr = s.client.Close()
	})
	return s.closeErr
}

// idleEvictLoop runs the tiered-session-cache idle-evict pass every 60s until
// the store's context is cancelled (Close). Redis expiry itself is native
// (per-key TTL), so this loop ONLY drops idle no-SSE live pointers from
// memCache — the persist closure re-Sets the blob with the full ttl so a
// resurrectable session's key isn't expired out from under it. Started only
// when 0 < idleEvict < ttl (see newRedisStore).
func (s *redisStore) idleEvictLoop() {
	defer recoverGoroutine("redis session store idle eviction")
	t := time.NewTicker(60 * time.Second)
	defer t.Stop()
	for {
		select {
		case <-s.ctx.Done():
			return
		case now := <-t.C:
			s.runIdleEvictOnce(now)
		}
	}
}

// runIdleEvictOnce — see sqliteStore.runIdleEvictOnce. Redis has no last_seen
// column; the persist re-Sets the blob with the full ttl (native key TTL is
// redis' "last_seen"), so a resurrectable session's key isn't expired.
func (s *redisStore) runIdleEvictOnce(now time.Time) {
	StackGuard()
	if s.idleEvict <= 0 || s.idleEvict >= s.ttl {
		return
	}
	idleEvictPass(now, s.idleEvict, &s.memMu, s.memCache,
		func(sid string, blob []byte, _ int64) {
			if err := s.client.Set(s.ctx, redisKey(sid), blob, s.ttl).Err(); err != nil {
				log.Printf("[sky.live] redis: idle-evict persist %s: %v", sid, err)
			}
		})
}

// ═════════════════════════════════════════════════════════════════════
// Helpers
// ═════════════════════════════════════════════════════════════════════

// storableSession: gob-friendly subset of liveSession. Channels, mutexes,
// and handlers (which contain live goroutine-dispatching closures) don't
// round-trip, so we only persist the Model + the seq counters. On Get
// we rebuild the missing runtime bits.
//
// OutSeq must persist: the client tracks the largest seq it has applied
// (__skyLastAppliedSeq) and silently drops any frame with seq ≤ that.
// Without this field, after a server restart the new process's localSeq
// would reset to 0 and every frame would be classified stale by the
// client — including the reconnect-resync push that's supposed to
// refresh stale-view DOM after `sky watch` rebuilds. By persisting the
// counter, the new process continues climbing past whatever the client
// last saw, so resync frames register as fresh and apply.
//
// Cycle 3 P47 (pub/sub prereq 2 — see docs/skylive/pubsub-design.md
// §3.2): liveSession's in-memory field has been renamed outSeq →
// localSeq, but the GOB-persisted name MUST stay OutSeq so existing
// SQLite / Postgres / Redis / Firestore session blobs decode cleanly.
// globalSeq is app-wide (atomic.Int64 on liveApp) — NOT serialised
// per-session; on restart the new process restarts globalSeq from 0,
// and the client's __skyLastGlobalSeq guard is benign (a fresh
// broadcast cycle is its own monotonic series).
type storableSession struct {
	Model any
	// PrevTree excluded: VNode.Events holds function values which
	// gob can't encode. The tree is rebuilt from view(model) on
	// restore — handleEvent already handles empty prevTree.
	LastSeen time.Time
	OutSeq   int64
	// v0.16.5 #493 — auth identity stashed at mint time by
	// dispatchRoot from IdentityFromContext(r.Context()). Round-trips
	// through gob so DB-backed stores survive restart/replica
	// reshuffles with identity intact. Existing persisted sessions
	// (pre-v0.16.5) decode with the zero ConsoleIdentity + false —
	// matches "no gate ran" semantics, no migration required.
	Identity      ConsoleIdentity
	IdentityValid bool
	// v0.19 — persist Std.Analytics identity (consent posture + anon/user id) so
	// a DB-backed store keeps an identified analytics user across restart /
	// replica reshuffle, matching the Identity round-trip above. HasAnalytics
	// distinguishes "analytics was used" from "never used"; pre-v0.19 blobs decode
	// with HasAnalytics=false → state recreated fresh on first use, no migration.
	HasAnalytics     bool
	AnalyticsConsent int
	// AnalyticsConsentExplicit: the consent above was set by the app (setConsent),
	// not just the framework default. On restore, a non-explicit consent follows
	// the CURRENT default so a default change reaches persisted sessions (see
	// restoreAnalyticsState). Pre-flag blobs decode false → adopt the default.
	AnalyticsConsentExplicit bool
	AnalyticsAnonID          string
	AnalyticsUserID          string
	// PULL-model revocation binding (auth_revocation.go). Persist the
	// session's application user + immutable bind epoch so a DB-backed store
	// keeps the binding across restart / replica reshuffle, EXACTLY the
	// Identity/HasAnalytics additive-decode precedent above: a pre-feature blob
	// decodes UserID="" / BoundAt=0 → an UNBOUND session (the gate no-ops it),
	// so no migration is needed. The revocation STATE (revoked_at/disabled_at)
	// is intentionally NOT here — a stored verdict would let a stale replica
	// serve a revoked user; the gate always reads the shared table fresh.
	UserID  string
	BoundAt int64
	// v0.27 — the stable per-session key (Live.sessionKey). Survives the
	// session-id rotation at sign-in. A pre-v0.27 blob decodes "" and the
	// session adopts its current id as the key (liveSession.stableKey), so an
	// app that keyed data by the session cookie keeps finding it.
	SessionKey string
	// #374 — the Std.Session state (session_state.go): the codec's JSON and
	// its version. A blob from before #374 decodes nil / 0, a session with no
	// state.
	SessionState        []byte
	SessionStateVersion int64
}

func encodeSession(s *liveSession) ([]byte, error) {
	// Audit P2-5: validate the value graph against the session-safe
	// whitelist BEFORE handing it to gob. Gob silently skips func /
	// chan / unexported fields, so a model that contains a closure,
	// a channel, or an FFI opaque handle would round-trip as
	// garbage on the next load — fine in the in-memory store which
	// keeps values by reference, but corrupting for SQLite /
	// Postgres / Redis deployments. Rejecting up front gives a
	// diagnosable error before bad data lands in the store.
	if err := validateSessionValue(s.model, "model"); err != nil {
		return nil, err
	}
	// Walk the value graph to discover + register every concrete struct
	// type at an interface boundary. Safe to call repeatedly — we cache
	// registered types.
	gobRegisterAll(s.model)
	var buf bytes.Buffer
	enc := gob.NewEncoder(&buf)
	blob := storableSession{
		Model:         s.model,
		LastSeen:      s.lastSeenTime(),
		OutSeq:        s.localSeq,
		Identity:      s.identity,
		IdentityValid: s.identityValid,
		UserID:        s.userID,
		BoundAt:       s.boundAt,
		SessionKey:    s.stableKey(),
	}
	blob.SessionState, blob.SessionStateVersion = s.stateSlot.snapshot()
	if s.analytics != nil {
		c, anon, user := s.analytics.snapshot()
		blob.HasAnalytics = true
		blob.AnalyticsConsent = int(c)
		blob.AnalyticsConsentExplicit = s.analytics.consentExplicit()
		blob.AnalyticsAnonID = anon
		blob.AnalyticsUserID = user
	}
	if err := enc.Encode(stackShallow(blob)); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

// validateSessionValue walks v recursively and rejects kinds that
// gob can't meaningfully persist for Sky programs:
//   - reflect.Func    — closures don't round-trip; the new instance
//     would decode as nil and crash on first call.
//   - reflect.Chan    — runtime-only.
//   - reflect.UnsafePointer — never safe to persist.
//   - unexported struct fields containing any of the above.
//
// Accepted: numeric primitives, bool, string, slice/array/map/struct
// whose elements are themselves session-safe, pointer to the same,
// and typed nil interface values.
//
// Returns nil for the whole-graph-safe case; otherwise a descriptive
// error naming the offending path (e.g. "model.Handlers[0].Fn: func").
var (
	secretReflectType = reflect.TypeOf(Secret{})
	gobEncoderType    = reflect.TypeOf((*gob.GobEncoder)(nil)).Elem()
)

func validateSessionValue(v any, path string) error {
	return walkValidateGob(reflect.ValueOf(v), path, make(map[uintptr]bool))
}

func walkValidateGob(v reflect.Value, path string, seen map[uintptr]bool) error {
	StackGuard()
	if !v.IsValid() {
		return nil
	}
	if isSkyTaskType(v.Type()) {
		return fmt.Errorf("session value at %s is a Task — not session-safe (a Task is a computation, not data)", path)
	}
	switch v.Kind() {
	case reflect.Func:
		return fmt.Errorf("session value at %s is a func — not session-safe (closures can't round-trip)", path)
	case reflect.Chan:
		return fmt.Errorf("session value at %s is a chan — not session-safe", path)
	case reflect.UnsafePointer:
		return fmt.Errorf("session value at %s is unsafe.Pointer — not session-safe", path)
	case reflect.Ptr, reflect.Interface:
		if v.IsNil() {
			return nil
		}
		// Ptr: break cycles.
		if v.Kind() == reflect.Ptr {
			p := v.Pointer()
			if seen[p] {
				return nil
			}
			seen[p] = true
		}
		return walkValidateGob(v.Elem(), path, seen)
	case reflect.Struct:
		t := v.Type()
		// A Secret is never stored: it would sit in the store in clear.
		// Refuse it by name, with its path, before gob sees it.
		if t == secretReflectType {
			return fmt.Errorf("session value at %s is a Secret — not session-safe "+
				"(a secret would be stored in clear); keep secrets out of the model", path)
		}
		// A Dict or a Set: validate each value it holds, under its key.
		if d, ok := reflectDictOf(v); ok {
			var err error
			d.dictRangeAny(func(k string, x any) bool {
				err = walkValidateGob(reflect.ValueOf(x), path+"["+detagDisplayKey(k)+"]", seen)
				return err == nil
			})
			return err
		}
		// A type that encodes itself (JsonValue, decimal.Decimal) decides
		// what gob writes; its unexported internals are not ours to walk
		// (reading them through reflect panics).
		if t.Implements(gobEncoderType) || reflect.PointerTo(t).Implements(gobEncoderType) {
			return nil
		}
		for i := 0; i < v.NumField(); i++ {
			childPath := path + "." + t.Field(i).Name
			if err := walkValidateGob(v.Field(i), childPath, seen); err != nil {
				return err
			}
		}
		return nil
	case reflect.Slice, reflect.Array:
		for i := 0; i < v.Len(); i++ {
			if err := walkValidateGob(v.Index(i), fmt.Sprintf("%s[%d]", path, i), seen); err != nil {
				return err
			}
		}
		return nil
	case reflect.Map:
		it := v.MapRange()
		for it.Next() {
			// The path is shown to the developer, so a Dict key is
			// rendered in its logical form, not the tagged runtime form
			// `encodeDictKey` stores (`Model.byId[10]`, not `Model.byId[\x01i10]`).
			// A map reached through an unexported field cannot hand out its
			// keys via Interface() (reflect panics); render those by kind.
			k := "?"
			if it.Key().CanInterface() {
				k = fmt.Sprintf("%v", stackShallow(it.Key().Interface()))
				if ks, isStr := it.Key().Interface().(string); isStr {
					k = detagDisplayKey(ks)
				}
			} else if it.Key().Kind() == reflect.String {
				k = detagDisplayKey(it.Key().String())
			}
			if err := walkValidateGob(it.Value(), path+"["+k+"]", seen); err != nil {
				return err
			}
		}
		return nil
	}
	// Primitives (int*, uint*, float*, bool, string) are always OK.
	return nil
}

func decodeSession(blob []byte) (*liveSession, error) {
	var st storableSession
	if err := gob.NewDecoder(bytes.NewReader(blob)).Decode(&st); err != nil {
		return nil, sessionDecodeError(err)
	}
	sess := &liveSession{
		model:         st.Model,
		identity:      st.Identity,
		identityValid: st.IdentityValid,
		userID:        st.UserID,
		boundAt:       st.BoundAt,
		prevTree:      nil, // rebuilt on next render via handleEvent
		handlers:      map[string]any{},
		sseCh:         make(chan sseFrame, sseBufferSize()),
		cancelSub:     make(chan struct{}),
		// Cycle 3 P36 / Gap C4: provision the terminal-teardown
		// channel so persistent-store rehydrates can also be cleanly
		// stopped by markDone when the session is later evicted.
		done: make(chan struct{}),
		// L7: resume above the wall-clock floor, not at the persisted
		// value alone — the persisted OutSeq can be older than the seq the
		// browser last applied, and the client drops any frame at or below
		// that (live_view_version.go, liveSeqFloor).
		localSeq: restoredLocalSeq(st.OutSeq),
	}
	// Task #326: lastSeen is now an atomic.Int64 — can't be set in a
	// struct literal, so seed it after construction.
	sess.setLastSeenTime(st.LastSeen)
	// v0.19 — rehydrate analytics identity so an identified user survives a
	// restart / replica reshuffle on a DB-backed store.
	if st.HasAnalytics {
		sess.analytics = restoreAnalyticsState(st.AnalyticsConsent, st.AnalyticsConsentExplicit, st.AnalyticsAnonID, st.AnalyticsUserID)
	}
	sess.setStableKey(st.SessionKey)
	sess.stateSlot.restore(st.SessionState, st.SessionStateVersion)
	return sess, nil
}

// chooseStore: honour a sky.toml Live-store override or the
// <PREFIX>_LIVE_STORE / <PREFIX>_LIVE_STORE_PATH env variables.
// Falls back to memory. TTL defaults to 30 minutes. Standard
// fallbacks DATABASE_URL / REDIS_URL are NOT prefixed (they're not
// in Sky's namespace) — they're consulted only when the
// Sky-prefixed override is unset.
// ── Durable-store connect resilience (fix: silent memory fallback) ──────────
//
// A store the user EXPLICITLY configured (postgres/sqlite/redis) that fails to
// connect at boot must NOT silently degrade to an in-memory store — that turns
// a transient boot race or a misconfig into "sessions randomly die on every
// restart", which is invisible (the app looks healthy; healthz/readyz stay
// green). Instead:
//  1. retry with bounded backoff, to ride out the common systemd/container
//     boot race (`After=postgresql` waits for the unit to START, not to
//     ACCEPT connections);
//  2. if still unreachable, FAIL LOUD in production (refuse to start so the
//     orchestrator restarts + the operator sees it) — never a silent memory
//     fallback. In dev (ENV unset/dev/local) fall back to memory with a loud
//     warning so `sky run` works without a DB.
//
// `store=memory` (or unset) is unaffected — memory IS the contract there, and
// `SKY_LIVE_STORE=memory` is the explicit opt-in for memory-in-prod.
var (
	storeConnectAttempts = 5                      // rides a typical DB warmup
	storeConnectBaseWait = 500 * time.Millisecond // 0.5,1,2,4 → ~7.5s total
	storeConnectMaxWait  = 4 * time.Second
	// storeFatalf is the fail-loud action; overridable in tests so the
	// production path can be asserted without exiting the test process.
	//
	// NOT log.Fatalf. That ends in os.Exit(1), which runs no deferred
	// functions and so skips generated main's `defer rt.StopEmbeddedPostgres()`
	// — and this branch fires AFTER MaybeStartEmbeddedPostgres, orphaning the
	// postmaster this process had just started. See fatalfAndExit.
	storeFatalf = fatalfAndExit
	// storeSleep is the retry backoff sleep; overridable in tests.
	storeSleep = time.Sleep
)

// connectStoreWithRetry calls mk up to storeConnectAttempts times with
// exponential backoff, returning the first success or the last error.
func connectStoreWithRetry(kind string, mk func() (SessionStore, error)) (SessionStore, error) {
	StackGuard()
	wait := storeConnectBaseWait
	var last error
	for attempt := 1; attempt <= storeConnectAttempts; attempt++ {
		store, err := mk()
		if err == nil {
			if attempt > 1 {
				log.Printf("[sky.live] %s store connected on attempt %d/%d", kind, attempt, storeConnectAttempts)
			}
			return store, nil
		}
		if isDataTlsError(err) {
			// A refusal by the TLS policy is configuration, not an outage:
			// no retry changes it.
			return nil, err
		}
		last = err
		if attempt < storeConnectAttempts {
			log.Printf("[sky.live] %s store connect attempt %d/%d failed (%v); retrying in %s",
				kind, attempt, storeConnectAttempts, err, wait)
			storeSleep(wait)
			if wait *= 2; wait > storeConnectMaxWait {
				wait = storeConnectMaxWait
			}
		}
	}
	return nil, last
}

// failDurableStore handles an explicitly-configured durable store that stayed
// unreachable after retries. Production → FATAL (refuse to start). Dev → loud
// WARN + memory fallback so a DB-less `sky run` still works.
func failDurableStore(kind string, err error, ttl time.Duration, fatal func(string, ...any)) SessionStore {
	if isDataTlsError(err) {
		// Verified TLS is required and this store does not have it: refuse
		// to start in every mode, since the requirement was asked for (in
		// production by default, else by the builder or the operator), and a
		// memory fallback would hide it (#415).
		fatal("[sky.live] FATAL: session store %q refused: %v", kind, err)
		return newMemoryStore(ttl)
	}
	if productionFromEnv() {
		fatal("[sky.live] FATAL: session store %q is configured but unreachable "+
			"after %d attempts (%v). Refusing to start with a silent in-memory fallback in "+
			"production — sessions would be lost on every restart. Fix the connection (check the "+
			"connection string and that the database accepts connections), or set "+
			"SKY_LIVE_STORE=memory to opt in to the in-memory store deliberately.",
			kind, storeConnectAttempts, err)
		// storeFatalf is log.Fatalf in prod (never returns). A caller whose
		// fatal returns (the Sky.Spa sign-out store, a test) handles the
		// refusal itself: hand back a memory store to keep a valid value, and
		// never print the dev box, which would contradict that refusal.
		return newMemoryStore(ttl)
	}
	log.Printf("┌─ [sky.live] WARNING ────────────────────────────────────────")
	log.Printf("│ session store %q unreachable (%v)", kind, err)
	log.Printf("│ DEV fallback → in-memory sessions: lost on restart, single-instance only.")
	log.Printf("│ In PRODUCTION (ENV set) this is a HARD failure — the app refuses to start.")
	log.Printf("└─────────────────────────────────────────────────────────────")
	return newMemoryStore(ttl)
}

// chooseStore selects the backend and registers its teardown, in that order and
// in ONE place.
//
// The registration lives here rather than at the two call sites (the main app in
// live.go, a mounted sub-app in subapp_inprocess.go) because this is the only
// function that produces a session store: every branch of selectStore, including
// all four fail-loud fallbacks to memory, returns through this line. A caller
// that obtains a store cannot obtain one that nothing will close.
//
// The closer runs in the release phase — after the drain, after the listener has
// stopped accepting — see RegisterResourceCloser. What it settles is small and
// worth stating precisely, because it is NOT lost data: session writes are
// synchronous, so a bare process exit loses no session (a fresh handle reads the
// row straight back out of the un-checkpointed WAL). What a close settles is the
// WAL checkpoint itself (the `-wal`/`-shm` sidecars are folded into the main file
// and removed, and under `synchronous=NORMAL` that checkpoint is what makes the
// last sessions durable against a HOST crash rather than merely a process exit),
// the cleanup / idle-evict goroutine, the `dbshare` refcount the Postgres store
// holds on a shared pool, and the Redis client's connections. At process exit
// most of those are moot; in-process — a mounted sub-app, a test harness, any
// store swapped out while the process lives — they are leaks.
func chooseStore(kind, path string, ttl, idleEvict time.Duration) SessionStore {
	store := selectStore(kind, path, ttl, idleEvict, func(format string, args ...any) {
		StackGuard()
		storeFatalf(format, args...)
	})
	registerStoreCloser(store)
	return store
}

// chooseStoreOrErr is chooseStore for an app that must not exit the process
// (embedded Sky.Live, live_embedded.go): a store refusal that would be FATAL
// (a configured store unreachable in production, an unknown store kind in
// production) comes back as an error instead of calling storeFatalf. The
// fallback store selectStore built on the way is closed, never registered.
func chooseStoreOrErr(kind, path string, ttl, idleEvict time.Duration) (SessionStore, error) {
	var refusal error
	store := selectStore(kind, path, ttl, idleEvict, func(format string, args ...any) {
		if refusal == nil {
			refusal = fmt.Errorf(format, stackShallowAll(args)...)
		}
	})
	if refusal != nil {
		_ = store.Close()
		return nil, refusal
	}
	registerStoreCloser(store)
	return store, nil
}

// registerStoreCloser registers the release-phase close of a session store.
func registerStoreCloser(store SessionStore) {
	RegisterResourceCloser("live.sessionStore", func() {
		if err := store.Close(); err != nil {
			log.Printf("[sky.live] session store close: %v", err)
		}
	})
}

// registerStoreCloserScoped is registerStoreCloser for a store its app may
// close first (Live.stop): the returned func removes the release entry.
func registerStoreCloserScoped(store SessionStore) (unregister func()) {
	return registerResourceCloserScoped("live.sessionStore", func() {
		if err := store.Close(); err != nil {
			log.Printf("[sky.live] session store close: %v", err)
		}
	})
}

// chooseStoreScoped is chooseStore with a scoped release entry.
func chooseStoreScoped(kind, path string, ttl, idleEvict time.Duration) (SessionStore, func()) {
	return chooseStoreScopedAs(appStoreBanner, kind, path, ttl, idleEvict)
}

// chooseStoreScopedAs is chooseStoreScoped with the banner of the store's owner
// (a sub-app names itself; see appStoreBanner).
func chooseStoreScopedAs(banner, kind, path string, ttl, idleEvict time.Duration) (SessionStore, func()) {
	StackGuard()
	store := selectStoreAs(banner, kind, path, ttl, idleEvict, func(format string, args ...any) {
		StackGuard()
		storeFatalf(format, args...)
	})
	return store, registerStoreCloserScoped(store)
}

// chooseStoreOrErrScoped is chooseStoreOrErr with a scoped release entry.
func chooseStoreOrErrScoped(kind, path string, ttl, idleEvict time.Duration) (SessionStore, func(), error) {
	var refusal error
	store := selectStore(kind, path, ttl, idleEvict, func(format string, args ...any) {
		if refusal == nil {
			refusal = fmt.Errorf(format, stackShallowAll(args)...)
		}
	})
	if refusal != nil {
		_ = store.Close()
		return nil, nil, refusal
	}
	return store, registerStoreCloserScoped(store), nil
}

// liveSessionLister is implemented by every session store: the live session
// objects it holds in this process (the memory map, or a durable store's
// pointer cache). Live.stop ends each one so its goroutines stop.
type liveSessionLister interface {
	liveSessions() []*liveSession
}

func (s *memoryStore) liveSessions() []*liveSession {
	s.mu.RLock()
	defer s.mu.RUnlock()
	out := make([]*liveSession, 0, len(s.sessions))
	for _, sess := range s.sessions {
		out = append(out, sess)
	}
	return out
}

func (s *sqliteStore) liveSessions() []*liveSession {
	return snapshotMemCache(&s.memMu, s.memCache)
}

func (s *postgresStore) liveSessions() []*liveSession {
	return snapshotMemCache(&s.memMu, s.memCache)
}

func (s *redisStore) liveSessions() []*liveSession {
	return snapshotMemCache(&s.memMu, s.memCache)
}

func snapshotMemCache(mu *sync.RWMutex, m map[string]*liveSession) []*liveSession {
	mu.RLock()
	defer mu.RUnlock()
	out := make([]*liveSession, 0, len(m))
	for _, sess := range m {
		out = append(out, sess)
	}
	return out
}

// selectStore builds the session store from ALREADY-RESOLVED values.
//
// It used to resolve two of them itself, with `if kind == "" { kind =
// skyGetenv(…) }` — which put the config layer ahead of the environment and
// made this function a second, disagreeing home for precedence. That is how
// `live.storePath` came to invert `live.ttl` one module away: neither site was
// wrong on its own terms, and nothing compared them. Resolution now happens in
// `configLayers` (live_config_precedence.go) at the two call sites that have a
// builder config to resolve, and this function has no opinion about layers.
//
// Callers passing explicit values — the store tests do — therefore get exactly
// what they passed, which the env-fallback shape could not promise.
//
// fatal is the fail-loud action for a refusal to start (chooseStore passes
// storeFatalf; chooseStoreOrErr collects it as an error).
func selectStore(kind, path string, ttl, idleEvict time.Duration, fatal func(string, ...any)) SessionStore {
	StackGuard()
	return selectStoreAs(appStoreBanner, kind, path, ttl, idleEvict, fatal)
}

// appStoreBanner opens the line that names the APP's session store. Every other
// owner of a store names itself in its own banner (subAppStoreBanner,
// spaSignOutStoreBanner): an operator reads the log to learn which store the
// app runs on, and a second store that printed this same line read as the app's.
// The inline console's in-process memory store did exactly that, and on a
// backend with no session store of its own (a Sky.Spa split backend) it was the
// only store line, so `[live] store = "postgres"` looked ignored in production.
const appStoreBanner = "[sky.live] session store: "

// subAppStoreBanner opens the store line of a sub-app mounted in-process at
// prefix (the inline console at /_sky/console).
func subAppStoreBanner(prefix string) string {
	return "[sky.live] sub-app " + prefix + " session store: "
}

// selectStoreAs is selectStore with the banner of the store's owner.
func selectStoreAs(banner, kind, path string, ttl, idleEvict time.Duration, fatal func(string, ...any)) SessionStore {
	StackGuard()
	if ttl == 0 {
		ttl = 30 * time.Minute
	}
	// idleEvict is disabled unless 0 < idleEvict < ttl (the durable stores'
	// cleanupLoop gate). tieredLog renders the state for the store banner.
	tieredLog := "off"
	if idleEvict > 0 && idleEvict < ttl {
		tieredLog = idleEvict.String()
	}
	switch kind {
	case "sqlite":
		if path == "" {
			path = "sky_sessions.db"
		}
		store, err := connectStoreWithRetry("sqlite", func() (SessionStore, error) {
			s, e := newSQLiteStore(path, ttl, idleEvict)
			if e != nil {
				return nil, e
			}
			return s, nil
		})
		if err != nil {
			return failDurableStore("sqlite", err, ttl, fatal)
		}
		log.Print(banner + fmt.Sprintf("sqlite @ %s (ttl=%s, idleEvict=%s)", path, ttl, tieredLog))
		return store
	case "postgres", "postgresql":
		if path == "" {
			path = procenv.Getenv("DATABASE_URL")
		}
		if path == "" {
			// An explicit postgres store with no connection string is a config
			// error, not a connect failure — fail loud in prod, not silent RAM.
			return failDurableStore("postgres",
				fmt.Errorf("no connection string (set DATABASE_URL or [live] storePath)"), ttl, fatal)
		}
		store, err := connectStoreWithRetry("postgres", func() (SessionStore, error) {
			s, e := newPostgresStore(path, ttl, idleEvict)
			if e != nil {
				return nil, e
			}
			return s, nil
		})
		if err != nil {
			return failDurableStore("postgres", err, ttl, fatal)
		}
		log.Print(banner + fmt.Sprintf("postgres (ttl=%s, idleEvict=%s)", ttl, tieredLog))
		return store
	case "redis", "valkey":
		if path == "" {
			path = os.Getenv("REDIS_URL")
		}
		if path == "" {
			path = "localhost:6379"
		}
		store, err := connectStoreWithRetry("redis", func() (SessionStore, error) {
			s, e := newRedisStore(path, ttl, idleEvict)
			if e != nil {
				return nil, e
			}
			return s, nil
		})
		if err != nil {
			return failDurableStore("redis", err, ttl, fatal)
		}
		log.Print(banner + fmt.Sprintf("redis @ %s (ttl=%s, idleEvict=%s)", path, ttl, tieredLog))
		return store
	case "", "memory":
		log.Print(banner + fmt.Sprintf("memory (ttl=%s)", ttl))
		return newMemoryStore(ttl)
	default:
		// An explicitly-configured store kind we don't recognise: a typo
		// ("postgress", "psql"), or a DOCUMENTED-BUT-UNIMPLEMENTED backend
		// ("firestore" is listed as a store option in the docs + sky.toml but
		// has no branch here). Silently falling back to memory would lose every
		// session on restart and never share across replicas — the exact
		// silent-degrade class the v0.19.4 fail-loud work targets, and it slipped
		// through because that work only covered KNOWN stores that fail to
		// connect, not UNKNOWN store names. Fail loud in production; warn + memory
		// in dev.
		if productionFromEnv() {
			fatal("[sky.live] FATAL: unknown session store %q — valid kinds are "+
				"memory, sqlite, postgres, redis. Refusing to start with a silent in-memory "+
				"fallback in production (sessions would be lost on every restart and never "+
				"shared across replicas). Fix [live] store / SKY_LIVE_STORE, or set it to "+
				"\"memory\" to opt in to the in-memory store deliberately.", kind)
			// storeFatalf is log.Fatalf in prod (never returns); a test override
			// may return, so fall through to a memory store to keep a valid value.
		}
		log.Printf("┌─ [sky.live] WARNING ────────────────────────────────────────")
		log.Printf("│ unknown session store %q — valid: memory, sqlite, postgres, redis", kind)
		log.Printf("│ DEV fallback → in-memory sessions: lost on restart, single-instance only.")
		log.Printf("│ In PRODUCTION (ENV set) this is a HARD failure — the app refuses to start.")
		log.Printf("└─────────────────────────────────────────────────────────────")
		return newMemoryStore(ttl)
	}
}

// generateSkySessionID: 256-bit URL-safe random.
func generateSkySessionID() string {
	b := make([]byte, 32)
	if _, err := cryptoRandRead(b); err != nil {
		// Fall back to time-based; should never hit in practice.
		return fmt.Sprintf("sid-%d", time.Now().UnixNano())
	}
	return urlBase64(b)
}

// sessionDecodeError explains a stored session this binary cannot read. The
// caller logs it and serves a NEW session (the old one is dropped whole: no
// half-decoded model is ever used). The common cause is the v0.29.0 upgrade:
// a Dict (and a Set) is now the persistent SkyDict, stored in a new form, so a
// session saved by an older Sky whose model holds a Dict does not decode
// (docs/migration/v0.29.md, "Sky.Live sessions start fresh").
func sessionDecodeError(err error) error {
	msg := err.Error()
	if strings.Contains(msg, "wrong type") || strings.Contains(msg, "type mismatch") ||
		strings.Contains(msg, "SkyDict") || strings.Contains(msg, "SkySet") {
		return fmt.Errorf("the stored session was written by an older Sky and holds a Dict or a Set, "+
			"whose stored form changed in v0.29.0; it is dropped and the visitor starts a new session "+
			"(docs/migration/v0.29.md): %w", err)
	}
	return fmt.Errorf("the stored session cannot be decoded; it is dropped and the visitor starts a new session: %w", err)
}
