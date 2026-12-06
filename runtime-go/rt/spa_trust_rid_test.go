//go:build !js

package rt

// Gates for v0.33.0 P3 of Sky.Spa signed values (spa_trust.go,
// spa_version_record.go, spa_caps.go): at-most-once for an RPC that changes
// a tracked source, the bounds of a request, and bounded memory.
//
// The attacks and faults: a retry after a lost answer (the effect must not
// run twice), a retry while the first run is still going, a first run that
// never committed, an answer too large or with a cookie to keep, a request
// over a bound, and a flood of pages for one session.

import (
	"net/http"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/alicebob/miniredis/v2"
)

// tracked runs one RPC that changes source 1 the way the generated backend
// runs it: the check, the claim, the effect, the answer. It returns the
// status and the answer, and counts the effect.
func (p *page) tracked(rid string, values, answer map[uint16]string, effects *int, body string) (int, SkyResponse) {
	t := p.e.t
	tok, tags := p.client.headers()
	hdr := map[string]any{}
	if tok != "" {
		hdr["X-Sky-Page"] = tok
	}
	if tags != "" {
		hdr["X-Sky-Tags"] = tags
	}
	req := SkyRequest{Method: "POST", Path: "/_rpc/Upgrade", Headers: hdr, Cookies: p.cookies,
		Query: map[string]any{"rid": rid}}
	var entries []any
	for id, js := range values {
		entries = append(entries, jsonInt(int(id))+" "+root(t, js)+" "+root(t, `"Basic"`))
	}
	res := Spa_trustCheck(req, entries).(SkyResult[any, any])
	if res.Tag != 0 {
		r := res.ErrValue.(SkyResponse)
		return r.Status, r
	}
	claim := Spa_trustClaim(res.OkValue).(SkyResult[any, any])
	if claim.Tag != 0 {
		r := claim.ErrValue.(SkyResponse)
		return r.Status, r
	}
	*effects++
	var issue []any
	for id, js := range answer {
		issue = append(issue, jsonInt(int(id))+" "+root(t, js))
	}
	out := Spa_trustIssue(claim.OkValue, issue,
		SkyResponse{Status: 200, ContentType: "application/json", Body: body}).(SkyResponse)
	return out.Status, out
}

func TestSpaTrust_ARetriedRequestRunsItsEffectOnce(t *testing.T) {
	for _, withSession := range []bool{false, true} {
		e := newTrustEnv(t, withSession)
		var cookies map[string]string
		if withSession {
			cookies, _ = signedCookie(t, map[string]any{"p0": "alice"})
		}
		p := e.open(cookies, map[uint16]string{1: `"Basic"`})
		effects := 0
		st, first := p.tracked("n1-1", map[uint16]string{1: `"Basic"`}, map[uint16]string{1: `"Pro"`}, &effects, `{"plan":"Pro"}`)
		if st != 200 || effects != 1 {
			t.Fatalf("the first run: %d effects=%d", st, effects)
		}
		// The answer is lost: the client retries with the same id and the
		// values it held before (now stale on the server).
		before := spaTrustReplayCount.Load()
		st, again := p.tracked("n1-1", map[uint16]string{1: `"Basic"`}, map[uint16]string{1: `"Pro"`}, &effects, `{"plan":"Pro"}`)
		if st != 200 || effects != 1 {
			t.Fatalf("a retry must not run the effect again: %d effects=%d %s", st, effects, again.Body)
		}
		if again.Body != first.Body {
			t.Fatalf("a retry gets the first answer: %q vs %q", again.Body, first.Body)
		}
		h1, h2 := canonicalHeaders(first.Headers), canonicalHeaders(again.Headers)
		if h1["X-Sky-Tags"] != h2["X-Sky-Tags"] || h1["X-Sky-Page"] != h2["X-Sky-Page"] || h2["X-Sky-Rpc-Replayed"] != "1" {
			t.Fatalf("the replay carries the first answer's tags and token: %v / %v", h1, h2)
		}
		if spaTrustReplayCount.Load() != before+1 {
			t.Fatal("the replay must be counted")
		}
		// The replayed tags are good: the page goes on.
		p.client.answer(h2["X-Sky-Page"], h2["X-Sky-Tags"])
		if st, _ := p.tracked("n1-2", map[uint16]string{1: `"Pro"`}, map[uint16]string{1: `"Gold"`}, &effects, `{}`); st != 200 || effects != 2 {
			t.Fatalf("a new id runs: %d effects=%d", st, effects)
		}
	}
}

