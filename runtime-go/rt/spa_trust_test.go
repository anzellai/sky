//go:build !js

package rt

// Gates for the Sky.Spa signed-value kernels (spa_trust.go): the request
// check and the answer issue, run the way the generated backend runs them.
// Source 1 is `plan` (a server arm writes it), source 2 is `note`.
//
// The attacks: a forged value under a genuine tag (attack 2 of the trust
// review: the client sends `plan = Pro`), a value the server has since
// replaced (replay), a tag moved to another field, a tag from another page or
// session, a dropped tag, a missing, forged or expired page token, and a
// cookie that was signed out. The honest paths: the seed's tags pass, an
// answer's new tags pass, two tabs never refuse each other, init's value
// with no tag passes on a page that never changed it.

import (
	"encoding/json"
	"net/http"
	"strings"
	"testing"
	"time"
)

type trustEnv struct {
	t     *testing.T
	keys  *spaTrustKeys
	store *memoryStore
}

func newTrustEnv(t *testing.T, withSession bool) *trustEnv {
	t.Helper()
	t.Setenv("SKY_DATA_DIR", t.TempDir())
	t.Setenv("ENV", "development")
	secret := secretReveal(Spa_sessionSecret(nil))
	keys, err := spaDeriveTrustKeys([]byte(secret), spaBuildID("wire-1", "1 field:plan\n2 field:note"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(setSpaTrustKeys(keys))
	prevWS := spaTrustWithSession.Load()
	spaTrustWithSession.Store(withSession)
	t.Cleanup(func() { spaTrustWithSession.Store(prevWS) })
	st := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = st.Close() })
	if withSession {
		t.Cleanup(setSpaRevocationStoreForTest(st, nil))
	} else {
		t.Cleanup(setSpaPageStoreForTest(st))
	}
	return &trustEnv{t: t, keys: keys, store: st}
}

func root(t *testing.T, js string) string {
	t.Helper()
	r := SpaTagRoot(js)
	if r == "" {
		t.Fatalf("no root for %s", js)
	}
	return r
}

// page is one browser tab: its cookies, token and tags, as the client keeps them.
type page struct {
	e       *trustEnv
	cookies map[string]string
	client  *spaClientTrust
}

func (e *trustEnv) open(cookies map[string]string, seed map[uint16]string) *page {
	var entries []any
	for id, js := range seed {
		entries = append(entries, jsonInt(int(id))+" "+root(e.t, js))
	}
	meta := AsString(Spa_trustSeed(SkyRequest{Path: "/", Cookies: cookies}, entries))
	p := &page{e: e, cookies: cookies, client: &spaClientTrust{tags: map[string][]string{}}}
	p.client.seed(metaContent(meta, "sky-page"), metaContent(meta, "sky-tags"))
	return p
}

func jsonInt(n int) string { b, _ := json.Marshal(n); return string(b) }

func metaContent(meta, name string) string {
	i := strings.Index(meta, `name="`+name+`" content="`)
	if i < 0 {
		return ""
	}
	rest := meta[i+len(`name="`+name+`" content="`):]
	return rest[:strings.Index(rest, `"`)]
}

// call sends values (source id to JSON) with this page's token and tags, and
// on success issues the answer's values. It returns the status (200 on a pass).
func (p *page) call(values map[uint16]string, inits map[uint16]string, answer map[uint16]string) (int, SkyResponse) {
	return p.callWith(values, inits, answer, nil)
}

