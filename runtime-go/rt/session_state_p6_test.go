//go:build !js

package rt

// #374 P6 gates for Std.Session beyond the kernel contract in
// session_state_test.go: the concurrency decision (no lost update under 200
// concurrent writers, no Contended for two interleaving tabs), replicas on one
// shared store for every durable backend, a store that fails part way, and
// the Sky.Live slot cleared by the real rotation and end-of-session paths.
// The HTTP end-to-end leg (real backend, forge canary on every wire path, rid
// dedupe, Live parity) is rust/crates/sky/tests/spa_session_state_e2e_flow.rs.

import (
	"fmt"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/alicebob/miniredis/v2"
)

// stCanary is a value that must never reach an answer, a log line or an
// error text.
const stCanary = "SKYSTATECANARY7f3a"

// stUpdateConcurrently runs n concurrent +1 updates on one session and
// returns how many succeeded and how many failed with Contended. Any other
// result fails the test.
func stUpdateConcurrently(t *testing.T, tok string, n int) (ok, contended int) {
	t.Helper()
	var wg sync.WaitGroup
	var mu sync.Mutex
	start := make(chan struct{})
	for i := 0; i < n; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			<-start
			var r SkyResult[any, any]
			stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
			mu.Lock()
			defer mu.Unlock()
			switch {
			case r.Tag == 0:
				ok++
			case errCode(r) == sessionErrContended:
				if f, _ := DomainOf(r.ErrValue); !f.Retryable {
					t.Errorf("Contended must be retryable: %#v", r)
				}
				contended++
			default:
				t.Errorf("a concurrent update failed with something other than Contended: %#v", r)
			}
		}()
	}
	close(start)
	wg.Wait()
	return ok, contended
}

func stValue(t *testing.T, tok string) int {
	t.Helper()
	var g SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &g))
	if g.Tag != 0 {
		t.Fatalf("get: %#v", g)
	}
	return AsInt(g.OkValue)
}

// slowStateStore is a memory store with a network-like latency on every
// state read and write, so concurrent writers really race between their read
// and their compare and swap.
type slowStateStore struct {
	*memoryStore
	delay time.Duration
}

func (s *slowStateStore) loadState(sid string) (sessionStateRow, bool, error) {
	time.Sleep(s.delay)
	return s.memoryStore.loadState(sid)
}

func (s *slowStateStore) casState(sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	time.Sleep(s.delay)
	return s.memoryStore.casState(sid, prev, body, exp)
}

// stConcurrencyStores runs body once per store: a memory store with a 300µs
// latency (a network store) and a SQLite file (real locking).
func stConcurrencyStores(t *testing.T, body func(t *testing.T)) {
	t.Run("slow-memory", func(t *testing.T) {
		mem := newMemoryStore(time.Minute)
		t.Cleanup(func() { _ = mem.Close() })
		restore := setSpaRevocationStoreForTest(&slowStateStore{memoryStore: mem, delay: 300 * time.Microsecond}, nil)
		t.Cleanup(restore)
		body(t)
	})
	t.Run("sqlite", func(t *testing.T) {
		st, err := newSQLiteStore(filepath.Join(t.TempDir(), "c.db"), time.Hour, 0)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = st.Close() })
		restore := setSpaRevocationStoreForTest(st, nil)
		t.Cleanup(restore)
		body(t)
	})
}

// 200 truly concurrent +1 updates of one session lose no update: the final
// value is the number of updates that succeeded, and every failure is the
// retryable Contended error.
func TestSessionState_200ConcurrentUpdatesLoseNone(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	stConcurrencyStores(t, func(t *testing.T) {
		tok := spaSign(t, "", spaSignedIn())
		ok, contended := stUpdateConcurrently(t, tok, 200)
		if got := stValue(t, tok); got != ok || ok+contended != 200 {
			t.Fatalf("LOST UPDATE: %d succeeded, %d contended, the state is %d", ok, contended, got)
		}
		if ok == 0 {
			t.Fatal("no update succeeded")
		}
		t.Logf("200 concurrent updates: %d applied, %d Contended", ok, contended)
	})
}

