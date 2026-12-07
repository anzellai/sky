package rt

// live_js_css_attr_escape_test.go — the browser clients build CSS attribute
// selectors ([sky-id="…"], tag[name="…"]) from values they do not control
// (a sky-id from a server patch, a form control's name). Before v0.33.0 they
// escaped `"` but not `\` (CodeQL js/incomplete-sanitization): a value
// ending in `\` escaped the closing quote, so `[sky-id="a\"]` matched the
// wrong element or threw a SyntaxError that dropped the patch. Every such
// site now goes through __skyCssStr, which uses CSS.escape where the browser
// has it and otherwise escapes `\`, `"` and line breaks.

import (
	"os"
	"os/exec"
	"regexp"
	"strings"
	"testing"
)

// clientAttrSelectorSources is the browser JS checked here. The desktop
// shell's webviewSharedJS joins on darwin with cgo (live_js_css_attr_escape_webview_test.go).
var clientAttrSelectorSources = func() map[string]string {
	return map[string]string{"liveClientJS": liveClientJS}
}

// attrSelectorConcat matches `="' + <expr> + '"]` in the client source.
var attrSelectorConcat = regexp.MustCompile(`="' \+ ([^\n]*?) \+ '"\]`)

func TestClientCssAttrSelectorsEscapeBackslash(t *testing.T) {
	for name, src := range clientAttrSelectorSources() {
		if strings.Contains(src, `.replace(/"/g, '\\"')`) {
			t.Errorf("%s: a CSS attribute value escapes `\"` only; route it through __skyCssStr", name)
		}
		sites := attrSelectorConcat.FindAllStringSubmatch(src, -1)
		if len(sites) == 0 {
			t.Errorf("%s: no attribute-selector concatenation found (the pattern drifted)", name)
		}
		for _, m := range sites {
			if !strings.HasPrefix(m[1], "__skyCssStr(") {
				t.Errorf("%s: attribute selector built from %q, not __skyCssStr(...)", name, m[1])
			}
		}
		if !strings.Contains(src, "function __skyCssStr(") {
			t.Errorf("%s: __skyCssStr is not defined", name)
		}
	}
}

// The escaper itself, run in node: the selector string it builds must parse
// back (CSS string-token rules) to the original value, with and without
// CSS.escape.
const cssStrHarness = `
const fs = require("fs");
const src = fs.readFileSync(process.argv[2], "utf8");
const start = src.indexOf("function __skyCssStr(");
if (start < 0) { console.log("FAIL no __skyCssStr"); process.exit(0); }
let depth = 0, end = -1;
for (let i = src.indexOf("{", start); i < src.length; i++) {
  if (src[i] === "{") depth++;
  else if (src[i] === "}") { depth--; if (depth === 0) { end = i + 1; break; } }
}
const fnSrc = src.slice(start, end);
// CSS Syntax §4.3.5 (string token) + §4.3.7 (escape), enough for the test.
function parseQuoted(sel) {
  const m = sel.match(/^\[sky-id="/);
  if (!m) return null;
  let i = m[0].length, out = "";
  for (;;) {
    if (i >= sel.length) return null;
    const c = sel[i];
    if (c === '"') { i++; break; }
    if (c === "\n") return null;
    if (c === "\\") {
      i++;
      const h = sel.slice(i).match(/^[0-9a-fA-F]{1,6}/);
      if (h) { out += String.fromCodePoint(parseInt(h[0], 16)); i += h[0].length; if (/[ \t\n]/.test(sel[i] || "")) i++; continue; }
      if (sel[i] === "\n") { i++; continue; }
      out += sel[i]; i++; continue;
    }
    out += c; i++;
  }
  return sel.slice(i) === "]" ? out : null;
}
const values = ['plain', 'a"b', 'a\\', 'a\\"]', '\\"', 'x\\\\y"', 'line\nbreak', 'r.0#div.1#p'];
let fails = 0;
for (const withCss of [false, true]) {
  const CSS = withCss ? { escape: (v) => v.replace(/[^a-zA-Z0-9_-]/g, (ch) => "\\" + ch.codePointAt(0).toString(16) + " ") } : undefined;
  const fn = new Function("CSS", fnSrc + "; return __skyCssStr;")(CSS);
  for (const v of values) {
    const sel = '[sky-id="' + fn(v) + '"]';
    const back = parseQuoted(sel);
    if (back !== v) { fails++; console.log("FAIL css=" + withCss + " " + JSON.stringify(v) + " -> " + JSON.stringify(sel) + " -> " + JSON.stringify(back)); }
  }
}
console.log(fails ? "FAILED" : "OK");
`

func TestClientCssStrRoundTrips(t *testing.T) {
	requireNode(t)
	dir := t.TempDir()
	h := dir + "/h.js"
	if err := os.WriteFile(h, []byte(cssStrHarness), 0o600); err != nil {
		t.Fatal(err)
	}
	for name, src := range clientAttrSelectorSources() {
		p := dir + "/" + name + ".js"
		if err := os.WriteFile(p, []byte(src), 0o600); err != nil {
			t.Fatal(err)
		}
		out, err := exec.Command("node", h, p).CombinedOutput()
		if err != nil {
			t.Fatalf("%s: node: %v\n%s", name, err, out)
		}
		if !strings.Contains(string(out), "OK") {
			t.Errorf("%s:\n%s", name, out)
		}
	}
}