func (p *page) callWith(values, inits, answer map[uint16]string, edit func(tok, tags string) (string, string)) (int, SkyResponse) {
	t := p.e.t
	tok, tags := p.client.headers()
	if edit != nil {
		tok, tags = edit(tok, tags)
	}
	hdr := map[string]any{}
	if tok != "" {
		hdr["X-Sky-Page"] = tok
	}
	if tags != "" {
		hdr["X-Sky-Tags"] = tags
	}
	req := SkyRequest{Method: "POST", Path: "/_rpc/Export", Headers: hdr, Cookies: p.cookies}
	var entries []any
	for id, js := range values {
		init := `"Basic"`
		if v, ok := inits[id]; ok {
			init = v
		}
		entries = append(entries, jsonInt(int(id))+" "+root(t, js)+" "+root(t, init))
	}
	res := Spa_trustCheck(req, entries).(SkyResult[any, any])
	if res.Tag != 0 {
		r := res.ErrValue.(SkyResponse)
		return r.Status, r
	}
	var issue []any
	for id, js := range answer {
		issue = append(issue, jsonInt(int(id))+" "+root(t, js))
	}
	out := Spa_trustIssue(res.OkValue, issue, SkyResponse{Status: 200, Body: "{}"}).(SkyResponse)
	if out.Status != 200 {
		return out.Status, out
	}
	h := canonicalHeaders(out.Headers)
	p.client.answer(h["X-Sky-Page"], h["X-Sky-Tags"])
	return 200, out
}

func TestSpaTrust_SeedTagsPassAndAForgedValueIsRefused(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	if st, _ := p.call(map[uint16]string{1: `"Basic"`}, nil, nil); st != 200 {
		t.Fatalf("the seed's own value must pass: %d", st)
	}
	before := spaTrustForgeCount.Load()
	// Attack 2: the client sends plan = Pro under the tag of Basic.
	st, resp := p.call(map[uint16]string{1: `"Pro"`}, nil, nil)
	if st != http.StatusBadRequest || !strings.Contains(resp.Body, "spa_forge") {
		t.Fatalf("a forged value must get 400: %d %s", st, resp.Body)
	}
	if strings.Contains(resp.Body, "Pro") {
		t.Fatal("the refusal must not echo the value")
	}
	if spaTrustForgeCount.Load() != before+1 {
		t.Fatal("the forge must be counted")
	}
}

func TestSpaTrust_AnOldValueReplayIsStale(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	oldTok, oldTags := p.client.headers()
	// The server upgrades the plan: the answer tags Pro at a new version.
	if st, _ := p.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	if st, _ := p.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != 200 {
		t.Fatalf("the new value with its new tag must pass: %d", st)
	}
	// The server downgrades: the client replays the old Pro with the old tag.
	if st, _ := p.call(nil, nil, map[uint16]string{1: `"Basic"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	before := spaTrustStaleCount.Load()
	st, resp := p.callWith(map[uint16]string{1: `"Pro"`}, nil, nil, nil)
	if st != http.StatusConflict || !strings.Contains(resp.Body, "spa_stale") {
		t.Fatalf("a replaced value must get 409 stale: %d %s", st, resp.Body)
	}
	if strings.Contains(resp.Body, "Pro") || strings.Contains(resp.Body, "Basic") {
		t.Fatal("a 409 carries no values")
	}
	if spaTrustStaleCount.Load() != before+1 {
		t.Fatal("the stale refusal must be counted")
	}
	// The seed's tag for Basic (version 0) with the seed's token: Basic is
	// the current value again, so the old tag of an unchanged value passes.
	st, _ = p.callWith(map[uint16]string{1: `"Basic"`}, nil, nil, func(string, string) (string, string) {
		return oldTok, oldTags
	})
	if st != 200 {
		t.Fatalf("an old tag of the current value must pass: %d", st)
	}
}

func TestSpaTrust_ATagMovedToAnotherFieldIsRefused(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Pro"`, 2: `"hello"`})
	// The tag of source 1 (plan) sent as source 2's (note), with plan's value.
	st, _ := p.callWith(map[uint16]string{2: `"Pro"`}, map[uint16]string{2: `""`}, nil,
		func(tok, tags string) (string, string) {
			var out []string
			for _, x := range strings.Split(tags, ",") {
				if strings.HasPrefix(x, "1.") {
					out = append(out, "2."+strings.TrimPrefix(x, "1."))
				}
			}
			return tok, strings.Join(out, ",")
		})
	if st != http.StatusBadRequest {
		t.Fatalf("a swapped tag must get 400: %d", st)
	}
}