// Two tabs of one session interleave 100 updates each. Two writers must never
// spend the retry budget: the final value is 200 and no update is Contended.
func TestSessionState_TwoTabsInterleaveWithNoContended(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	stConcurrencyStores(t, func(t *testing.T) {
		tok := spaSign(t, "", spaSignedIn())
		var wg sync.WaitGroup
		var mu sync.Mutex
		failures := []string{}
		start := make(chan struct{})
		for tab := 0; tab < 2; tab++ {
			wg.Add(1)
			go func() {
				defer wg.Done()
				<-start
				for i := 0; i < 100; i++ {
					var r SkyResult[any, any]
					stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
					if r.Tag != 0 {
						mu.Lock()
						failures = append(failures, errCode(r))
						mu.Unlock()
					}
				}
			}()
		}
		close(start)
		wg.Wait()
		if len(failures) != 0 {
			t.Fatalf("two interleaving tabs must never fail: %v", failures)
		}
		if got := stValue(t, tok); got != 200 {
			t.Fatalf("LOST UPDATE: two tabs of 100 updates each left %d", got)
		}
	})
}

// A second replica writes the same session while this process runs 50
// concurrent updates. The compare and swap decides between the replicas: no
// write of either side is lost, and every failure here is Contended. The
// per-process turn map is empty afterwards.
func TestSessionState_CrossReplicaWritersLoseNoUpdate(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	mem := newMemoryStore(time.Minute)
	t.Cleanup(func() { _ = mem.Close() })
	st := &slowStateStore{memoryStore: mem, delay: 200 * time.Microsecond}
	restore := setSpaRevocationStoreForTest(st, nil)
	t.Cleanup(restore)
	tok := spaSign(t, "", spaSignedIn())
	sid, exp := tokenIdentity(spaTestSecret, tok)

	stop := make(chan struct{})
	remote := make(chan int)
	go func() {
		n := 0
		for {
			select {
			case <-stop:
				remote <- n
				return
			default:
			}
			row, found, err := st.loadState(sid)
			if err != nil {
				t.Error(err)
				remote <- n
				return
			}
			v, prevVersion := 0, int64(0)
			if found {
				v = AsInt(stDecode(string(row.body)).(SkyResult[any, any]).OkValue)
				prevVersion = row.version
			}
			if ok, _ := st.casState(sid, prevVersion, []byte(strconv.Itoa(v+1)), exp); ok {
				n++
			}
		}
	}()
	ok, contended := stUpdateConcurrently(t, tok, 50)
	close(stop)
	remoteOK := <-remote
	if got := stValue(t, tok); got != ok+remoteOK {
		t.Fatalf("LOST UPDATE: local %d (+%d Contended), remote %d, the state is %d", ok, contended, remoteOK, got)
	}
	sessionStateTurns.mu.Lock()
	left := len(sessionStateTurns.m)
	sessionStateTurns.mu.Unlock()
	if left != 0 {
		t.Fatalf("the per-process turn map keeps %d ids after the updates", left)
	}
	t.Logf("local %d applied, %d Contended; remote %d applied", ok, contended, remoteOK)
}

// The wait between two compare and swap attempts is full jitter, bounded.
func TestSessionState_CasRetryBackoffIsBoundedFullJitter(t *testing.T) {
	for attempt := 0; attempt < sessionStateMaxAttempts; attempt++ {
		ceiling := sessionStateBackoffCeiling(attempt)
		if ceiling <= 0 || ceiling > sessionStateBackoffMax {
			t.Fatalf("attempt %d: ceiling %v outside (0, %v]", attempt, ceiling, sessionStateBackoffMax)
		}
		for i := 0; i < 200; i++ {
			if d := sessionStateBackoff(attempt); d < 0 || d >= ceiling {
				t.Fatalf("attempt %d: wait %v outside [0, %v)", attempt, d, ceiling)
			}
		}
	}
	var total time.Duration
	for attempt := 0; attempt < sessionStateMaxAttempts-1; attempt++ {
		total += sessionStateBackoffCeiling(attempt)
	}
	if total > 50*time.Millisecond {
		t.Fatalf("the worst case wait of one update is %v; it must stay a few ms per retry", total)
	}
}

// ── replicas: two backends on one shared store ─────────────────────

