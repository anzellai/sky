//go:build !js

package rt

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"
)

// The HTML sink attack table (v0.33.0, P8). Each row is one way a name or a
// raw-text body used to put script into a page past the value escaping. The
// same table runs on every renderer that turns a Sky view into markup or DOM:
//
//   - SSR (HtmlRender / renderVNode): Sky.Live's first paint and Sky.Spa's
//     server-rendered page.
//   - the diff patch (diffTrees): Sky.Live's update stream and the Sky.Spa
//     client's patcher, both against an empty and an attribute-less old tree.
//   - Html.attrToString (htmlAttrToString), for the attribute rows.
//   - App.withDocument (documentAttrs), for the attribute rows.
//   - the Sky.Spa wasm renderer: TestHtmlSinkAttackTableInWasm below builds
//     rt/htmlsinkwasm for js/wasm and runs the same rows against a DOM stub
//     that throws, as a browser does, on a bad name.
//
// Every row states the bytes that must never appear in the output
// (compared without case).

type htmlSinkCase struct {
	name string
	// attr is the attribute under test, or nil for a node row.
	attr *SkyADT
	// node is the view under test.
	node SkyADT
	// forbidden must not appear in any output (lower-cased compare).
	forbidden []string
	// rawText: the row is a <script>/<style> body; check the end tag count.
	rawTag string
}

func sinkAttr(k, v string) SkyADT { return SkyADT{SkyName: "Attr", Fields: []any{k, v}} }
func sinkBool(k string) SkyADT    { return SkyADT{SkyName: "BoolAttr", Fields: []any{k, true}} }
func sinkText(s string) SkyADT    { return SkyADT{SkyName: "HText", Fields: []any{s}} }
func sinkEl(tag string, attrs []any, kids []any) SkyADT {
	return SkyADT{SkyName: "HElement", Fields: []any{tag, attrs, kids}}
}

// The script body is a JSON-LD document whose string holds the breakout.
const htmlSinkJSONLD = `{"@context":"https://schema.org","name":"</script><script>alert(1)</SCRIPT>"}`

func htmlSinkCases() []htmlSinkCase {
	attrRow := func(name, tag string, a SkyADT, forbidden ...string) htmlSinkCase {
		aa := a
		return htmlSinkCase{name: name, attr: &aa, node: sinkEl(tag, []any{a}, []any{sinkText("x")}), forbidden: forbidden}
	}
	return []htmlSinkCase{
		attrRow("upper-case HREF javascript", "a", sinkAttr("HREF", "javascript:alert(1)"), "javascript:"),
		attrRow("onclick attribute", "button", sinkAttr("onclick", "alert(1)"), "onclick", "alert(1)"),
		attrRow("upper-case OnError attribute", "img", sinkAttr("OnError", "alert(1)"), "onerror", "alert(1)"),
		attrRow("name with a space", "div", sinkAttr("x onmouseover", "alert(1)"), "onmouseover", "alert(1)"),
		attrRow("name with a quote", "div", sinkAttr(`x" onmouseover="alert(1)`, "y"), "onmouseover", "alert(1)"),
		attrRow("BoolAttr name breakout", "input", sinkBool("autofocus onfocus=alert(1)"), "onfocus", "alert(1)"),
		attrRow("BoolAttr onclick", "input", sinkBool("onclick"), "onclick"),
		attrRow("srcdoc", "iframe", sinkAttr("srcdoc", "<script>alert(1)</script>"), "srcdoc", "alert(1)"),
		attrRow("svg document in object data", "object", sinkAttr("data", "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="), "data:image/svg"),
		attrRow("svg document in iframe src", "iframe", sinkAttr("src", " DATA:image/SVG+xml,<svg onload=alert(1)>"), "data:image/svg", "alert(1)"),
		attrRow("svg document in embed src", "embed", sinkAttr("src", "data:image/svg+xml,<svg/onload=alert(1)>"), "data:image/svg", "alert(1)"),
		{
			name:      "style breakout",
			node:      sinkEl("style", []any{}, []any{sinkText("a{color:red}</STYLE><img src=x onerror=alert(1)>")}),
			forbidden: []string{"</style><img"},
			rawTag:    "style",
		},
		{
			name:      "styleNode breakout (raw CSS)",
			node:      sinkEl("style", []any{}, []any{SkyADT{SkyName: "HRaw", Fields: []any{"b{}</style><script>alert(1)</script>"}}}),
			forbidden: []string{"</style><script>"},
			rawTag:    "style",
		},
		{
			name:      "script breakout in JSON-LD",
			node:      sinkEl("script", []any{sinkAttr("type", "application/ld+json")}, []any{sinkText(htmlSinkJSONLD)}),
			forbidden: []string{"</script><script>"},
			rawTag:    "script",
		},
		{
			name:      "tag with a space",
			node:      sinkEl("div", []any{}, []any{sinkEl("img src=x onerror=alert(1)", []any{}, []any{})}),
			forbidden: []string{"onerror", "alert(1)"},
		},
		{
			name:      "event name breakout",
			node:      sinkEl("button", []any{SkyADT{SkyName: "EventAttr", Fields: []any{SkyADT{SkyName: "OnMsg", Fields: []any{`click" onmouseover="alert(1)`, "Go"}}}}}, []any{}),
			forbidden: []string{"onmouseover", "alert(1)"},
		},
	}
}