func TestSpaTrust_TwoTabsDoNotRefuseEachOther(t *testing.T) {
	e := newTrustEnv(t, false)
	a := e.open(nil, map[uint16]string{1: `"Basic"`})
	b := e.open(nil, map[uint16]string{1: `"Basic"`})
	for i := 0; i < 3; i++ {
		if st, _ := a.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
			t.Fatal(st)
		}
		if st, _ := a.call(nil, nil, map[uint16]string{1: `"Basic"`}); st != 200 {
			t.Fatal(st)
		}
	}
	if st, _ := b.call(map[uint16]string{1: `"Basic"`}, nil, nil); st != 200 {
		t.Fatalf("tab B must not be refused for tab A's writes: %d", st)
	}
	// A tag of tab A used on tab B is refused (it is bound to A's page).
	_, aTags := a.client.headers()
	st, _ := b.callWith(map[uint16]string{1: `"Basic"`}, map[uint16]string{1: `"x"`}, nil,
		func(tok, _ string) (string, string) { return tok, aTags })
	if st != http.StatusBadRequest {
		t.Fatalf("a tag from another page must get 400: %d", st)
	}
}

func TestSpaTrust_DroppedTag(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	drop := func(tok, _ string) (string, string) { return tok, "" }
	// init's value, never changed on the page: passes with no tag.
	if st, _ := p.callWith(map[uint16]string{1: `"Basic"`}, nil, nil, drop); st != 200 {
		t.Fatalf("init's value with no tag on an unchanged page must pass: %d", st)
	}
	// Any other value with no tag: 400.
	if st, _ := p.callWith(map[uint16]string{1: `"Pro"`}, nil, nil, drop); st != http.StatusBadRequest {
		t.Fatalf("a value with no tag must get 400: %d", st)
	}
	// Once the page changed the source, init's value with no tag is stale.
	if st, _ := p.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatal(st)
	}
	if st, _ := p.callWith(map[uint16]string{1: `"Basic"`}, nil, nil, drop); st != http.StatusConflict {
		t.Fatalf("init's value with no tag after a change must get 409: %d", st)
	}
}

func TestSpaTrust_PageToken(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	vals := map[uint16]string{1: `"Basic"`}
	for name, edit := range map[string]func(tok, tags string) (string, string){
		"missing": func(_, tags string) (string, string) { return "", tags },
		"forged": func(tok, tags string) (string, string) {
			b := []byte(tok)
			if b[3] == 'A' {
				b[3] = 'B'
			} else {
				b[3] = 'A'
			}
			return string(b), tags
		},
		"garbage": func(_, tags string) (string, string) { return "not-a-token", tags },
	} {
		// A value that is not init's: only a page the server answered holds it.
		st, resp := p.callWith(vals, map[uint16]string{1: `"Pro"`}, nil, edit)
		if st != http.StatusConflict || canonicalHeaders(resp.Headers)["X-Sky-Status"] != "reload" {
			t.Fatalf("%s token: want 409 reload, got %d %v", name, st, resp.Headers)
		}
	}
	// No token, and only init's values: the first RPC of a page with no
	// server render (no answer has reached it). It starts a page, and the
	// answer carries the token (v0.33.0 P2: before, it was told to reload,
	// and so was the page it loaded again).
	fresh := &page{e: e, client: &spaClientTrust{tags: map[string][]string{}}}
	if st, resp := fresh.call(vals, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatalf("init's values with no token start a page: %d %s", st, resp.Body)
	}
	if tok, _ := fresh.client.headers(); tok == "" {
		t.Fatal("the answer must carry the new page's token")
	}
	if st, _ := fresh.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != 200 {
		t.Fatalf("the new page's next RPC carries the tagged value: %d", st)
	}
	// Expired: a token issued 25 hours ago.
	tok, _ := p.client.headers()
	pt, err := e.keys.verifyPageToken("", tok, time.Now())
	if err != nil {
		t.Fatal(err)
	}
	pt.issuedAt = uint32(time.Now().Add(-25 * time.Hour).Unix())
	old := e.keys.mintPageToken("", pt)
	if _, err := e.keys.verifyPageToken("", old, time.Now()); err != errSpaPageExpired {
		t.Fatalf("a 25-hour-old token must be expired: %v", err)
	}
	// No token and no signed value: a new page (the init RPC with no render).
	req := SkyRequest{Path: "/_rpc/SpaInit_"}
	res := Spa_trustCheck(req, []any{}).(SkyResult[any, any])
	if res.Tag != 0 {
		t.Fatal("a request with no token and no signed value starts a page")
	}
	out := Spa_trustIssue(res.OkValue, []any{}, SkyResponse{Status: 200}).(SkyResponse)
	if canonicalHeaders(out.Headers)["X-Sky-Page"] == "" {
		t.Fatal("the answer must carry the new page's token")
	}
	// Every answer reissues the token.
	_, resp := p.call(vals, nil, nil)
	if canonicalHeaders(resp.Headers)["X-Sky-Page"] == "" {
		t.Fatal("every answer reissues the token")
	}
}

