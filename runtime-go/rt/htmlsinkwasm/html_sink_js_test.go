//go:build js && wasm

// Package htmlsinkwasm runs the HTML sink attack table (rt/html_sink_test.go)
// INSIDE Go's js/wasm build, through the Sky.Spa client's real DOM renderer
// (spaMount for the first render, spaApplyPatches for a later one), against a
// small stand-in DOM. Like a browser, the stand-in throws on an element or
// attribute name that is not valid, so a name the runtime let through fails
// the build of the tree as well as the checks below. It is driven by
// rt/html_sink_test.go, which builds this package for js/wasm and runs it
// under Node.js.
package htmlsinkwasm

import (
	"strings"
	"syscall/js"
	"testing"

	"sky-app/rt"
)

const stubDOM = `
(function () {
  // A browser throws InvalidCharacterError for these names.
  const badName = (n) => typeof n !== "string" || n === "" || /[\s\0\/>="'<]/.test(n);
  class Node {
    constructor(type) { this.nodeType = type; this.childNodes = []; this.parentNode = null; }
    get firstChild() { return this.childNodes[0] || null; }
    get firstElementChild() { return this.childNodes.find((c) => c.nodeType === 1) || null; }
    get children() { return this.childNodes.filter((c) => c.nodeType === 1); }
    get nextSibling() { const p = this.parentNode; if (!p) return null; return p.childNodes[p.childNodes.indexOf(this) + 1] || null; }
    get nextElementSibling() {
      const p = this.parentNode; if (!p) return null;
      const k = p.childNodes; for (let i = k.indexOf(this) + 1; i < k.length; i++) if (k[i].nodeType === 1) return k[i];
      return null;
    }
    appendChild(c) { if (c.parentNode) c.parentNode.removeChild(c); c.parentNode = this; this.childNodes.push(c); return c; }
    insertBefore(c, ref) {
      if (!ref) return this.appendChild(c);
      if (c.parentNode) c.parentNode.removeChild(c);
      c.parentNode = this; this.childNodes.splice(this.childNodes.indexOf(ref), 0, c); return c;
    }
    removeChild(c) { const i = this.childNodes.indexOf(c); if (i >= 0) this.childNodes.splice(i, 1); c.parentNode = null; return c; }
    replaceChild(n, o) { this.insertBefore(n, o); return this.removeChild(o); }
    remove() { if (this.parentNode) this.parentNode.removeChild(this); }
    contains(n) { for (; n; n = n.parentNode) if (n === this) return true; return false; }
    get textContent() { return this.nodeType === 3 ? this.data : this.childNodes.map((c) => c.textContent).join(""); }
    set textContent(v) { if (this.nodeType === 3) { this.data = v; return; } this.childNodes = []; if (v !== "") this.appendChild(new Text(v)); }
  }
  class Text extends Node { constructor(d) { super(3); this.data = d; } get nodeValue() { return this.data; } }
  class Element extends Node {
    constructor(tag, ns) {
      super(1);
      if (badName(tag)) throw new Error("InvalidCharacterError: createElement " + JSON.stringify(tag));
      this.localName = tag; this.namespaceURI = ns || "http://www.w3.org/1999/xhtml";
      this.tagName = ns ? tag : tag.toUpperCase(); this.attrs = new Map(); this.listeners = [];
    }
    setAttribute(k, v) {
      if (badName(k)) throw new Error("InvalidCharacterError: setAttribute " + JSON.stringify(k));
      this.attrs.set(this.namespaceURI === "http://www.w3.org/1999/xhtml" ? k.toLowerCase() : k, String(v));
    }
    getAttribute(k) { const v = this.attrs.get(k); return v === undefined ? null : v; }
    hasAttribute(k) { return this.attrs.has(k); }
    removeAttribute(k) { this.attrs.delete(k); }
    get attributes() { return Array.from(this.attrs, ([name, value]) => ({ name, value })); }
    addEventListener(t, f) { this.listeners.push(t); }
    removeEventListener() {}
    closest() { return null; }
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
    querySelectorAll(sel) {
      const m = /^\[sky-id="(.*)"\]$/.exec(sel); const out = [];
      const walk = (n) => { for (const c of n.childNodes) { if (c.nodeType !== 1) continue; if (!m || c.getAttribute("sky-id") === m[1]) { if (m) out.push(c); } walk(c); } };
      walk(this); return out;
    }
    set innerHTML(v) { if (v !== "") throw new Error("innerHTML is not modelled by this stub: " + v); this.childNodes = []; }
    get innerHTML() { return ""; }
  }
  const root = new Element("div");
  const document = {
    body: root,
    activeElement: root,
    documentElement: root,
    createElement: (t) => new Element(t),
    createElementNS: (ns, t) => new Element(t, ns),
    createTextNode: (d) => new Text(d),
    getElementById: () => null,
    querySelector: (s) => root.querySelector(s),
    querySelectorAll: (s) => root.querySelectorAll(s),
    addEventListener() {},
  };
  globalThis.document = document;
  globalThis.__sinkRoot = root;
  globalThis.__sinkFresh = () => { root.childNodes = []; const m = new Element("div"); root.appendChild(m); return m; };
  // Every element, attribute, text and listener under the root, for the checks.
  globalThis.__sinkDump = () => {
    const out = { tags: [], attrs: [], texts: [], listeners: [] };
    const walk = (n, parentTag) => {
      for (const c of n.childNodes) {
        if (c.nodeType === 3) { out.texts.push({ parent: parentTag, text: c.data }); continue; }
        out.tags.push(c.localName);
        for (const [k, v] of c.attrs) out.attrs.push({ name: k, value: v });
        for (const l of c.listeners) out.listeners.push(l);
        walk(c, c.localName);
      }
    };
    walk(root, "");
    return JSON.stringify(out);
  };
})();
`