func TestSpaTrust_ARetryWhileTheFirstRunsGets503ThenAReload(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	tok, tags := p.client.headers()
	req := SkyRequest{Path: "/_rpc/Upgrade", Query: map[string]any{"rid": "n2-1"},
		Headers: map[string]any{"X-Sky-Page": tok, "X-Sky-Tags": tags}}
	res := Spa_trustCheck(req, []any{}).(SkyResult[any, any])
	if res.Tag != 0 {
		t.Fatal("check")
	}
	if claim := Spa_trustClaim(res.OkValue).(SkyResult[any, any]); claim.Tag != 0 {
		t.Fatal("claim")
	}
	// The first run never answers (it is still going, or its process died).
	r2 := Spa_trustCheck(req, []any{}).(SkyResult[any, any])
	if r2.Tag == 0 {
		t.Fatal("a retry of a pending id must not run")
	}
	busy := r2.ErrValue.(SkyResponse)
	if busy.Status != http.StatusServiceUnavailable || canonicalHeaders(busy.Headers)["Retry-After"] == "" {
		t.Fatalf("a fresh pending id answers 503 with Retry-After: %d %v", busy.Status, busy.Headers)
	}
	// Past spaRidPendingFresh the first run is taken as lost: a reload, and
	// the effect never runs again.
	resp, _ := spaTrustCheckAt(e.keys, req, nil, time.Now().Add(spaRidPendingFresh+time.Second))
	late, ok := resp.(SkyResponse)
	if !ok || late.Status != http.StatusConflict || canonicalHeaders(late.Headers)["X-Sky-Status"] != "reload" {
		t.Fatalf("a lost first run answers 409 reload: %#v", resp)
	}
}

func TestSpaTrust_AnAnswerNotKeptMakesTheRetryReload(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	effects := 0
	big := `{"x":"` + strings.Repeat("a", spaRidAnswerMax) + `"}`
	if st, _ := p.tracked("n3-1", nil, map[uint16]string{1: `"Pro"`}, &effects, big); st != 200 {
		t.Fatal(st)
	}
	st, resp := p.tracked("n3-1", nil, map[uint16]string{1: `"Pro"`}, &effects, big)
	if st != http.StatusConflict || !strings.Contains(resp.Body, "spa_done") || effects != 1 {
		t.Fatalf("an answer over the bound is not kept; the retry reloads: %d %s effects=%d", st, resp.Body, effects)
	}
	if strings.Contains(resp.Body, "aaaa") {
		t.Fatal("the reload carries no values")
	}
}

func TestSpaTrust_AnAnswerWithACookieIsNotKept(t *testing.T) {
	out := addSetCookie(SkyResponse{Status: 200, Body: "{}"}, "x=1; Path=/")
	if spaSaveAnswer(out) != nil {
		t.Fatal("an answer that sets a cookie must not be saved in the store")
	}
	if a := spaSaveAnswer(SkyResponse{Status: 200, Body: "{}", Headers: map[string]string{"X-Sky-Page": "t"}}); a == nil || a.status != 200 {
		t.Fatal("a small answer is kept")
	}
}

