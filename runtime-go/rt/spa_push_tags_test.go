//go:build !js

package rt

// Gates for Sky.Spa push tags (v0.33.0 P3, spa_push.go
// Spa_streamTopicSigned, spa_trust.go): the tag of a pushed value is made
// from the Msg the client builds (the app's own subscription decoder on the
// payload as the browser decodes it), is bound to the session and not to a
// page, and the check accepts it with no version check. A value the server
// never pushed is refused.

import (
	"net/http"
	"strings"
	"testing"
)

func TestSpaPushTags_AreBoundToTheSessionAndAccepted(t *testing.T) {
	e := newTrustEnv(t, false)
	gotCount := func(v any) any { return SkyADT{Tag: 1, SkyName: "GotCount", Fields: []any{v}} }
	sub := subT{kind: "batch", batch: []any{
		subT{kind: "subscribeTopic", topic: "other", toMsg: func(any) any { return nil }},
		subT{kind: "subscribeTopic", topic: "count", toMsg: gotCount, payloadKind: "Int"},
	}}
	leaf, ok := subTopicToMsg(sub, "count")
	if !ok {
		t.Fatal("the topic's leaf")
	}
	// The generated tag function: `GotCount n` stores n in source 1.
	tagFn := func(msgs any) any {
		var out []any
		for _, m := range AsList(msgs) {
			if adt, ok := m.(SkyADT); ok && adt.SkyName == "GotCount" {
				out = append(out, "1 "+SpaTagRoot(jsonInt(AsInt(adt.Fields[0]))))
			}
		}
		return out
	}
	tag := spaPushTags(e.keys, "", "count", leaf, tagFn, []byte("3"))
	if !strings.HasPrefix(tag, "1.18446744073709551615.") {
		t.Fatalf("a push tag for source 1 at the push version: %q", tag)
	}
	if spaPushTags(e.keys, "", "count", leaf, tagFn, []byte(`"three"`)) != "" {
		t.Fatal("a payload the decoder refuses gets no tag")
	}
	// A page that got 3 only from the push sends it back with the push tag.
	p := e.open(nil, map[uint16]string{1: `0`})
	withPush := func(tok, tags string) (string, string) { return tok, tags + "," + tag }
	if st, _ := p.callWith(map[uint16]string{1: `3`}, map[uint16]string{1: `0`}, nil, withPush); st != 200 {
		t.Fatalf("the pushed value with its tag passes: %d", st)
	}
	// A later write does not make the pushed value stale (no version check).
	if st, _ := p.call(nil, nil, map[uint16]string{1: `5`}); st != 200 {
		t.Fatal(st)
	}
	if st, _ := p.callWith(map[uint16]string{1: `3`}, map[uint16]string{1: `0`}, nil, withPush); st != 200 {
		t.Fatalf("a pushed value passes after a later write: %d", st)
	}
	// A value the server never pushed, under the push tag: refused.
	if st, _ := p.callWith(map[uint16]string{1: `7`}, map[uint16]string{1: `0`}, nil, withPush); st != http.StatusBadRequest {
		t.Fatalf("a forged value under a push tag: %d", st)
	}
	// Another session's push tag: refused.
	other := spaPushTags(e.keys, "someone-else", "count", leaf, tagFn, []byte("3"))
	st, _ := p.callWith(map[uint16]string{1: `3`}, map[uint16]string{1: `0`}, nil,
		func(tok, tags string) (string, string) { return tok, tags + "," + other })
	if st != http.StatusBadRequest {
		t.Fatalf("a push tag of another session: %d", st)
	}
}

func TestSpaPushPayload_DecodesAsTheBrowserDoes(t *testing.T) {
	v := spaPushPayload([]byte(`{"n":2,"f":1.5,"xs":[1,"a",null],"b":true}`)).(map[string]any)
	if v["n"] != 2 || v["f"] != 1.5 || v["b"] != true {
		t.Fatalf("numbers and bools: %#v", v)
	}
	xs := v["xs"].([]any)
	if xs[0] != 1 || xs[1] != "a" || xs[2] != nil {
		t.Fatalf("a list: %#v", xs)
	}
}