func attr(k, v string) rt.SkyADT { return rt.SkyADT{SkyName: "Attr", Fields: []any{k, v}} }
func boolAttr(k string) rt.SkyADT {
	return rt.SkyADT{SkyName: "BoolAttr", Fields: []any{k, true}}
}
func text(s string) rt.SkyADT { return rt.SkyADT{SkyName: "HText", Fields: []any{s}} }
func el(tag string, attrs []any, kids []any) rt.SkyADT {
	return rt.SkyADT{SkyName: "HElement", Fields: []any{tag, attrs, kids}}
}

const jsonLD = `{"@context":"https://schema.org","name":"</script><script>alert(1)</SCRIPT>"}`

type sinkCase struct {
	name string
	node rt.SkyADT
	// bare is the same element with no attributes and no children, the old
	// tree for the patch leg.
	bare rt.SkyADT
	// script/style rows: the one element of this tag must hold body as text.
	rawTag, body string
}

func cases() []sinkCase {
	a := func(name, tag string, at rt.SkyADT) sinkCase {
		return sinkCase{name: name, node: el(tag, []any{at}, []any{text("x")}), bare: el(tag, []any{}, []any{})}
	}
	styleBody := "a{color:red}</STYLE><img src=x onerror=alert(1)>"
	return []sinkCase{
		a("upper-case HREF javascript", "a", attr("HREF", "javascript:alert(1)")),
		a("onclick attribute", "button", attr("onclick", "alert(1)")),
		a("upper-case OnError attribute", "img", attr("OnError", "alert(1)")),
		a("name with a space", "div", attr("x onmouseover", "alert(1)")),
		a("name with a quote", "div", attr(`x" onmouseover="alert(1)`, "y")),
		a("BoolAttr name breakout", "input", boolAttr("autofocus onfocus=alert(1)")),
		a("BoolAttr onclick", "input", boolAttr("onclick")),
		a("srcdoc", "iframe", attr("srcdoc", "<script>alert(1)</script>")),
		a("svg document in object data", "object", attr("data", "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=")),
		a("svg document in iframe src", "iframe", attr("src", " DATA:image/SVG+xml,<svg onload=alert(1)>")),
		a("svg document in embed src", "embed", attr("src", "data:image/svg+xml,<svg/onload=alert(1)>")),
		{name: "style breakout", node: el("style", []any{}, []any{text(styleBody)}), bare: el("style", []any{}, []any{}), rawTag: "style", body: styleBody},
		{name: "script breakout in JSON-LD", node: el("script", []any{attr("type", "application/ld+json")}, []any{text(jsonLD)}), bare: el("script", []any{}, []any{}), rawTag: "script", body: jsonLD},
		{name: "tag with a space", node: el("section", []any{}, []any{el("img src=x onerror=alert(1)", []any{}, []any{})}), bare: el("section", []any{}, []any{})},
		{name: "event name breakout", node: el("button", []any{rt.SkyADT{SkyName: "EventAttr", Fields: []any{rt.SkyADT{SkyName: "OnMsg", Fields: []any{`click" onmouseover="alert(1)`, "Go"}}}}}, []any{}), bare: el("button", []any{}, []any{})},
	}
}

