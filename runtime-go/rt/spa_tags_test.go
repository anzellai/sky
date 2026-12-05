package rt

// Gates for the signed-value hash and tag MAC (spa_tags.go). No build tag:
// the wasm interop test (noisewasm/tags_js_test.go) runs the same vectors in
// the client build.

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"math/rand"
	"sort"
	"strings"
	"testing"
)

// spaRootVectors are fixed inputs with their roots. The wasm build must
// compute the same (noisewasm/tags_js_test.go reads this list through
// SpaTagRootVectors).
func TestSpaTagRootVectors(t *testing.T) {
	for _, v := range SpaTagRootVectors() {
		got := SpaTagRoot(v[0])
		if got != v[1] {
			t.Errorf("root of %s = %s, want %s", v[0], got, v[1])
		}
	}
}

func TestSpaCanonicalJSON(t *testing.T) {
	cases := map[string]string{
		`{ "b" : 1, "a" : [ 1 , 2 ] }`:    `{"a":[1,2],"b":1}`,
		`"<&>"`:                           `"<&>"`,
		`{"z":{"y":null,"x":true}}`:       `{"z":{"x":true,"y":null}}`,
		`1.50`:                            `1.50`,
		`[]`:                              `[]`,
		` "aé" `:                          `"aé"`,
		`{"a":"line\nbreak","b":"\"q\""}`: `{"a":"line\nbreak","b":"\"q\""}`,
	}
	for in, want := range cases {
		got, err := spaCanonicalJSON([]byte(in))
		if err != nil || string(got) != want {
			t.Errorf("canonical(%s) = %s, %v; want %s", in, got, err, want)
		}
	}
	for _, bad := range []string{``, `{`, `{"a":1,"a":2}`, `[1] [2]`, `nul`} {
		if _, err := spaCanonicalJSON([]byte(bad)); err == nil {
			t.Errorf("canonical(%q) must fail", bad)
		}
		if SpaTagRoot(bad) != "" {
			t.Errorf("a bad text has no root: %q", bad)
		}
	}
}

// The tree shape: a leaf, a node, the empty list, a scalar.
func TestSpaRootShape(t *testing.T) {
	h := func(b ...[]byte) [32]byte {
		s := sha256.New()
		for _, x := range b {
			s.Write(x)
		}
		var o [32]byte
		s.Sum(o[:0])
		return o
	}
	empty := h([]byte{2})
	if r, _ := spaValueRoot(`[]`); r != empty {
		t.Fatal("the empty list is H(0x02)")
	}
	one := h([]byte{0}, []byte(`1`))
	if r, _ := spaValueRoot(`[1]`); r != one {
		t.Fatal("a one-element list is its leaf")
	}
	two := h([]byte{1}, one[:], func() []byte { x := h([]byte{0}, []byte(`2`)); return x[:] }())
	if r, _ := spaValueRoot(`[1,2]`); r != two {
		t.Fatal("two elements make one node")
	}
	// Three: the split is at 2 (RFC 6962).
	l3 := h([]byte{0}, []byte(`3`))
	three := h([]byte{1}, two[:], l3[:])
	if r, _ := spaValueRoot(`[1,2,3]`); r != three {
		t.Fatal("three elements: node(node(1,2), 3)")
	}
	if r, _ := spaValueRoot(`{"a":[1]}`); r != h([]byte{3}, []byte(`{"a":[1]}`)) {
		t.Fatal("a record is H(0x03 || bytes)")
	}
	// Order inside a list matters; key order of a record does not.
	a, _ := spaValueRoot(`[1,2]`)
	b, _ := spaValueRoot(`[2,1]`)
	if a == b {
		t.Fatal("a reordered list must have another root")
	}
	c, _ := spaValueRoot(`{"x":1,"y":2}`)
	d, _ := spaValueRoot(`{"y":2,"x":1}`)
	if c != d {
		t.Fatal("key order must not change a record's root")
	}
	// A list and the record holding it never collide.
	e, _ := spaValueRoot(`[{"a":1}]`)
	f, _ := spaValueRoot(`{"a":1}`)
	if e == f {
		t.Fatal("a one-element list and its element must differ")
	}
}

// Every input of the tag changes it.
func TestSpaTagMACBindsEveryInput(t *testing.T) {
	key := []byte(strings.Repeat("k", 32))
	base := spaTagInput{sid: "sid-1", sourceID: 3, version: 7}
	base.buildID[0], base.pageID[0], base.root[0] = 1, 2, 3
	ref := spaTagMAC(key, base)
	muts := []func(*spaTagInput){
		func(i *spaTagInput) { i.buildID[5] ^= 1 },
		func(i *spaTagInput) { i.sid = "sid-2" },
		func(i *spaTagInput) { i.sid = "" },
		func(i *spaTagInput) { i.pageID[9] ^= 1 },
		func(i *spaTagInput) { i.sourceID = 4 },
		func(i *spaTagInput) { i.version = 6 },
		func(i *spaTagInput) { i.root[31] ^= 1 },
	}
	for n, m := range muts {
		in := base
		m(&in)
		if spaTagMAC(key, in) == ref {
			t.Errorf("mutation %d did not change the tag", n)
		}
	}
	if spaTagMAC([]byte(strings.Repeat("j", 32)), base) == ref {
		t.Error("another key must give another tag")
	}
	if spaTagMAC(key, base) != ref {
		t.Error("the tag must be deterministic")
	}
}