// stReplicas proves that two store instances on one database (two replicas
// of the backend) see one session state: a write on one is read on the
// other, updates alternate without a lost write, and a sign-out on one
// replica stops the old cookie writing on the other.
func stReplicas(t *testing.T, a, b SessionStore) {
	t.Helper()
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	use := func(st SessionStore) { restore := setSpaRevocationStoreForTest(st, nil); t.Cleanup(restore) }

	use(a)
	tok := spaSign(t, "", spaSignedIn())
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	use(b)
	if got := stValue(t, tok); got != 1 {
		t.Fatalf("replica B must read replica A's write: %d", got)
	}
	for i := 0; i < 10; i++ {
		if i%2 == 0 {
			use(a)
		} else {
			use(b)
		}
		stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
		if r.Tag != 0 {
			t.Fatalf("update %d: %#v", i, r)
		}
	}
	use(a)
	if got := stValue(t, tok); got != 11 {
		t.Fatalf("LOST UPDATE across replicas: %d, want 11", got)
	}
	// Another visitor on the other replica sees the fresh value.
	use(b)
	if got := stValue(t, spaSign(t, "", spaSignedIn())); got != 0 {
		t.Fatalf("another session must see the fresh value: %d", got)
	}
	// Sign-out on A; the copied old cookie cannot recreate the record on B.
	use(a)
	if res := spaEnd(t, tok); res.Tag != 0 {
		t.Fatalf("sign-out: %#v", res)
	}
	sid, _ := tokenIdentity(spaTestSecret, tok)
	use(b)
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	if _, found, err := asStateStore(t, b).loadState(sid); found || err != nil {
		t.Fatalf("SECURITY: the signed-out id has a record on replica B: found=%v err=%v", found, err)
	}
}

func TestSessionState_ReplicasShareTheState_SQLite(t *testing.T) {
	path := filepath.Join(t.TempDir(), "shared.db")
	a, err := newSQLiteStore(path, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = a.Close() })
	b, err := newSQLiteStore(path, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = b.Close() })
	stReplicas(t, a, b)
}

func TestSessionState_ReplicasShareTheState_Redis(t *testing.T) {
	mr, err := miniredis.Run()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(mr.Close)
	a, err := newRedisStore(mr.Addr(), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = a.Close() })
	b, err := newRedisStore(mr.Addr(), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = b.Close() })
	stReplicas(t, a, b)
}

func TestSessionState_ReplicasShareTheState_Postgres(t *testing.T) {
	dsn := liveAnalyticsCluster(t, "session-state-replicas")
	a, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = a.Close() })
	b, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = b.Close() })
	stReplicas(t, a, b)
}

// ── a store that fails part way ────────────────────────────────────

// faultyStateStore is a memory store whose state reads or writes fail on
// demand, with an error text that carries the canary (a driver may put a
// value in its error). The kernel must fail closed and never pass that text
// on.
type faultyStateStore struct {
	*memoryStore
	mu        sync.Mutex
	failLoad  bool
	failWrite bool
}

func (f *faultyStateStore) loadState(sid string) (sessionStateRow, bool, error) {
	f.mu.Lock()
	fail := f.failLoad
	f.mu.Unlock()
	if fail {
		return sessionStateRow{}, false, fmt.Errorf("driver: read of %s failed near %q", sid, stCanary)
	}
	return f.memoryStore.loadState(sid)
}

func (f *faultyStateStore) casState(sid string, prev int64, body []byte, exp time.Time) (bool, error) {
	f.mu.Lock()
	fail := f.failWrite
	f.mu.Unlock()
	if fail {
		return false, fmt.Errorf("driver: write of %s failed near %q", sid, stCanary)
	}
	return f.memoryStore.casState(sid, prev, body, exp)
}

func TestSessionState_StoreFailingPartWayFailsClosedAndLeaksNothing(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	mem := newMemoryStore(time.Minute)
	t.Cleanup(func() { _ = mem.Close() })
	st := &faultyStateStore{memoryStore: mem}
	restore := setSpaRevocationStoreForTest(st, nil)
	t.Cleanup(restore)

	tok := spaSign(t, "", spaSignedIn())
	sid, _ := tokenIdentity(spaTestSecret, tok)
	setItem := func(any) any { return stCanaryInt }
	var r SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stUpdate(setItem), &r))
	if r.Tag != 0 {
		t.Fatalf("seed: %#v", r)
	}

	check := func(what string, r SkyResult[any, any]) {
		t.Helper()
		if errCode(r) != sessionErrStoreUnavailable {
			t.Fatalf("%s: a failing store must fail closed with StoreUnavailable: %#v", what, r)
		}
		text := fmt.Sprintf("%#v %v", r.ErrValue, r.ErrValue)
		for _, secret := range []string{stCanary, fmt.Sprint(stCanaryInt), sid, tok} {
			if strings.Contains(text, secret) {
				t.Fatalf("SECURITY: %s: the error carries %q: %s", what, secret, text)
			}
		}
	}

	st.mu.Lock()
	st.failLoad = true
	st.mu.Unlock()
	var g SkyResult[any, any]
	stRequest(t, false, tok, stHandler(stGet(), &g))
	check("get with the read failing", g)
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	check("update with the read failing", r)

	st.mu.Lock()
	st.failLoad, st.failWrite = false, true
	st.mu.Unlock()
	stRequest(t, false, tok, stHandler(stUpdate(stInc), &r))
	check("update with the write failing", r)

	st.mu.Lock()
	st.failWrite = false
	st.mu.Unlock()
	if got := stValue(t, tok); got != stCanaryInt {
		t.Fatalf("a failed write must change nothing: %d", got)
	}
}

