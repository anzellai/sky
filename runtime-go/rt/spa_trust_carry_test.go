//go:build !js

package rt

// Gates for signed values across a full load (spa_trust_carry.go, auto-split
// §30). Source 1 is `plan`, source 2 is `note` (spa_trust_test.go's env).
//
// The honest path (gate-web-4 R2a): a value a server arm wrote on page 1
// survives a full load to page 2, and a second full load to page 3, as on
// Sky.Live. The attacks: a value the server never sent, a value the server
// has since replaced, a token of another session, a field that is not
// signed, a value page 2 already changed.

import (
	"encoding/json"
	"net/http"
	"strings"
	"testing"
)

func carryEnv(t *testing.T, withSession bool) *trustEnv {
	t.Helper()
	e := newTrustEnv(t, withSession)
	prev := spaTrustSources.Load()
	spaTrustSources.Store(map[uint16]string{1: "field:plan", 2: "field:note"})
	t.Cleanup(func() {
		if prev != nil {
			spaTrustSources.Store(prev)
		} else {
			spaTrustSources.Store(map[uint16]string{})
		}
	})
	return e
}

// carry sends page `to`'s boot carry request with `from`'s token and the
// stored values; it applies the answer to `to` and returns the fields carried.
func (to *page) carry(t *testing.T, fromTok string, values map[string]string) []string {
	t.Helper()
	tok, tags := to.client.headers()
	raw := map[string]json.RawMessage{}
	for k, v := range values {
		raw[k] = json.RawMessage(v)
	}
	carry := make([]string, 0, len(values))
	for k := range values {
		carry = append(carry, k)
	}
	body, _ := json.Marshal(map[string]any{"page": fromTok, "values": raw, "carry": carry})
	hdr := map[string]any{"X-Sky-Page": tok}
	if tags != "" {
		hdr["X-Sky-Tags"] = tags
	}
	req := SkyRequest{Method: "POST", Path: "/_rpc/__spaCarry", Body: string(body), Headers: hdr, Cookies: to.cookies}
	out := Spa_trustCarry(req, testCarryRoots).(SkyResponse)
	if out.Status != 200 {
		t.Fatalf("the carry answer is always 200: %d %s", out.Status, out.Body)
	}
	if strings.Contains(canonicalHeaders(out.Headers)["X-Sky-Status"], "reload") {
		t.Fatal("the carry answer never asks for a reload")
	}
	var ans struct {
		Carried []string `json:"carried"`
	}
	if err := json.Unmarshal([]byte(out.Body), &ans); err != nil {
		t.Fatalf("answer: %v %s", err, out.Body)
	}
	h := canonicalHeaders(out.Headers)
	to.client.answer(h["X-Sky-Page"], h["X-Sky-Tags"])
	return ans.Carried
}

// testCarryRoots stands for the generated spaCarryRoots_: the values object
// to "<id> <root>" per known field ([] when it does not decode).
var testCarryRoots = func(v any) any {
	var m map[string]json.RawMessage
	if json.Unmarshal([]byte(AsString(v)), &m) != nil {
		return []any{}
	}
	ids := map[string]int{"plan": 1, "note": 2}
	var out []any
	for k, raw := range m {
		if id, ok := ids[k]; ok {
			out = append(out, jsonInt(id)+" "+SpaTagRoot(string(raw)))
		}
	}
	return out
}

func pageToken(p *page) string { tok, _ := p.client.headers(); return tok }

func TestSpaTrustCarry_AServerWrittenValueSurvivesFullLoads(t *testing.T) {
	e := carryEnv(t, false)
	p1 := e.open(nil, map[uint16]string{1: `"Basic"`})
	if st, _ := p1.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	// Full load: page 2's seed has init's "Basic"; the stored model has Pro.
	p2 := e.open(nil, map[uint16]string{1: `"Basic"`})
	got := p2.carry(t, pageToken(p1), map[string]string{"plan": `"Pro"`})
	if len(got) != 1 || got[0] != "plan" {
		t.Fatalf("the stored server value must be carried: %v", got)
	}
	if st, _ := p2.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != 200 {
		t.Fatalf("the carried value must pass on the new page: %d", st)
	}
	// The seed's own tag (init's Basic) is now stale on page 2.
	if st, _ := p2.call(map[uint16]string{1: `"Basic"`}, nil, nil); st != http.StatusConflict {
		t.Fatalf("the seed value after a carry must be stale: %d", st)
	}
	// A second full load carries from page 2, which never wrote the plan in
	// an RPC: the carry itself recorded it.
	p3 := e.open(nil, map[uint16]string{1: `"Basic"`})
	got = p3.carry(t, pageToken(p2), map[string]string{"plan": `"Pro"`})
	if len(got) != 1 {
		t.Fatalf("a second full load must carry again: %v", got)
	}
	if st, _ := p3.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != 200 {
		t.Fatalf("the twice-carried value must pass: %d", st)
	}
}