// Fuzzed: the root is canonical (a re-encoding has the same root), and every
// generated text has one.
func TestSpaTagRootFuzzedIsCanonical(t *testing.T) {
	r := rand.New(rand.NewSource(42))
	for i := 0; i < 3000; i++ {
		txt := spaRandomJSON(r, 0)
		root := SpaTagRoot(txt)
		if root == "" {
			t.Fatalf("no root for %s", txt)
		}
		canon, _ := spaCanonicalJSON([]byte(txt))
		if SpaTagRoot(string(canon)) != root {
			t.Fatalf("the canonical form of %s has another root", txt)
		}
	}
}

func FuzzSpaTagRoot(f *testing.F) {
	for _, v := range SpaTagRootVectors() {
		f.Add(v[0])
	}
	f.Fuzz(func(t *testing.T, s string) {
		root := SpaTagRoot(s)
		if root == "" {
			return
		}
		canon, err := spaCanonicalJSON([]byte(s))
		if err != nil {
			t.Fatalf("a text with a root must canonicalise: %v", err)
		}
		if ref, rerr := spaCanonicalJSONRef([]byte(s)); rerr != nil || string(ref) != string(canon) {
			t.Fatalf("the scanner and the reference differ on %q: %s / %s %v", s, canon, ref, rerr)
		}
		if SpaTagRoot(string(canon)) != root {
			t.Fatalf("canonical form changes the root of %q", s)
		}
	})
}

// spaCanonicalJSONRef (the reference) re-encodes JSON text in the canonical form: object keys
// sorted, no whitespace, numbers as written, no HTML escaping. A duplicate
// object key is refused: the decoders refuse one too, and one canonical form
// must not stand for two different values.
func spaCanonicalJSONRef(raw []byte) ([]byte, error) {
	StackGuard()
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	v, err := spaDecodeStrictRef(dec)
	if err != nil {
		return nil, err
	}
	if _, err := dec.Token(); err == nil {
		return nil, errSpaRootInvalid // trailing data
	}
	var buf bytes.Buffer
	if err := spaWriteCanonicalRef(&buf, v); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

// spaJSONObjectRef keeps an object's members with duplicate detection.
type spaJSONObjectRef map[string]any

// spaDecodeStrict reads one JSON value from dec, refusing duplicate keys.
func spaDecodeStrictRef(dec *json.Decoder) (any, error) {
	tok, err := dec.Token()
	if err != nil {
		return nil, errSpaRootInvalid
	}
	switch t := tok.(type) {
	case json.Delim:
		switch t {
		case '{':
			obj := spaJSONObjectRef{}
			for dec.More() {
				kt, err := dec.Token()
				if err != nil {
					return nil, errSpaRootInvalid
				}
				k, ok := kt.(string)
				if !ok {
					return nil, errSpaRootInvalid
				}
				if _, dup := obj[k]; dup {
					return nil, errors.New("spa tag: the value repeats the key " + k)
				}
				v, err := spaDecodeStrictRef(dec)
				if err != nil {
					return nil, err
				}
				obj[k] = v
			}
			if _, err := dec.Token(); err != nil {
				return nil, errSpaRootInvalid
			}
			return obj, nil
		case '[':
			arr := []any{}
			for dec.More() {
				v, err := spaDecodeStrictRef(dec)
				if err != nil {
					return nil, err
				}
				arr = append(arr, v)
			}
			if _, err := dec.Token(); err != nil {
				return nil, errSpaRootInvalid
			}
			return arr, nil
		}
		return nil, errSpaRootInvalid
	default:
		return t, nil // string, json.Number, bool, nil
	}
}

// spaWriteCanonical writes v (from spaDecodeStrict) in the canonical form.
func spaWriteCanonicalRef(buf *bytes.Buffer, v any) error {
	switch t := v.(type) {
	case nil:
		buf.WriteString("null")
	case bool:
		if t {
			buf.WriteString("true")
		} else {
			buf.WriteString("false")
		}
	case json.Number:
		buf.WriteString(string(t))
	case string:
		spaWriteJSONString(buf, t)
	case []any:
		buf.WriteByte('[')
		for i, e := range t {
			if i > 0 {
				buf.WriteByte(',')
			}
			if err := spaWriteCanonicalRef(buf, e); err != nil {
				return err
			}
		}
		buf.WriteByte(']')
	case spaJSONObjectRef:
		keys := make([]string, 0, len(t))
		for k := range t {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		buf.WriteByte('{')
		for i, k := range keys {
			if i > 0 {
				buf.WriteByte(',')
			}
			spaWriteJSONString(buf, k)
			buf.WriteByte(':')
			if err := spaWriteCanonicalRef(buf, t[k]); err != nil {
				return err
			}
		}
		buf.WriteByte('}')
	default:
		return errSpaRootInvalid
	}
	return nil
}

// The fast scanner equals the encoding/json reference on every generated
// text and on the fuzz corpus (FuzzSpaTagRoot).
func TestSpaCanonicalJSONMatchesReference(t *testing.T) {
	r := rand.New(rand.NewSource(99))
	for i := 0; i < 5000; i++ {
		txt := spaRandomJSON(r, 0)
		a, errA := spaCanonicalJSON([]byte(txt))
		b, errB := spaCanonicalJSONRef([]byte(txt))
		if (errA == nil) != (errB == nil) || string(a) != string(b) {
			t.Fatalf("%s: fast %s %v, reference %s %v", txt, a, errA, b, errB)
		}
	}
}
