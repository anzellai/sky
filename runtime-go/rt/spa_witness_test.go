//go:build !js

package rt

// Gates for the Sky.Spa membership witness (spa_witness.go, v0.33.0 P2): a
// Msg argument the client copies out of a signed list (`Delete note.id` for a
// note of `notes`) must be a member of a list the server sent. The client
// sends the element and its RFC 6962 audit path; the server folds them to the
// list's root and checks that root's tag like any signed value.
//
// The attacks: an id that is in no element (IDOR: delete another user's
// note), a forged element, a forged audit path, a witness moved to another
// argument, a missing witness, an element of another list, and an empty
// root that once parsed as init's value.

import (
	"fmt"
	"net/http"
	"strings"
	"testing"
)

const notesJS = `[{"id":1,"title":"a"},{"id":2,"title":"b"},{"id":3,"title":"c"},{"id":7,"title":"d"},{"id":9,"title":"e"}]`

func TestSpaWitness_EveryElementOfEverySizeFoldsToTheListRoot(t *testing.T) {
	for n := 1; n <= 33; n++ {
		var parts []string
		for i := 0; i < n; i++ {
			parts = append(parts, fmt.Sprintf(`{"id":%d,"t":"x%d"}`, i*3, i))
		}
		list := "[" + strings.Join(parts, ",") + "]"
		want := SpaTagRoot(list)
		for i := 0; i < n; i++ {
			w := spaWitnessFor(list, "id", fmt.Sprint(i*3))
			if w == "" {
				t.Fatalf("n=%d i=%d: no witness", n, i)
			}
			got, ok := spaWitnessRoot(w, "id", fmt.Sprint(i*3))
			if !ok || hexLower(got[:]) != want {
				t.Fatalf("n=%d i=%d: the witness does not fold to the list root", n, i)
			}
		}
	}
}

func TestSpaWitness_AValueInNoElementHasNoWitness(t *testing.T) {
	if w := spaWitnessFor(notesJS, "id", "4242"); w != "" {
		t.Fatalf("an id in no element must have no witness: %q", w)
	}
	if w := spaWitnessFor("[]", "id", "1"); w != "" {
		t.Fatalf("an empty list has no member: %q", w)
	}
	if w := spaWitnessFor(`{"id":1}`, "id", "1"); w != "" {
		t.Fatalf("a value that is not a list has no member: %q", w)
	}
}

func TestSpaWitness_TheWholeElementAndNestedPaths(t *testing.T) {
	el := `{"id":2,"title":"b"}`
	w := spaWitnessFor(notesJS, "", el)
	if r, ok := spaWitnessRoot(w, "", el); !ok || hexLower(r[:]) != SpaTagRoot(notesJS) {
		t.Fatal("an element passed as a whole must fold to the root")
	}
	nested := `[{"id":1,"owner":{"name":"ann"}},{"id":2,"owner":{"name":"bo"}}]`
	w = spaWitnessFor(nested, "owner.name", `"bo"`)
	if r, ok := spaWitnessRoot(w, "owner.name", `"bo"`); !ok || hexLower(r[:]) != SpaTagRoot(nested) {
		t.Fatal("a nested field must fold to the root")
	}
}

func TestSpaWitness_ForgedWitnessesAreRefused(t *testing.T) {
	w := spaWitnessFor(notesJS, "id", "7")
	// The witness names id 7: claiming it for 4242 fails (IDOR).
	if _, ok := spaWitnessRoot(w, "id", "4242"); ok {
		t.Fatal("a witness for 7 must not vouch for 4242")
	}
	parts := strings.Split(w, ":")
	// A forged element (id 4242 put in the leaf): the root changes.
	leaf := spaB64.EncodeToString([]byte(`{"id":4242,"title":"d"}`))
	forged := strings.Join([]string{parts[0], parts[1], leaf, parts[3]}, ":")
	if r, ok := spaWitnessRoot(forged, "id", "4242"); ok && hexLower(r[:]) == SpaTagRoot(notesJS) {
		t.Fatal("a forged element must not fold to the list root")
	}
	// A forged path (one sibling dropped, or garbage).
	sibs := strings.Split(parts[3], ",")
	short := strings.Join([]string{parts[0], parts[1], parts[2], strings.Join(sibs[1:], ",")}, ":")
	if _, ok := spaWitnessRoot(short, "id", "7"); ok {
		t.Fatal("a short audit path must fail")
	}
	for _, bad := range []string{"", "x", "1:2:3", "0:0::", "9:5:" + parts[2] + ":" + parts[3], "-1:5:" + parts[2] + ":" + parts[3]} {
		if _, ok := spaWitnessRoot(bad, "id", "7"); ok {
			t.Fatalf("a malformed witness must fail: %q", bad)
		}
	}
}