func TestSpaTrust_ANewRequestWhilePendingIsKept(t *testing.T) {
	// A record keeps spaRidDoneMax done ids and spaRidPendingMax pending ones.
	now := time.Now()
	rec := spaPageRecord{sources: map[uint16]spaSourceVersion{}}
	for i := 0; i < spaRidPendingMax; i++ {
		var ok bool
		rec, ok = spaWithRid(rec, spaRidSlot{rid: "p" + jsonInt(i), state: spaRidPending, at: uint32(now.Unix())}, now)
		if !ok {
			t.Fatal("room for pending ids")
		}
	}
	if _, ok := spaWithRid(rec, spaRidSlot{rid: "px", state: spaRidPending, at: uint32(now.Unix())}, now); ok {
		t.Fatal("no room past spaRidPendingMax fresh pending ids")
	}
	// Later the old pendings are stale: they become done without an answer.
	later := now.Add(spaRidPendingFresh + time.Second)
	rec, ok := spaWithRid(rec, spaRidSlot{rid: "px", state: spaRidPending, at: uint32(later.Unix())}, later)
	if !ok {
		t.Fatal("stale pending ids free their room")
	}
	if s := rec.rid("p0"); s == nil || s.state != spaRidDoneNoAnswer {
		t.Fatalf("a stale pending id is done with no answer: %+v", s)
	}
	for i := 0; i < 10; i++ {
		rec, _ = spaWithRid(rec, spaRidSlot{rid: "d" + jsonInt(i), state: spaRidDone, at: uint32(later.Unix()),
			answer: &spaSavedAnswer{status: 200, body: "{}"}}, later)
	}
	done := 0
	for _, x := range rec.rids {
		if x.state != spaRidPending {
			done++
		}
	}
	if done != spaRidDoneMax || rec.rid("d9") == nil || rec.rid("d0") != nil {
		t.Fatalf("only the newest done ids are kept: %d", done)
	}
}

func TestSpaPageRecord_RidSectionRoundTripAndBound(t *testing.T) {
	rec := spaPageRecord{v: 3, sources: map[uint16]spaSourceVersion{1: {version: 3, root: [16]byte{7}}},
		rids: []spaRidSlot{
			{rid: "a-1", state: spaRidDoneNoAnswer, at: 10},
			{rid: "a-2", state: spaRidDone, at: 11, answer: &spaSavedAnswer{status: 200, contentType: "application/json",
				headers: [][2]string{{"X-Sky-Page", "tok"}, {"X-Sky-Tags", "1.3.x"}}, body: `{"a":1}`}},
			{rid: "a-3", state: spaRidPending, at: 12},
		}}
	got, err := decodeSpaPageRecord(1, rec.encode())
	if err != nil || len(got.rids) != 3 || got.rids[1].answer == nil || got.rids[1].answer.body != `{"a":1}` ||
		got.rids[1].answer.headers[1][1] != "1.3.x" || got.rids[2].state != spaRidPending || got.sources[1].root[0] != 7 {
		t.Fatalf("round trip: %+v %v", got, err)
	}
	// A format-1 body (written before P3) still decodes.
	old := []byte{1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0}
	if r, err := decodeSpaPageRecord(1, old); err != nil || r.v != 2 {
		t.Fatalf("format 1: %+v %v", r, err)
	}
	// A truncated request section does not decode.
	b := rec.encode()
	if _, err := decodeSpaPageRecord(1, b[:len(b)-3]); err == nil {
		t.Fatal("a truncated body must not decode")
	}
	// The body never passes spaPageRecordMax: saved answers go first.
	for i := 0; i < 12; i++ {
		rec.rids = append(rec.rids, spaRidSlot{rid: "b" + jsonInt(i), state: spaRidDone,
			answer: &spaSavedAnswer{status: 200, body: strings.Repeat("x", spaRidAnswerMax-64)}})
	}
	if n := len(rec.encode()); n > spaPageRecordMax {
		t.Fatalf("the record body must stay within its bound: %d", n)
	}
}