func signedCookie(t *testing.T, claims map[string]any) (map[string]string, string) {
	t.Helper()
	res := Spa_signSession(Spa_sessionSecret(nil), "", claims).(SkyResult[any, any])
	if res.Tag != 0 {
		t.Fatalf("sign: %#v", res)
	}
	tok := res.OkValue.(string)
	c, _ := okClaims(Auth_verifyToken(Spa_sessionSecret(nil), tok))
	return map[string]string{"sky_spa": tok}, claimString(c, "sid")
}

func TestSpaTrust_SignOutKillsTags(t *testing.T) {
	e := newTrustEnv(t, true)
	cookies, sid := signedCookie(t, map[string]any{"p0": "alice"})
	p := e.open(cookies, map[uint16]string{1: `"Pro"`})
	if st, _ := p.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != 200 {
		t.Fatalf("a signed-in page's own tags must pass: %d", st)
	}
	// Another session (bob) replays alice's token and tags: refused.
	bob, _ := signedCookie(t, map[string]any{"p0": "bob"})
	alicePage := *p
	alicePage.cookies = bob
	if st, _ := alicePage.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != http.StatusConflict {
		t.Fatalf("a token of another session must get 409 re-seed: %d", st)
	}
	// Bob's own page with alice's tags: 400 (they are bound to alice's sid).
	bp := e.open(bob, map[uint16]string{1: `"Basic"`})
	_, aliceTags := p.client.headers()
	st, _ := bp.callWith(map[uint16]string{1: `"Pro"`}, nil, nil, func(tok, _ string) (string, string) { return tok, aliceTags })
	if st != http.StatusBadRequest {
		t.Fatalf("tags of another session must get 400: %d", st)
	}
	// Alice signs out: her cookie's sid is ended, her page re-seeds.
	if err := spaEndSid(sid, time.Now().Add(time.Hour)); err != nil {
		t.Fatal(err)
	}
	st, resp := p.call(map[uint16]string{1: `"Pro"`}, nil, nil)
	if st != http.StatusConflict || canonicalHeaders(resp.Headers)["X-Sky-Status"] != "reload" {
		t.Fatalf("a signed-out cookie's tags must die: %d", st)
	}
}