func TestSpaWitness_TheBodyCarriesOneWitnessPerArgument(t *testing.T) {
	url, body := spaMoveWitness("/_rpc/Delete#sky-w=0~"+spaWitnessFor(notesJS, "id", "7")+"?rid=r1", `{"id":7}`)
	if url != "/_rpc/Delete?rid=r1" {
		t.Fatalf("the witness leaves the URL: %s", url)
	}
	if !strings.HasPrefix(body, `{"spaWit_":"0~`) || !strings.HasSuffix(body, `,"id":7}`) {
		t.Fatalf("the witness is the body's first key: %s", body)
	}
	if got := spaBodyWitness(body, 0); got != spaWitnessFor(notesJS, "id", "7") {
		t.Fatalf("the server reads back the witness of argument 0: %q", got)
	}
	if got := spaBodyWitness(body, 1); got != "" {
		t.Fatalf("argument 1 has no witness: %q", got)
	}
	// An empty body object and a URL with no witness.
	_, b2 := spaMoveWitness("/_rpc/X#sky-w=0~a?rid=r", `{}`)
	if b2 != `{"spaWit_":"0~a"}` {
		t.Fatal(b2)
	}
	u3, b3 := spaMoveWitness("/_rpc/X?rid=r", `{"a":1}`)
	if u3 != "/_rpc/X?rid=r" || b3 != `{"a":1}` {
		t.Fatal(u3, b3)
	}
	// A witness the attacker puts elsewhere in the body is not read.
	if got := spaBodyWitness(`{"id":7,"spaWit_":"0~x"}`, 0); got != "" {
		t.Fatalf("only the first key is a witness: %q", got)
	}
}

// The check entry of a witness, as the generated backend builds it.
func witnessEntry(id uint16, body string, pos int, path, arg, initList string) any {
	return fmt.Sprintf("%d %s %s", id, AsString(Spa_trustWitnessRoot(body, pos, path, arg)), SpaTagRoot(initList))
}

func TestSpaWitness_IDORIsRefusedEndToEndThroughTheTagCheck(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: notesJS})
	tok, tags := p.client.headers()
	req := SkyRequest{Method: "POST", Path: "/_rpc/Delete",
		Headers: map[string]any{"X-Sky-Page": tok, "X-Sky-Tags": tags}}
	check := func(body string, arg string) int {
		res := Spa_trustCheck(req, []any{witnessEntry(1, body, 0, "id", arg, "[]")}).(SkyResult[any, any])
		if res.Tag != 0 {
			return res.ErrValue.(SkyResponse).Status
		}
		return 200
	}
	_, honest := spaMoveWitness("/_rpc/Delete#sky-w=0~"+spaWitnessFor(notesJS, "id", "7")+"?rid=a", `{"id":7}`)
	if st := check(honest, "7"); st != 200 {
		t.Fatalf("a member of the signed list must pass: %d", st)
	}
	// IDOR: the honest witness, a forged id.
	if st := check(honest, "4242"); st != http.StatusBadRequest {
		t.Fatalf("an id in no element of the signed list must get 400: %d", st)
	}
	// No witness at all.
	if st := check(`{"id":7}`, "7"); st != http.StatusBadRequest {
		t.Fatalf("a missing witness must get 400: %d", st)
	}
	// A witness for a list the server never sent.
	other := `[{"id":4242,"title":"x"}]`
	_, forged := spaMoveWitness("/_rpc/Delete#sky-w=0~"+spaWitnessFor(other, "id", "4242")+"?rid=b", `{"id":4242}`)
	if st := check(forged, "4242"); st != http.StatusBadRequest {
		t.Fatalf("a witness of another list must get 400: %d", st)
	}
}

// Found on the way (v0.33.0 P2): an entry whose root was "" lost a field to
// strings.Fields, and its init root was read as the value's root, so a value
// with no root passed as init's value.
func TestSpaTrust_AnEmptyRootIsRefusedNotReadAsInit(t *testing.T) {
	e := newTrustEnv(t, false)
	p := e.open(nil, map[uint16]string{1: `"Basic"`})
	tok, tags := p.client.headers()
	req := SkyRequest{Method: "POST", Path: "/_rpc/Export",
		Headers: map[string]any{"X-Sky-Page": tok, "X-Sky-Tags": tags}}
	entry := "1  " + SpaTagRoot(`"Basic"`)
	res := Spa_trustCheck(req, []any{entry}).(SkyResult[any, any])
	if res.Tag == 0 || res.ErrValue.(SkyResponse).Status != http.StatusBadRequest {
		t.Fatal("a value with no root must get 400, never pass as init's value")
	}
}

func BenchmarkSpaWitness_1000Rows(b *testing.B) {
	var parts []string
	for i := 0; i < 1000; i++ {
		parts = append(parts, fmt.Sprintf(`{"id":%d,"title":"note %d","owner":"u%d"}`, i, i, i%7))
	}
	list := "[" + strings.Join(parts, ",") + "]"
	w := spaWitnessFor(list, "id", "777")
	b.Logf("witness of 1 of 1000 rows: %d bytes", len(w))
	b.Run("client", func(b *testing.B) {
		for i := 0; i < b.N; i++ {
			spaWitnessFor(list, "id", "777")
		}
	})
	b.Run("server", func(b *testing.B) {
		for i := 0; i < b.N; i++ {
			spaWitnessRoot(w, "id", "777")
		}
	})
}