// checkSinkOutput applies a row's assertions to one renderer's output.
func checkSinkOutput(t *testing.T, c htmlSinkCase, renderer, out string) {
	t.Helper()
	low := strings.ToLower(out)
	for _, f := range c.forbidden {
		if strings.Contains(low, strings.ToLower(f)) {
			t.Errorf("%s / %s: output holds %q:\n%s", c.name, renderer, f, out)
		}
	}
	if c.rawTag != "" {
		end := "</" + c.rawTag
		if n := strings.Count(low, end); n > 1 {
			t.Errorf("%s / %s: %d %q end tags, want at most 1 (the body broke out):\n%s", c.name, renderer, n, end, out)
		}
	}
}

func sinkRoot(n SkyADT) VNode {
	vn := HtmlToVNode(sinkEl("div", []any{}, []any{n}))
	assignSkyIDs(&vn, "r")
	return vn
}

// patchText collects every markup-bearing field of a patch list.
func patchText(ps []Patch) string {
	var b strings.Builder
	for _, p := range ps {
		for _, s := range []*string{p.Text, p.HTML, p.Replace} {
			if s != nil {
				b.WriteString(*s)
				b.WriteByte('\n')
			}
		}
		for k, v := range p.Attrs {
			b.WriteString(k + "=" + v + "\n")
		}
		for _, k := range p.Kids {
			if k.HTML != nil {
				b.WriteString(*k.HTML + "\n")
			}
		}
	}
	return b.String()
}

func TestHtmlSinkAttackTable(t *testing.T) {
	for _, c := range htmlSinkCases() {
		// SSR.
		checkSinkOutput(t, c, "SSR", HtmlRender(c.node))

		// The diff patch: from an empty parent (the node is inserted as
		// markup) and from the same element with no attributes and no
		// children (attribute and text patches).
		empty := sinkRoot(sinkEl("span", []any{}, []any{}))
		emptyDiv := HtmlToVNode(sinkEl("div", []any{}, []any{}))
		assignSkyIDs(&emptyDiv, "r")
		newTree := sinkRoot(c.node)
		checkSinkOutput(t, c, "diff from empty", patchText(diffTrees(&emptyDiv, &newTree, nil)))
		checkSinkOutput(t, c, "diff from other node", patchText(diffTrees(&empty, &newTree, nil)))
		bare := sinkRoot(sinkEl(AsString(c.node.Fields[0]), []any{}, []any{}))
		checkSinkOutput(t, c, "diff from bare node", patchText(diffTrees(&bare, &newTree, nil)))

		if c.attr == nil {
			continue
		}
		// Html.attrToString.
		checkSinkOutput(t, c, "Html.attrToString", htmlAttrToString(*c.attr))

		// App.withDocument: the same names on <html>.
		k := AsString(c.attr.Fields[0])
		v := k
		if c.attr.SkyName == "Attr" {
			v = AsString(c.attr.Fields[1])
		}
		doc := renderDocAttrs(documentAttrs(docFn(docAttrADT(k, v)), nil))
		checkSinkOutput(t, c, "App.withDocument", doc)
	}
}

