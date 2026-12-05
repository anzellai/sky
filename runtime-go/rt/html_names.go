// html_names.go — the one check for an element tag name and an attribute
// name, shared by every place a name reaches markup or the DOM.
//
// # Why names need a check at all
//
// A value is escaped (`html.EscapeString`) before it is written, but a NAME
// was written as it came. `Html.attribute "x onmouseover" "…"`,
// `Html.node "img src=x onerror=…" [] []` or an attribute named
// `onclick` put script into the page past the escaping, and the same name
// made `setAttribute` / `createElement` throw in the Sky.Spa client.
//
// # Where the check runs
//
//   - applyHtmlAttrShape (Attr, BoolAttr, EventAttr): the one place an
//     attribute enters a VNode. Sky.Live's SSR, its diff patches and the
//     Sky.Spa wasm renderer all read VNodes, so they are covered here.
//   - htmlShapeToVNode (HElement): the one place a tag enters a VNode.
//   - renderVNodeInto: the tag write, for a VNode built in Go.
//   - the `htmlAttrToString` kernel (`Html.attrToString`), a second path from
//     an Attribute to markup.
//   - documentAttrs (`App.withDocument`), the attributes of <html>.
//
// # What is refused
//
//   - An attribute name that is not ASCII letters, digits, `-`, `_`, `.` and
//     `:` (first character a letter or `_`), or longer than 256 bytes.
//   - Any `on…` attribute (an inline event handler: a Sky view binds events
//     with `Html.Events` / `Ui.on…`, never with markup) and `srcdoc` (an
//     iframe document written inline). Compared without case: the HTML
//     parser lowercases attribute names.
//   - A tag name that is not an ASCII letter followed by letters, digits,
//     `-`, `_` and `.`, or longer than 128 bytes.
//
// A refused attribute is dropped and a warning is logged once per name
// (class HtmlAttributeRejected). A refused tag drops the element and its
// children and logs an error once per tag (class InvalidHtmlTag): a tag is
// almost always a literal, so a bad one is a defect in the view, not input.
package rt

import (
	"strings"
	"sync"
	"sync/atomic"
)

// validAttrName reports whether name may be written as an attribute name.
func validAttrName(name string) bool {
	if name == "" || len(name) > 256 {
		return false
	}
	for i := 0; i < len(name); i++ {
		c := name[i]
		switch {
		case c >= 'a' && c <= 'z', c >= 'A' && c <= 'Z', c == '_':
		case (c >= '0' && c <= '9') || c == '-' || c == '.' || c == ':':
			if i == 0 {
				return false
			}
		default:
			return false
		}
	}
	return true
}

// validTagName reports whether tag may be written as an element name.
func validTagName(tag string) bool {
	if tag == "" || len(tag) > 128 {
		return false
	}
	for i := 0; i < len(tag); i++ {
		c := tag[i]
		switch {
		case c >= 'a' && c <= 'z', c >= 'A' && c <= 'Z':
		case (c >= '0' && c <= '9') || c == '-' || c == '_' || c == '.':
			if i == 0 {
				return false
			}
		default:
			return false
		}
	}
	return true
}

// doctypeWrapperTag is the pseudo-element Html.doctype builds. It is never
// written as a tag (renderVNodeInto writes `<!DOCTYPE html>` for it).
const doctypeWrapperTag = "!doctype-wrapper"

// refusedAttrName reports why an attribute name may not be written, or "".
// The name is compared lower-cased, as the HTML parser reads it.
func refusedAttrName(name string) string {
	if !validAttrName(name) {
		return "invalid name"
	}
	lower := strings.ToLower(name)
	if strings.HasPrefix(lower, "on") {
		return "inline event handler"
	}
	if lower == "srcdoc" {
		return "inline iframe document"
	}
	return ""
}

// checkAttrName is refusedAttrName plus the warning. It reports whether the
// attribute may be written.
func checkAttrName(name string) bool {
	reason := refusedAttrName(name)
	if reason == "" {
		return true
	}
	htmlNameWarnOnce("attr", name, reason)
	return false
}