func TestSpaTrust_AnAnswerThatChangesTheSessionReseeds(t *testing.T) {
	e := newTrustEnv(t, true)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	res := Spa_trustCheck(SkyRequest{Path: "/_rpc/LogIn", Headers: map[string]any{
		"X-Sky-Page": func() string { tok, _ := p.client.headers(); return tok }(),
	}}, []any{}).(SkyResult[any, any])
	if res.Tag != 0 {
		t.Fatalf("check: %#v", res)
	}
	cookies, _ := signedCookie(t, map[string]any{"p0": "carol"})
	signed := addSetCookie(SkyResponse{Status: 200}, "sky_spa="+cookies["sky_spa"]+"; Path=/; HttpOnly")
	out := Spa_trustIssue(res.OkValue, []any{"1 " + root(t, `"Pro"`)}, signed).(SkyResponse)
	h := canonicalHeaders(out.Headers)
	if h["X-Sky-Status"] != "reseed" || h["X-Sky-Tags"] != "" {
		t.Fatalf("a sign-in answer must ask the page to re-seed and carry no tags: %v", h)
	}
}

func TestSpaTrust_AnonymousMissAcceptsWhatThePageWasSent(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	if st, _ := p.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatal(st)
	}
	// Another replica (process memory, no shared store) holds no record.
	fresh := newMemoryStore(time.Hour)
	t.Cleanup(func() { _ = fresh.Close() })
	t.Cleanup(setSpaPageStoreForTest(fresh))
	if st, _ := p.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != 200 {
		t.Fatalf("a miss in process memory accepts a value the page was sent: %d", st)
	}
	if st, _ := p.call(map[uint16]string{1: `"Gold"`}, nil, nil); st != http.StatusBadRequest {
		t.Fatalf("a miss still refuses a forged value: %d", st)
	}
}

func TestSpaTrust_ConcurrentAnswersLoseNoVersion(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	tok, tags := p.client.headers()
	req := SkyRequest{Path: "/_rpc/X", Headers: map[string]any{"X-Sky-Page": tok, "X-Sky-Tags": tags}}
	ctxs := make([]any, 8)
	for i := range ctxs {
		r := Spa_trustCheck(req, []any{}).(SkyResult[any, any])
		ctxs[i] = r.OkValue
	}
	done := make(chan SkyResponse, len(ctxs))
	for i, c := range ctxs {
		go func(i int, c any) {
			done <- Spa_trustIssue(c, []any{"1 " + root(t, `"v`+jsonInt(i)+`"`)}, SkyResponse{Status: 200}).(SkyResponse)
		}(i, c)
	}
	seen := map[string]bool{}
	for range ctxs {
		out := <-done
		tg := canonicalHeaders(out.Headers)["X-Sky-Tags"]
		if out.Status != 200 || tg == "" {
			t.Fatalf("every concurrent answer must be tagged: %d %v", out.Status, out.Headers)
		}
		ver := strings.Split(tg, ".")[1]
		if seen[ver] {
			t.Fatalf("two answers got version %s", ver)
		}
		seen[ver] = true
	}
}