func TestSpaTrustCarry_AForgedValueIsRefused(t *testing.T) {
	e := carryEnv(t, false)
	p1 := e.open(nil, map[uint16]string{1: `"Basic"`})
	if st, _ := p1.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	p2 := e.open(nil, map[uint16]string{1: `"Basic"`})
	before := spaTrustCarryRefusedCount.Load()
	// The visitor edits the stored model: Enterprise was never sent.
	if got := p2.carry(t, pageToken(p1), map[string]string{"plan": `"Enterprise"`}); len(got) != 0 {
		t.Fatalf("a tampered stored value must not be carried: %v", got)
	}
	if spaTrustCarryRefusedCount.Load() != before+1 {
		t.Fatal("the refused carry must be counted")
	}
	// It never got a tag: the next RPC that sends it is refused.
	if st, _ := p2.call(map[uint16]string{1: `"Enterprise"`}, nil, nil); st != http.StatusBadRequest {
		t.Fatalf("a tampered carried value must get 400: %d", st)
	}
	// A forged old token carries nothing.
	if got := p2.carry(t, "AAAA"+pageToken(p1)[4:], map[string]string{"plan": `"Pro"`}); len(got) != 0 {
		t.Fatalf("a forged token must carry nothing: %v", got)
	}
	// A field that is not signed carries nothing.
	if got := p2.carry(t, pageToken(p1), map[string]string{"admin": `true`}); len(got) != 0 {
		t.Fatalf("a field that is not signed must not be carried: %v", got)
	}
}

func TestSpaTrustCarry_AReplacedValueIsNotCarried(t *testing.T) {
	e := carryEnv(t, false)
	p1 := e.open(nil, map[uint16]string{1: `"Basic"`})
	for _, v := range []string{`"Pro"`, `"Max"`} {
		if st, _ := p1.call(nil, nil, map[uint16]string{1: v}); st != 200 {
			t.Fatalf("issue %s: %d", v, st)
		}
	}
	p2 := e.open(nil, map[uint16]string{1: `"Basic"`})
	if got := p2.carry(t, pageToken(p1), map[string]string{"plan": `"Pro"`}); len(got) != 0 {
		t.Fatalf("a value the server has since replaced must not be carried: %v", got)
	}
	if st, _ := p2.call(map[uint16]string{1: `"Pro"`}, nil, nil); st != http.StatusBadRequest {
		t.Fatalf("the stale value has no tag on the new page: %d", st)
	}
}

func TestSpaTrustCarry_ANewPageValueIsNotOverwritten(t *testing.T) {
	e := carryEnv(t, false)
	p1 := e.open(nil, map[uint16]string{1: `"Basic"`})
	if st, _ := p1.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	p2 := e.open(nil, map[uint16]string{1: `"Basic"`})
	if st, _ := p2.call(nil, nil, map[uint16]string{1: `"Max"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	if got := p2.carry(t, pageToken(p1), map[string]string{"plan": `"Pro"`}); len(got) != 0 {
		t.Fatalf("a page that changed the source keeps its own value: %v", got)
	}
}

func TestSpaTrustCarry_AnotherSessionsPageCarriesNothing(t *testing.T) {
	e := carryEnv(t, true)
	alice, _ := signedCookie(t, map[string]any{"p0": "alice"})
	bob, _ := signedCookie(t, map[string]any{"p0": "bob"})
	p1 := e.open(alice, map[uint16]string{1: `"Basic"`})
	if st, _ := p1.call(nil, nil, map[uint16]string{1: `"Pro"`}); st != 200 {
		t.Fatalf("issue: %d", st)
	}
	p2 := e.open(bob, map[uint16]string{1: `"Basic"`})
	if got := p2.carry(t, pageToken(p1), map[string]string{"plan": `"Pro"`}); len(got) != 0 {
		t.Fatalf("a page of another session must carry nothing: %v", got)
	}
	// Alice's own next page carries it.
	p3 := e.open(alice, map[uint16]string{1: `"Basic"`})
	if got := p3.carry(t, pageToken(p1), map[string]string{"plan": `"Pro"`}); len(got) != 1 {
		t.Fatalf("the same session's next page must carry: %v", got)
	}
}

func TestSpaCarryClientHelpers(t *testing.T) {
	merged := `{"plan":"Basic","note":"n","user_name":"x"}`
	stored := `{"plan":"Pro","note":"n","user_name":"y"}`
	signed := []string{"plan", "note", "userName"}
	cands := spaCarryCandidates(signed, []string{"userName"}, nil)
	if strings.Join(cands, ",") != "plan,note" {
		t.Fatalf("candidates: %v", cands)
	}
	vals, carry := spaCarryRequest(merged, stored, signed, cands)
	if strings.Join(carry, ",") != "plan" {
		t.Fatalf("only a differing stored value is carried: %v", carry)
	}
	if string(vals["plan"]) != `"Pro"` || string(vals["note"]) != `"n"` || string(vals["user_name"]) != `"x"` {
		t.Fatalf("every signed field is offered, the session field from the seed: %v", vals)
	}
	out := spaCarryApply(merged, vals, []string{"plan"})
	if !spaJSONEqual(out, `{"plan":"Pro","note":"n","user_name":"x"}`) {
		t.Fatalf("apply: %s", out)
	}
	if got := spaCarryApply(merged, vals, nil); !spaJSONEqual(got, merged) {
		t.Fatalf("nothing carried leaves the seed: %s", got)
	}
	if spaCarryCandidates([]string{"plan"}, nil, []string{"plan"}) != nil {
		t.Fatal("a field the server settled for the page takes the seed")
	}
	if v, c := spaCarryRequest(merged, merged, signed, cands); v != nil || c != nil {
		t.Fatal("a stored model equal to the seed offers nothing")
	}
}

func TestSpaTrustCarryMergeLaysOnlyModelKeys(t *testing.T) {
	got := AsString(Spa_trustCarryMerge(`{"plan":"Basic","note":""}`, `{"plan":"Pro","admin":true}`))
	if !spaJSONEqual(got, `{"plan":"Pro","note":""}`) {
		t.Fatalf("merge: %s", got)
	}
	if AsString(Spa_trustCarryMerge(`{"plan":"Basic"}`, `not json`)) != "" {
		t.Fatal("a values text that does not parse merges nothing")
	}
}