// checkTagName reports whether tag may be written, logging the error once.
func checkTagName(tag string) bool {
	if tag == doctypeWrapperTag || validTagName(tag) {
		return true
	}
	htmlNameWarnOnce("tag", tag, "invalid tag name")
	return false
}

// safeAttrValue is the value an attribute is written with on element tag
// ("" when the element is not known, as in Html.attrToString). It applies
// SafeAttrURL, and refuses an SVG document (`data:image/svg+xml`) where the
// browser runs it as a document with script: the `data` of an <object> (the
// only element with that attribute) and the `src` of an <embed> or <iframe>.
// With no element (tag == "") a `src` SVG document is refused as well.
func safeAttrValue(tag, key, value string) string {
	v := SafeAttrURL(key, value)
	lk := strings.ToLower(key)
	if lk != "data" && lk != "src" {
		return v
	}
	if lk == "src" {
		switch strings.ToLower(tag) {
		// "": Html.attrToString does not know the element the markup is
		// for, so it takes the safe reading.
		case "embed", "iframe", "":
		default:
			return v
		}
	}
	if isDataSVG(v) {
		return "about:blank"
	}
	return v
}

// isDataSVG reports whether v is a `data:image/svg+xml` URL, after the
// normalisation a browser applies (leading spaces and controls, any case).
func isDataSVG(v string) bool {
	var b strings.Builder
	for i := 0; i < len(v) && b.Len() < len("data:image/svg+xml"); i++ {
		c := v[i]
		if c <= 0x20 || c == 0x7f {
			continue
		}
		b.WriteByte(c)
	}
	return strings.EqualFold(b.String(), "data:image/svg+xml")
}

// rawTextFor is the text of a <script> or <style> child as it is written.
// The body is raw text (not escaped, so a JSON-LD or CSS body keeps its
// quotes), which means a `</script` or `</style` inside it ended the element
// and the rest became markup. Each is written as `<\/script` / `<\/style`:
// in JavaScript and JSON strings `\/` is `/`, and in CSS it is an escaped
// `/`, so a legal body keeps its meaning and nothing ends the element.
// Compared without case, as the parser does.
func rawTextFor(parentTag, text string) string {
	var end string
	switch parentTag {
	case "script":
		end = "</script"
	case "style":
		end = "</style"
	default:
		return text
	}
	if !strings.Contains(text, "</") {
		return text
	}
	var b strings.Builder
	b.Grow(len(text) + 8)
	for i := 0; i < len(text); {
		if text[i] == '<' && i+len(end) <= len(text) && strings.EqualFold(text[i:i+len(end)], end) {
			b.WriteString(`<\/`)
			b.WriteString(text[i+2 : i+len(end)])
			i += len(end)
			continue
		}
		b.WriteByte(text[i])
		i++
	}
	return b.String()
}

// htmlNameWarned remembers the names already logged. A name can come from
// input, so the set is bounded: past htmlNameWarnCap names the drop still
// happens, only the log line stops.
var (
	htmlNameWarned    sync.Map
	htmlNameWarnCount atomic.Int64
)

const htmlNameWarnCap = 1024

func htmlNameWarnOnce(kind, name, reason string) {
	key := kind + "\x00" + name
	if _, seen := htmlNameWarned.Load(key); seen {
		return
	}
	if htmlNameWarnCount.Load() >= htmlNameWarnCap {
		return
	}
	if _, loaded := htmlNameWarned.LoadOrStore(key, true); loaded {
		return
	}
	htmlNameWarnCount.Add(1)
	shown := name
	if len(shown) > 64 {
		shown = shown[:64] + "…"
	}
	if kind == "tag" {
		logEmit(logLevelError, "error",
			"Std.Html: an element tag name is not valid, so the element and its children are not rendered",
			map[string]any{"class": "InvalidHtmlTag", "tag": shown})
		return
	}
	logEmit(logLevelWarn, "warn",
		"Std.Html: an attribute is not written ("+reason+")",
		map[string]any{"class": "HtmlAttributeRejected", "name": shown, "reason": reason})
}