// The added cost of signed values on one RPC with 5 signed inputs and 5
// signed outputs: the check (token, record read in memory, 5 MACs) and the
// issue (one compare and swap, 5 MACs, the token). The roots come from the
// Codec.auto text of a short record each (BenchmarkSpaTrustRoots).
func BenchmarkSpaTrustRPC5(b *testing.B) {
	b.Setenv("SKY_DATA_DIR", b.TempDir())
	b.Setenv("ENV", "development")
	keys, _ := spaDeriveTrustKeys([]byte(secretReveal(Spa_sessionSecret(nil))), spaBuildID("w", "t"))
	defer setSpaTrustKeys(keys)()
	st := newMemoryStore(time.Hour)
	defer func() { _ = st.Close() }()
	defer setSpaPageStoreForTest(st)()
	vals := make([]string, 5)
	for i := range vals {
		vals[i] = `{"id":` + jsonInt(i) + `,"title":"a title","owner":"someone","tags":["x","y"],"plan":"Pro"}`
	}
	var seedEntries []any
	for i, v := range vals {
		seedEntries = append(seedEntries, jsonInt(i+1)+" "+SpaTagRoot(v))
	}
	meta := AsString(Spa_trustSeed(SkyRequest{Path: "/"}, seedEntries))
	client := &spaClientTrust{tags: map[string][]string{}}
	client.seed(metaContent(meta, "sky-page"), metaContent(meta, "sky-tags"))
	b.ResetTimer()
	var respBytes int
	for i := 0; i < b.N; i++ {
		tok, tags := client.headers()
		req := SkyRequest{Path: "/_rpc/X", Headers: map[string]any{"X-Sky-Page": tok, "X-Sky-Tags": tags}}
		var check, issue []any
		for j, v := range vals {
			r := SpaTagRoot(v)
			check = append(check, jsonInt(j+1)+" "+r+" "+r)
			issue = append(issue, jsonInt(j+1)+" "+r)
		}
		res := Spa_trustCheck(req, check).(SkyResult[any, any])
		if res.Tag != 0 {
			b.Fatalf("refused: %v", res.ErrValue.(SkyResponse).Body)
		}
		out := Spa_trustIssue(res.OkValue, issue, SkyResponse{Status: 200}).(SkyResponse)
		h := canonicalHeaders(out.Headers)
		client.answer(h["X-Sky-Page"], h["X-Sky-Tags"])
		respBytes = len("X-Sky-Page: \r\n") + len(h["X-Sky-Page"]) + len("X-Sky-Tags: \r\n") + len(h["X-Sky-Tags"])
	}
	b.ReportMetric(float64(respBytes), "resp-bytes")
	tok, tags := client.headers()
	b.ReportMetric(float64(len(tok)+len(tags)+len("X-Sky-Page: \r\nX-Sky-Tags: \r\n")), "req-bytes")
}

// The canonical root of 5 short records (the per-value hash the generated
// code adds on top of its Codec.auto encode).
func BenchmarkSpaTrustRoots5(b *testing.B) {
	v := `{"id":1,"title":"a title","owner":"someone","tags":["x","y"],"plan":"Pro"}`
	for i := 0; i < b.N; i++ {
		for j := 0; j < 5; j++ {
			if SpaTagRoot(v) == "" {
				b.Fatal("no root")
			}
		}
	}
}

// v0.33.0 P2: a page sends each RPC route only the tags of the sources that
// route checks (`<meta name="sky-tag-routes">`); a route the table does not
// name, and a page with no table, get every tag.
func TestSpaClientSendsARouteOnlyItsOwnTags(t *testing.T) {
	c := &spaClientTrust{tags: map[string][]string{}}
	c.seed("tok", "1.0.aaa,2.0.bbb,3.0.ccc")
	if _, tags := c.headersFor(spaRpcRoute("/_rpc/Save?rid=1")); tags != "1.0.aaa,2.0.bbb,3.0.ccc" {
		t.Fatalf("no table: every tag, got %q", tags)
	}
	c.setRoutes("Save=1.3;Ping=;Open=2")
	cases := map[string]string{
		"/_rpc/Save?rid=1": "1.0.aaa,3.0.ccc",
		"/_rpc/Ping":       "",
		"/_rpc/Open":       "2.0.bbb",
		"/_rpc/Other":      "1.0.aaa,2.0.bbb,3.0.ccc",
	}
	for url, want := range cases {
		tok, tags := c.headersFor(spaRpcRoute(url))
		if tok != "tok" || tags != want {
			t.Fatalf("%s: got %q %q, want %q", url, tok, tags, want)
		}
	}
	// A later answer's tags of a source the route checks are sent too.
	c.answer("tok2", "1.4.ddd")
	if _, tags := c.headersFor("Save"); tags != "1.0.aaa,1.4.ddd,3.0.ccc" {
		t.Fatalf("after an answer: got %q", tags)
	}
}