func TestSpaTrust_RequestBounds(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	vals := map[uint16]string{1: `"Basic"`}
	cases := []struct {
		name   string
		edit   func(tok, tags string) (string, string)
		status int
	}{
		{"tags count", func(tok, tags string) (string, string) {
			return tok, tags + strings.Repeat(",9.0.AAAAAAAAAAAAAAAAAAAAAA", spaTagsMax)
		}, http.StatusBadRequest},
		{"tags bytes", func(tok, tags string) (string, string) {
			return tok, tags + "," + strings.Repeat("x", spaTagsHeaderMax)
		}, http.StatusRequestEntityTooLarge},
		{"page token bytes", func(tok, tags string) (string, string) {
			return tok + strings.Repeat("A", spaPageHeaderMax), tags
		}, http.StatusBadRequest},
	}
	for _, c := range cases {
		before := spaCapCount.Load()
		st, resp := p.callWith(vals, nil, nil, c.edit)
		if st != c.status || !strings.Contains(resp.Body, "spa_cap") {
			t.Fatalf("%s: %d %s", c.name, st, resp.Body)
		}
		if spaCapCount.Load() != before+1 {
			t.Fatalf("%s: the refusal must be counted", c.name)
		}
	}
	// A witness over its bounds: 413 before any hash.
	res := Spa_trustCheck(SkyRequest{Path: "/_rpc/Delete"}, []any{"1 " + spaWitnessOverCap + " " + root(t, `[]`)}).(SkyResult[any, any])
	if res.Tag == 0 || res.ErrValue.(SkyResponse).Status != http.StatusRequestEntityTooLarge {
		t.Fatalf("a witness over its bounds gets 413: %#v", res)
	}
	if st, _ := p.call(vals, nil, nil); st != 200 {
		t.Fatalf("an honest request within the bounds passes: %d", st)
	}
}

func TestSpaWitness_Bounds(t *testing.T) {
	if spaWitnessOver("0:1:" + spaB64.EncodeToString([]byte(`"a"`)) + ":") {
		t.Fatal("a small witness is within its bounds")
	}
	if !spaWitnessOver(strings.Repeat("a", spaWitnessMax+1)) {
		t.Fatal("witness text")
	}
	if !spaWitnessOver("0:2:" + strings.Repeat("A", spaWitnessElemMax*2) + ":") {
		t.Fatal("witness element")
	}
	if !spaWitnessOver("0:2:AA:" + strings.Repeat("A,", spaWitnessDepthMax) + "A") {
		t.Fatal("witness depth")
	}
	body := spaWitnessKey + "0~" + strings.Repeat("a", spaWitnessMax+1) + `"}`
	if got := Spa_trustWitnessRoot(body, 0, "", `"a"`); got != spaWitnessOverCap {
		t.Fatalf("the backend kernel marks a witness over its bounds: %v", got)
	}
}

// One signed session keeps at most spaPagesPerSid version records on every
// store; anonymous records are not counted by session.
func exercisePagesPerSid(t *testing.T, st SessionStore, count func(prefix string) int) {
	t.Helper()
	pv := asPageStore(t, st)
	sid := "cap-" + generateSkySessionID()
	exp := time.Now().Add(time.Hour)
	var keys []string
	for i := 0; i < spaPagesPerSid+6; i++ {
		key := spaPageRecordKey(sid, newSpaPageID())
		keys = append(keys, key)
		// Later pages expire later (each was written later).
		if ok, err := pv.casPageVersion(key, 0, spaPageRecord{}.encode(), exp.Add(time.Duration(i)*time.Second)); err != nil || !ok {
			t.Fatalf("write %d: %v %v", i, ok, err)
		}
	}
	if n := count("spa-pv:" + sid + ":"); n != spaPagesPerSid {
		t.Fatalf("a session keeps %d records, has %d", spaPagesPerSid, n)
	}
	if _, found, _, _ := pv.loadPageVersion(keys[0], ""); found {
		t.Fatal("the oldest page's record is dropped")
	}
	if _, found, _, _ := pv.loadPageVersion(keys[len(keys)-1], ""); !found {
		t.Fatal("the newest page's record is kept")
	}
	for i := 0; i < spaPagesPerSid+3; i++ {
		if ok, _ := pv.casPageVersion(spaPageRecordKey("", newSpaPageID()), 0, spaPageRecord{}.encode(), exp); !ok {
			t.Fatal("anon write")
		}
	}
	if n := count("spa-pv:anon:"); n < spaPagesPerSid+3 {
		t.Fatalf("anonymous records are not counted by session: %d", n)
	}
}