// stCanaryInt is the Int form of the canary for the Int test codec.
const stCanaryInt = 73917391

// ── the Sky.Live slot on the real paths ────────────────────────────

// A rotation (sign-in, change of user) and Live.endSession clear the slot:
// the state of one identity never follows the session to the next.
func TestSessionState_LiveRotationAndEndSessionClearTheSlot(t *testing.T) {
	prev := sessionStateOn.Load()
	sessionStateOn.Store(true)
	t.Cleanup(func() { sessionStateOn.Store(prev) })
	restoreEnv := withEnvVars(t, "dev", "")
	defer restoreEnv()

	app := newRotationTestApp(t)
	sid, _ := mintSession(t, app, "sky_sid")
	sess := mustGet(t, app, sid)
	sess.app.Store(app)
	bump := func() {
		var r SkyResult[any, any]
		runWithLiveSession(sess, func() { r = forceTask(stUpdate(stInc)) })
		if r.Tag != 0 {
			t.Fatalf("Live update: %#v", r)
		}
	}
	value := func() int {
		var g SkyResult[any, any]
		runWithLiveSession(sess, func() { g = forceTask(stGet()) })
		return AsInt(g.OkValue)
	}
	bump()
	bump()
	if value() != 2 {
		t.Fatalf("Live state: %d", value())
	}
	sess.mu.Lock()
	newSid := app.rotateSessionLocked(sess, "")
	sess.mu.Unlock()
	if newSid == sid {
		t.Fatal("fixture: the rotation kept the id")
	}
	if got := value(); got != 0 {
		t.Fatalf("SECURITY: the state followed a rotation to the new identity: %d", got)
	}
	bump()
	var res any
	runWithLiveSession(sess, func() { res = Live_endSession(nil).(func() any)() })
	if isErrResult(res) {
		t.Fatalf("endSession: %v", res)
	}
	if body, _ := sess.stateSlot.snapshot(); body != nil {
		t.Fatalf("SECURITY: Live.endSession left the state: %s", body)
	}
}

// The same operations give the same trace of values on Sky.Spa (the request
// scope over a store) and Sky.Live (the session slot).
func TestSessionState_SpaAndLiveGiveTheSameTrace(t *testing.T) {
	withSessionStateOn(t)
	type step struct {
		update bool
	}
	steps := []step{{true}, {true}, {false}, {true}, {false}}
	spaTok := spaSign(t, "", spaSignedIn())
	sess := &liveSession{model: map[string]any{}}
	var spaTrace, liveTrace []int
	for _, s := range steps {
		var a, b SkyResult[any, any]
		task := func() any {
			if s.update {
				return stUpdate(stInc)
			}
			return stGet()
		}
		stRequest(t, false, spaTok, stHandler(task(), &a))
		runWithLiveSession(sess, func() { b = forceTask(task()) })
		if a.Tag != 0 || b.Tag != 0 {
			t.Fatalf("step: %#v %#v", a, b)
		}
		spaTrace = append(spaTrace, AsInt(a.OkValue))
		liveTrace = append(liveTrace, AsInt(b.OkValue))
	}
	if fmt.Sprint(spaTrace) != fmt.Sprint(liveTrace) || fmt.Sprint(spaTrace) != "[1 2 2 3 3]" {
		t.Fatalf("Sky.Spa %v and Sky.Live %v must give the trace [1 2 2 3 3]", spaTrace, liveTrace)
	}
}
