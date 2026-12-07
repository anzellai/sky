//go:build !js

package rt

// xml_source_test.go — Std.Xml.parseWithSource / sourceOf (v0.33.0, P12).

import (
	"strings"
	"testing"
)

// sourceOfFirst parses doc with source and returns sourceOf the first
// element named name (depth first).
func sourceOfFirst(t *testing.T, doc, name string) (string, bool) {
	t.Helper()
	r, ok := Xml_parseWithSource(doc).(SkyResult[any, any])
	if !ok || r.Tag != 0 {
		t.Fatalf("parseWithSource failed: %+v", r.ErrValue)
	}
	var find func(n *xmlNode) *xmlNode
	find = func(n *xmlNode) *xmlNode {
		if !n.isText && n.name == name {
			return n
		}
		for _, c := range n.children {
			if f := find(c); f != nil {
				return f
			}
		}
		return nil
	}
	n := find(xmlNodeOf(r.OkValue))
	if n == nil {
		t.Fatalf("no <%s> in the tree", name)
	}
	m := Xml_sourceOf(xmlNodeBox(n)).(SkyMaybe[any])
	if m.Tag != 0 {
		return "", false
	}
	return m.JustValue.(string), true
}

// Signature wrapping: a comment holds a copy of the signed element that
// differs from the one the parser reads. sourceOf must give the PARSED one.
func TestXmlSourceOfIsTheParsedElementNotATextualMatch(t *testing.T) {
	evil := `<Assertion ID="a1"><Subject>attacker</Subject></Assertion>`
	good := `<Assertion ID="a1"><Subject>alice</Subject></Assertion>`
	doc := `<Response><!-- ` + evil + ` -->` + good + `</Response>`
	got, ok := sourceOfFirst(t, doc, "Assertion")
	if !ok {
		t.Fatal("sourceOf gave Nothing for an element parsed with source")
	}
	if got != good {
		t.Fatalf("sourceOf = %q, want the parsed element %q", got, good)
	}
	// The text the tree reads agrees with the bytes sourceOf gives.
	if !strings.Contains(got, "alice") {
		t.Fatalf("sourceOf and the tree disagree: %q", got)
	}
}

func TestXmlSourceOfExactBytes(t *testing.T) {
	cases := []struct{ doc, name, want string }{
		// Attributes, entities, CDATA and comments inside are kept byte for byte.
		{`<a><b  x = "1" y='2'>t&amp;u<![CDATA[<z>]]><!--c--></b></a>`, "b", `<b  x = "1" y='2'>t&amp;u<![CDATA[<z>]]><!--c--></b>`},
		// A self-closing element.
		{`<a><b/><c/></a>`, "c", `<c/>`},
		// A namespaced element keeps its prefix in the bytes.
		{`<r xmlns:s="urn:s"><s:Sig Id="x">v</s:Sig></r>`, "Sig", `<s:Sig Id="x">v</s:Sig>`},
		// The root, after a declaration, a comment and a byte order mark.
		{"\xEF\xBB\xBF<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- c --><root>é</root>\n", "root", `<root>é</root>`},
		// The second of two same-named elements.
		{`<a><b>1</b><x><b>2</b></x></a>`, "x", `<x><b>2</b></x>`},
	}
	for _, c := range cases {
		got, ok := sourceOfFirst(t, c.doc, c.name)
		if !ok || got != c.want {
			t.Errorf("sourceOf <%s> in %q = %q (ok %v), want %q", c.name, c.doc, got, ok, c.want)
		}
	}
}

func TestXmlSourceOfNothingWithoutSource(t *testing.T) {
	r := Xml_parse(`<a><b>x</b></a>`).(SkyResult[any, any])
	if m := Xml_sourceOf(r.OkValue).(SkyMaybe[any]); m.Tag == 0 {
		t.Fatalf("sourceOf gave %v for a node from parse", m.JustValue)
	}
	r = Xml_parseWithSource(`<a>text</a>`).(SkyResult[any, any])
	kids := Xml_children(r.OkValue).([]any)
	if m := Xml_sourceOf(kids[0]).(SkyMaybe[any]); m.Tag == 0 {
		t.Fatalf("sourceOf gave %v for a text node", m.JustValue)
	}
}

func TestXmlParseWithSourceRefusesTranscodedInput(t *testing.T) {
	doc := "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a>caf\xe9</a>"
	r := Xml_parseWithSource(doc).(SkyResult[any, any])
	if r.Tag == 0 {
		t.Fatal("parseWithSource read a Latin-1 document: its offsets are not offsets in the input")
	}
	f, ok := DomainOf(r.ErrValue)
	if !ok || f.Domain != "xml" || f.Code != xmlCodeCharset {
		t.Fatalf("want xml / charset, got %v", r.ErrValue)
	}
	// parse still reads it.
	if r := Xml_parse(doc).(SkyResult[any, any]); r.Tag != 0 {
		t.Fatalf("parse refused a Latin-1 document: %v", r.ErrValue)
	}
}

func TestXmlParseWithSourceKeepsTheRefusals(t *testing.T) {
	for _, doc := range []string{
		`<!DOCTYPE a [<!ENTITY x "y">]><a>&x;</a>`,
		`<a><b></a>`,
	} {
		if r := Xml_parseWithSource(doc).(SkyResult[any, any]); r.Tag == 0 {
			t.Errorf("parseWithSource accepted %q", doc)
		}
	}
}