func dump(t *testing.T) (tags []string, attrs [][2]string, texts [][2]string, listeners []string) {
	t.Helper()
	d := js.Global().Get("JSON").Call("parse", js.Global().Call("__sinkDump"))
	for i := 0; i < d.Get("tags").Length(); i++ {
		tags = append(tags, d.Get("tags").Index(i).String())
	}
	for i := 0; i < d.Get("attrs").Length(); i++ {
		x := d.Get("attrs").Index(i)
		attrs = append(attrs, [2]string{x.Get("name").String(), x.Get("value").String()})
	}
	for i := 0; i < d.Get("texts").Length(); i++ {
		x := d.Get("texts").Index(i)
		texts = append(texts, [2]string{x.Get("parent").String(), x.Get("text").String()})
	}
	for i := 0; i < d.Get("listeners").Length(); i++ {
		listeners = append(listeners, d.Get("listeners").Index(i).String())
	}
	return
}

// check applies the attack rules to the DOM the renderer built.
func check(t *testing.T, c sinkCase, leg string) {
	t.Helper()
	tags, attrs, texts, listeners := dump(t)
	for _, tag := range tags {
		if strings.ContainsAny(tag, " \"'=<>/") {
			t.Errorf("%s: element %q was created", leg, tag)
		}
		if c.rawTag == "style" && tag == "img" {
			t.Errorf("%s: the style body made an <img>", leg)
		}
	}
	for _, kv := range attrs {
		k, v := strings.ToLower(kv[0]), strings.ToLower(kv[1])
		if strings.HasPrefix(k, "on") || k == "srcdoc" || strings.ContainsAny(k, " \"'=") {
			t.Errorf("%s: attribute %q=%q was set", leg, kv[0], kv[1])
		}
		if strings.Contains(v, "javascript:") || strings.Contains(strings.TrimSpace(v), "data:image/svg") {
			t.Errorf("%s: attribute %q has the value %q", leg, kv[0], kv[1])
		}
	}
	for _, l := range listeners {
		if strings.ContainsAny(l, " \"'=") {
			t.Errorf("%s: a listener for %q was bound", leg, l)
		}
	}
	if c.rawTag != "" {
		n := 0
		for _, tag := range tags {
			if tag == c.rawTag || tag == "script" && c.rawTag == "style" {
				n++
			}
		}
		if n != 1 {
			t.Errorf("%s: %d <%s>-like elements, want 1: %v", leg, n, c.rawTag, tags)
		}
		// In the DOM the body is a text node: it holds its end tag as text
		// and can never end the element.
		found := false
		for _, tx := range texts {
			if tx[0] == c.rawTag && strings.Contains(tx[1], "alert(1)") {
				found = true
			}
		}
		if !found {
			t.Errorf("%s: the <%s> body is not its text: %v", leg, c.rawTag, texts)
		}
	}
}

func TestWasmHtmlSinkAttackTable(t *testing.T) {
	js.Global().Call("eval", stubDOM)
	for _, c := range cases() {
		t.Run(c.name, func(t *testing.T) {
			// The first render.
			mount := js.Global().Call("__sinkFresh")
			rt.SpaMountHtmlForTesting(mount, el("div", []any{}, []any{c.node}))
			check(t, c, "mount")

			// A later render: the bare element is in the DOM, the attack
			// arrives as a patch.
			mount = js.Global().Call("__sinkFresh")
			old := rt.SpaMountHtmlForTesting(mount, el("div", []any{}, []any{c.bare}))
			if missing := rt.SpaPatchHtmlForTesting(old, el("div", []any{}, []any{c.node})); len(missing) > 0 {
				t.Fatalf("patch targets missing: %v", missing)
			}
			check(t, c, "patch")
		})
	}
}