// A legal JSON-LD body is still the same JSON after the script rule, and an
// ordinary attribute set is untouched by the name checks.
func TestHtmlSinkKeepsLegalContent(t *testing.T) {
	out := HtmlRender(sinkEl("script", []any{sinkAttr("type", "application/ld+json")}, []any{sinkText(htmlSinkJSONLD)}))
	start := strings.Index(out, ">") + 1
	end := strings.LastIndex(out, "</script>")
	if start <= 0 || end < start {
		t.Fatalf("no script body in %q", out)
	}
	var got, want map[string]any
	if err := json.Unmarshal([]byte(out[start:end]), &got); err != nil {
		t.Fatalf("the JSON-LD body is not JSON after rendering: %v\n%s", err, out)
	}
	if err := json.Unmarshal([]byte(htmlSinkJSONLD), &want); err != nil {
		t.Fatal(err)
	}
	if got["name"] != want["name"] {
		t.Fatalf("JSON-LD name changed: got %q want %q", got["name"], want["name"])
	}

	legal := HtmlRender(sinkEl("svg", []any{
		sinkAttr("viewBox", "0 0 10 10"), sinkAttr("aria-label", "chart"), sinkAttr("data-sky-x", "1"),
		sinkAttr("xlink:href", "#a"), sinkAttr("href", "https://example.test/"), sinkBool("hidden"),
	}, []any{sinkEl("foreignObject", []any{}, []any{}), sinkEl("my-widget", []any{}, []any{})}))
	for _, want := range []string{`viewBox="0 0 10 10"`, `aria-label="chart"`, `data-sky-x="1"`, `xlink:href="#a"`, `href="https://example.test/"`, `hidden="hidden"`, "<foreignObject", "<my-widget"} {
		if !strings.Contains(legal, want) {
			t.Errorf("legal markup lost %q:\n%s", want, legal)
		}
	}
	// An <img> may still show an SVG image: only a document context runs it.
	img := HtmlRender(sinkEl("img", []any{sinkAttr("src", "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=")}, []any{}))
	if !strings.Contains(img, "data:image/svg+xml") {
		t.Errorf("an <img> SVG data URL was refused: %s", img)
	}
	// A style body without an end tag is written as it is.
	css := "a > b { content: \"</\"; }"
	if got := rawTextFor("style", css); got != css {
		t.Errorf("rawTextFor changed a style body with no end tag: %q", got)
	}
}

// The name checks themselves.
func TestHtmlNameChecks(t *testing.T) {
	for _, n := range []string{"href", "aria-label", "data-x.y", "xlink:href", "viewBox", "_x", "sky-id"} {
		if !validAttrName(n) {
			t.Errorf("validAttrName(%q) = false", n)
		}
	}
	for _, n := range []string{"", "a b", "a\"", "a=b", "a>b", "a/b", "1a", "-a", ":a", "a\x00", "é", strings.Repeat("a", 257)} {
		if validAttrName(n) {
			t.Errorf("validAttrName(%q) = true", n)
		}
	}
	for _, n := range []string{"onclick", "ONLOAD", "onX", "srcdoc", "SrcDoc"} {
		if refusedAttrName(n) == "" {
			t.Errorf("refusedAttrName(%q) = \"\"", n)
		}
	}
	for _, n := range []string{"div", "h1", "my-widget", "foreignObject", "svg"} {
		if !validTagName(n) {
			t.Errorf("validTagName(%q) = false", n)
		}
	}
	for _, n := range []string{"", "a b", "1a", "-a", "a>", "a/", "script/", "!doctype", strings.Repeat("a", 129)} {
		if validTagName(n) {
			t.Errorf("validTagName(%q) = true", n)
		}
	}
}