func TestSpaPagesPerSid_Memory(t *testing.T) {
	st := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = st.Close() })
	exercisePagesPerSid(t, st, func(prefix string) int {
		st.mu.RLock()
		defer st.mu.RUnlock()
		n := 0
		for k := range st.pageVersions {
			if strings.HasPrefix(k, prefix) {
				n++
			}
		}
		return n
	})
}

func TestSpaPagesPerSid_SQLite(t *testing.T) {
	st, err := newSQLiteStore(filepath.Join(t.TempDir(), "s.db"), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exercisePagesPerSid(t, st, func(prefix string) int {
		var n int
		_ = st.db.QueryRow(`SELECT count(*) FROM sky_spa_page_versions WHERE key >= ? AND key < ?`,
			prefix, prefix[:len(prefix)-1]+";").Scan(&n)
		return n
	})
}

func TestSpaPagesPerSid_Redis(t *testing.T) {
	mr, err := miniredis.Run()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(mr.Close)
	st, err := newRedisStore(mr.Addr(), time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exercisePagesPerSid(t, st, func(prefix string) int {
		n := 0
		for _, k := range mr.Keys() {
			if strings.HasPrefix(k, redisPageVersionPrefix+prefix) {
				n++
			}
		}
		return n
	})
}

func TestSpaPagesPerSid_Postgres(t *testing.T) {
	dsn := liveAnalyticsCluster(t, "spa-pages-per-sid")
	st, err := newPostgresStore(dsn, time.Hour, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	exercisePagesPerSid(t, st, func(prefix string) int {
		var n int
		_ = st.db.QueryRow(`SELECT count(*) FROM sky_spa_page_versions WHERE key >= $1 AND key < $2`,
			prefix, prefix[:len(prefix)-1]+";").Scan(&n)
		return n
	})
}

func TestSpaPageRecords_MemoryIsBounded(t *testing.T) {
	prev := spaMemPageRecordsMax
	spaMemPageRecordsMax = 50
	t.Cleanup(func() { spaMemPageRecordsMax = prev })
	st := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = st.Close() })
	exp := time.Now().Add(time.Hour)
	for i := 0; i < 200; i++ {
		_, _ = st.casPageVersion(spaPageRecordKey("", newSpaPageID()), 0, spaPageRecord{}.encode(), exp)
	}
	st.mu.RLock()
	n := len(st.pageVersions)
	st.mu.RUnlock()
	if n > 50 {
		t.Fatalf("the memory records are bounded: %d", n)
	}
}

func TestSpaEndedNotes_AreBounded(t *testing.T) {
	now := time.Now()
	for i := 0; i < spaEndedNotesMax+100; i++ {
		spaNoteEnded("note-"+jsonInt(i), false, now)
	}
	spaEndedNotesMu.Lock()
	n := len(spaEndedNotes)
	spaEndedNotesMu.Unlock()
	if n > spaEndedNotesMax {
		t.Fatalf("the notes are bounded: %d", n)
	}
	// Expired notes are swept to make room.
	later := now.Add(2 * spaEndedNoteTTL)
	spaNoteEnded("fresh", true, later)
	if ended, ok := spaTakeEndedNote("fresh", later); !ok || !ended {
		t.Fatal("a fresh note is kept once old ones expire")
	}
	spaEndedNotesMu.Lock()
	spaEndedNotes = map[string]spaEndedNote{}
	spaEndedNotesMu.Unlock()
}