// The warning for a refused name is logged once per name, and the set of
// remembered names is bounded.
func TestHtmlNameWarnOnceIsBounded(t *testing.T) {
	before := htmlNameWarnCount.Load()
	for i := 0; i < 3; i++ {
		checkAttrName("onfoo-once-test")
	}
	if got := htmlNameWarnCount.Load() - before; got > 1 {
		t.Fatalf("one name logged %d times", got)
	}
	for i := 0; i < 2*htmlNameWarnCap; i++ {
		checkAttrName("x y" + strings.Repeat("z", i%50) + string(rune('a'+i%26)) + strconv.Itoa(i))
	}
	if htmlNameWarnCount.Load() > htmlNameWarnCap {
		t.Fatalf("remembered %d names, cap is %d", htmlNameWarnCount.Load(), htmlNameWarnCap)
	}
}

// __skyReviveScripts re-creates a <script> a patch inserted. It admits an
// inline body only beside a src= (the src runs, the body does not), and under
// the strict policy (SKY_CSP=strict, or the same policy from a proxy) an
// inline script is blocked by the browser anyway: script-src has no
// 'unsafe-inline', no nonce and no hash, so no inline body can run. This pins
// both halves, so a change to either is a decision, not an accident.
func TestReviveScriptsInlineBlockedUnderStrictCSP(t *testing.T) {
	policy := strictCSPPolicy()
	var scriptSrc string
	for _, d := range strings.Split(policy, ";") {
		d = strings.TrimSpace(d)
		if strings.HasPrefix(d, "script-src ") {
			scriptSrc = d
		}
	}
	if scriptSrc == "" {
		t.Fatalf("the strict policy has no script-src: %q", policy)
	}
	for _, bad := range []string{"'unsafe-inline'", "'unsafe-eval'", "'unsafe-hashes'", "'nonce-", "'sha256-", "'sha384-", "'sha512-", "'strict-dynamic'", "*", "data:"} {
		if strings.Contains(scriptSrc, bad) {
			t.Errorf("strict script-src admits inline or foreign script (%s): %q", bad, scriptSrc)
		}
	}
	js := liveClientJS
	i := strings.Index(js, "function __skyReviveScripts(")
	if i < 0 {
		t.Fatal("__skyReviveScripts not found in the client")
	}
	body := js[i:]
	if j := strings.Index(body, "\n}\n"); j > 0 {
		body = body[:j]
	}
	if !strings.Contains(body, "if (!hasSrc && hasInline)") || !strings.Contains(body, "continue;") {
		t.Errorf("__skyReviveScripts no longer rejects an inline-only script")
	}
	if !strings.Contains(body, "if (hasSrc && hasInline)") {
		t.Errorf("__skyReviveScripts copies an inline body without src=")
	}
}

// The Sky.Spa wasm renderer, in Go's js/wasm build under Node.js.
func TestHtmlSinkAttackTableInWasm(t *testing.T) {
	node := requireNode(t)
	goroot := runtime.GOROOT()
	execJS := filepath.Join(goroot, "lib", "wasm", "wasm_exec_node.js")
	if _, err := os.Stat(execJS); err != nil {
		t.Fatalf("the Go toolchain has no lib/wasm/wasm_exec_node.js: %v", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Minute)
	defer cancel()
	bin := filepath.Join(t.TempDir(), "htmlsink.test.wasm")
	build := exec.CommandContext(ctx, filepath.Join(goroot, "bin", "go"), "test", "-c", "-o", bin, "./htmlsinkwasm/")
	build.Env = append(os.Environ(), "GOOS=js", "GOARCH=wasm", "CGO_ENABLED=0")
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("building the wasm test failed: %v\n%s", err, out)
	}
	cmd := exec.CommandContext(ctx, node, execJS, bin, "-test.count=1", "-test.v")
	cmd.Env = []string{"PATH=" + filepath.Dir(node)}
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("the wasm test failed: %v\n%s", err, out)
	}
	if !strings.Contains(string(out), "--- PASS: TestWasmHtmlSinkAttackTable") {
		t.Fatalf("TestWasmHtmlSinkAttackTable did not pass:\n%s", out)
	}
	if n := strings.Count(string(out), "    --- PASS: TestWasmHtmlSinkAttackTable/"); n != 15 {
		t.Fatalf("want 15 passing subtests, got %d:\n%s", n, out)
	}
}
