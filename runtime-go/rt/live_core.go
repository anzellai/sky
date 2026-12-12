package rt

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"html"
	"net/http"
	"os"
	"reflect"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"
)

type VNode struct {
	Kind     string // "element" | "text" | "raw"
	Tag      string
	Text     string
	Attrs    map[string]string
	Events   map[string]any // event name -> Sky Msg value
	Children []VNode
	// SkyID is a per-element stable key assigned by assignSkyIDs before
	// rendering. Used by the diff protocol to address patch targets.
	SkyID string
}

func vtext(s string) VNode {
	return VNode{Kind: "text", Text: s}
}

// eventPair is a rendered event binding (event name → Sky Msg value).
// Produced by the Sky-source Std.Html.Events module through the
// htmlAttrToString FFI path and consumed by renderVNode + the TUI
// renderer (tui_ui.go).
type eventPair struct {
	name string
	msg  any
}

func asList(v any) []any {
	if v == nil {
		return nil
	}
	v = unwrapAny(v)
	if l, ok := v.([]any); ok {
		return l
	}
	// Handle typed slices ([]string, []int, etc.) via reflect
	rv := reflect.ValueOf(v)
	if rv.Kind() == reflect.Slice {
		n := rv.Len()
		out := make([]any, n)
		for i := 0; i < n; i++ {
			out[i] = rv.Index(i).Interface()
		}
		return out
	}
	return []any{v}
}

// HtmlToVNode converts a Sky `Html` ADT value to a VNode.  An
// actual VNode is passed through unchanged (Std.Ui's `Raw` escape
// hatch, and any value already in VNode form).
func HtmlToVNode(node any) VNode {
	StackGuard()
	node = unwrapAny(node)
	if vn, ok := node.(VNode); ok {
		return vn
	}
	// Fast path: a legacy SkyADT Html value (the shape every Std.Html /
	// Std.Ui builder produces). Skips unwrapADTShape's interface
	// re-dispatch and, below, the reflect-boxing of typed child/attr
	// slices — the single largest render-path allocation site.
	if adt, ok := node.(SkyADT); ok {
		return htmlShapeToVNode(adt.SkyName, adt.Fields)
	}
	name, _, fields, ok := unwrapADTShape(node)
	if !ok {
		// Defensive: a non-Html value reached the converter — render
		// it as text rather than panicking.
		return vtext(fmt.Sprintf("%v", stackShallow(node)))
	}
	return htmlShapeToVNode(name, fields)
}

// htmlShapeToVNode lowers an already-introspected Html ADT (its variant
// name + fields) into a VNode. Shared by HtmlToVNode's fast and reflect
// paths so both produce byte-identical output.
func htmlShapeToVNode(name string, fields []any) VNode {
	StackGuard()
	switch name {
	case "HText":
		if len(fields) > 0 {
			return vtext(AsString(fields[0]))
		}
		return vtext("")
	case "HRaw":
		if len(fields) > 0 {
			return VNode{Kind: "raw", Text: AsString(fields[0])}
		}
		return VNode{Kind: "raw"}
	case "HElement":
		if len(fields) < 3 {
			return vtext("")
		}
		// Attrs/Events are deliberately left nil here and created on
		// first write by applyHtmlAttr. Two maps were being allocated
		// for EVERY element whether or not it had any attribute or
		// event, and both are retained for the lifetime of the session
		// inside prevTree — 30% of the 336 kB a session holds
		// (`docs/perf/skylive-interaction-cost.md`, "The attribution").
		//
		// Every reader is nil-safe by construction: an index read, a
		// comma-ok read, `range`, `len` and `delete` all behave on a nil
		// map exactly as they do on an empty one. Text and raw nodes
		// have shipped with nil Attrs/Events through this same pipeline
		// since `vtext` was written, so the nil case is not a new one.
		// The only nil-unsafe operation is a map ASSIGN, and every
		// assign lives in applyHtmlAttr below.
		tag := AsString(fields[0])
		// A tag is written into markup and handed to createElement as it
		// is, so a bad one is refused here, before any renderer sees it
		// (html_names.go): the element and its children are dropped.
		if !checkTagName(tag) {
			return vtext("")
		}
		vn := VNode{
			Kind: "element",
			Tag:  tag,
		}
		appendHtmlAttrs(&vn, fields[1])
		appendHtmlChildren(&vn, fields[2])
		return vn
	default:
		return vtext("")
	}
}

// appendHtmlAttrs folds an HElement's attribute field into a VNode.
//
// Std.Html / Std.Ui emit the attribute list as a typed `[]SkyADT`
// (`Std_Html_Attributes_Attribute` is a type alias for `rt.SkyADT`), which
// arrives here boxed in a single `any`. Iterating it directly — rather
// than through `asList` — avoids allocating a `[]any` copy AND avoids
// `reflect.Value.Interface` boxing every element (`reflect.unsafe_New`),
// which the render profile attributed ~22% of all objects to. The `[]any`
// and reflect branches preserve behaviour for the erased/mixed case.
func appendHtmlAttrs(vn *VNode, attrsField any) {
	switch attrs := attrsField.(type) {
	case []SkyADT:
		for i := range attrs {
			applyHtmlAttrADT(vn, attrs[i])
		}
	case []any:
		for _, a := range attrs {
			applyHtmlAttr(vn, a)
		}
	default:
		for _, a := range asList(attrsField) {
			applyHtmlAttr(vn, a)
		}
	}
}

// appendHtmlChildren lowers an HElement's child field into vn.Children.
// Mirrors appendHtmlAttrs: the typed `[]SkyADT` path recurses without
// boxing, and pre-sizes Children (each child yields exactly one VNode) so
// the slice does not grow through repeated reallocation.
func appendHtmlChildren(vn *VNode, kidsField any) {
	StackGuard()
	switch kids := kidsField.(type) {
	case []SkyADT:
		if len(kids) == 0 {
			return
		}
		vn.Children = make([]VNode, 0, len(kids))
		for i := range kids {
			vn.Children = append(vn.Children, htmlShapeToVNode(kids[i].SkyName, kids[i].Fields))
		}
	case []any:
		if len(kids) == 0 {
			return
		}
		vn.Children = make([]VNode, 0, len(kids))
		for _, c := range kids {
			vn.Children = append(vn.Children, HtmlToVNode(c))
		}
	default:
		for _, c := range asList(kidsField) {
			vn.Children = append(vn.Children, HtmlToVNode(c))
		}
	}
}

// setAttr writes one attribute, creating the map on first use.
// HtmlToVNode leaves Attrs nil; this is the only place it is filled.
func (vn *VNode) setAttr(k, v string) {
	if vn.Attrs == nil {
		vn.Attrs = make(map[string]string, 1)
	}
	vn.Attrs[k] = v
}

// setEvent writes one event binding, creating the map on first use.
func (vn *VNode) setEvent(name string, msg any) {
	if vn.Events == nil {
		vn.Events = make(map[string]any, 1)
	}
	vn.Events[name] = msg
}

// applyHtmlAttr folds one Sky `Attribute` ADT value into a VNode.
func applyHtmlAttr(vn *VNode, a any) {
	a = unwrapAny(a)
	name, _, fields, ok := unwrapADTShape(a)
	if !ok {
		return
	}
	applyHtmlAttrShape(vn, name, fields)
}

// applyHtmlAttrADT is applyHtmlAttr's fast path for a legacy SkyADT
// attribute — the shape every Std.Html / Std.Ui builder produces. It skips
// unwrapAny (a no-op for a plain SkyADT: that struct has no OkValue /
// JustValue field to unwrap) and unwrapADTShape's interface re-dispatch,
// reading .SkyName / .Fields directly. Behaviour is identical to
// applyHtmlAttr for SkyADT inputs.
func applyHtmlAttrADT(vn *VNode, adt SkyADT) {
	applyHtmlAttrShape(vn, adt.SkyName, adt.Fields)
}

// applyHtmlAttrShape folds one introspected attribute (variant name +
// fields) into a VNode. Shared by applyHtmlAttr and applyHtmlAttrADT.
func applyHtmlAttrShape(vn *VNode, name string, fields []any) {
	switch name {
	case "Attr":
		if len(fields) >= 2 {
			k := AsString(fields[0])
			// The name is checked and the value made safe HERE, the one place
			// every attribute enters a VNode — so `Std.Ui`, `Std.Html` and
			// `Std.Markdown` are all covered by one guard, on the server-render
			// path, the diff/patch path and the Sky.Spa wasm renderer alike.
			// A bad name, an `on…` handler or `srcdoc` is dropped
			// (html_names.go); a URL whose scheme executes script is
			// neutralised (`SafeAttrURL`, `safeAttrValue`).
			if !checkAttrName(k) {
				return
			}
			v := safeAttrValue(vn.Tag, k, AsString(fields[1]))
			// `class` and `style` are HTML's space- and
			// semicolon-separated multi-valued attributes — multiple
			// `class "foo bar"` + `class "baz"` calls on the same
			// element should produce `class="foo bar baz"` not
			// `class="baz"` (which would silently drop the earlier
			// values).  Same shape: `Border.shadow {…}` + `Border.glow`
			// each emit a `style` attr that need joining.  Other attrs
			// retain the last-wins semantics (Sky users writing two
			// `href` or two `value` would expect override, not
			// concatenation).
			if existing, ok := vn.Attrs[k]; ok && existing != "" {
				switch k {
				case "class":
					vn.setAttr(k, existing+" "+v)
					return
				case "style":
					sep := "; "
					if strings.HasSuffix(existing, ";") {
						sep = " "
					}
					vn.setAttr(k, existing+sep+v)
					return
				}
			}
			vn.setAttr(k, v)
		}
	case "BoolAttr":
		if len(fields) >= 2 && AsBool(fields[1]) {
			k := AsString(fields[0])
			if !checkAttrName(k) {
				return
			}
			vn.setAttr(k, k)
		}
	case "EventAttr":
		if len(fields) >= 1 {
			ev := unwrapAny(fields[0])
			if _, _, evFields, ok := unwrapADTShape(ev); ok && len(evFields) >= 2 {
				// OnMsg / OnString / OnBool: Fields[0] = event name,
				// Fields[1] = Msg value (OnMsg) or handler fn. An island
				// event's handler is wrapped so dispatch reads its Result
				// (island_core.go).
				evName := AsString(evFields[0])
				// The name is written as the attribute `sky-<name>` (SSR)
				// and passed to addEventListener (Sky.Spa), so it must be an
				// attribute name too.
				if !checkAttrName("sky-" + evName) {
					return
				}
				vn.setEvent(evName, wrapIslandHandler(evName, evFields[1]))
			}
		}
	case "NoAttr":
		// no-op sentinel — skip
	}
}

// HtmlRender serialises a Sky `Html` ADT to an HTML string.
func HtmlRender(node any) string {
	return renderVNode(HtmlToVNode(node), map[string]any{})
}

// HtmlRenderWithHandlers serialises a Sky `Html` ADT to an HTML string
// AND returns the per-hid typed-Msg lookup table populated by the
// internal renderer. Caller-owned alternative to HtmlRender for paths
// that need to dispatch hid-keyed events (e.g. the inline Sky Console
// mount that console_app used to have).
//
// idPrefix is the stable namespace anchor for assignSkyIDs. Use "r"
// to match the host Sky.Live convention; the console plane MAY pick
// a different prefix ("console") so its sky-ids never collide with
// the host's when both surfaces run in the same page (the console
// scopes click capture to [data-sky-console] so this only matters
// for diagnostic clarity).
//
// The function ALSO runs the Std.Ui style-marker rewriters
// (applyStyleInjections — media-query / pseudo-class / transition /
// animation hoisting) so the emitted HTML matches what Sky.Live's
// commitRender path emits. Without this, dynamic styles wouldn't
// hydrate on the inline mount's first paint.
//
// Wire shape for the returned map:
//
//	"<sky-id>.<event>" → typed Msg (Sky-side Msg constructor value)
//
// matches the host's `data-sky-hid="<id>"` attribute the client JS
// reads. dispatchConsoleMsg's hid-keyed lookup consumes this map to
// resolve a Msg without re-deriving it from the wire payload.
func HtmlRenderWithHandlers(node any, idPrefix string) (string, map[string]any) {
	if idPrefix == "" {
		idPrefix = "r"
	}
	handlers := map[string]any{}
	vn := HtmlToVNode(node)
	assignSkyIDs(&vn, idPrefix)
	applyStyleInjections(&vn)
	body := renderVNode(vn, handlers)
	return body, handlers
}

func init() {
	RegisterPure("htmlRender", func(args []any) any {
		if len(args) < 1 {
			return ""
		}
		return HtmlRender(args[0])
	})
	RegisterPure("htmlEscapeText", func(args []any) any {
		if len(args) < 1 {
			return ""
		}
		return htmlEscapeText(AsString(args[0]))
	})
	RegisterPure("htmlEscapeAttr", func(args []any) any {
		if len(args) < 1 {
			return ""
		}
		return htmlEscapeAttr(AsString(args[0]))
	})
	RegisterPure("htmlAttrToString", func(args []any) any {
		if len(args) < 1 {
			return ""
		}
		return htmlAttrToString(args[0])
	})
}

// htmlAttrToString is `Html.attrToString`: one Attribute as markup.
func htmlAttrToString(attr any) string {
	a := unwrapAny(attr)
	name, _, fields, ok := unwrapADTShape(a)
	if !ok {
		return ""
	}
	switch name {
	case "Attr":
		if len(fields) >= 2 {
			// `Html.attrToString` is a second, independent path from an
			// `Attribute` to markup, so it needs the same guard — a check
			// applied on only one of two renderers is not a check.
			k := AsString(fields[0])
			if !checkAttrName(k) {
				return ""
			}
			return k + "=\"" +
				htmlEscapeAttr(safeAttrValue("", k, AsString(fields[1]))) + "\""
		}
	case "BoolAttr":
		if len(fields) >= 2 && AsBool(fields[1]) {
			if k := AsString(fields[0]); checkAttrName(k) {
				return k
			}
		}
	}
	return ""
}

// renderVNode serialises a VNode subtree to HTML and, as it goes,
// registers every event binding it emits into `handlers`.
//
// It is a thin wrapper over renderVNodeInto, which is where the work
// happens. The recursion threads ONE builder rather than returning a
// string per node. The previous shape gave every element its own
// strings.Builder, grew it through several doublings, produced a string,
// and had the parent copy those bytes into ITS builder — so a leaf's bytes
// were copied once per level of nesting above it, and each of the ~390
// elements of a reference page paid its own allocation series.
//
// Measured on the 389-element gate fixture (`live_alloc_gate_test.go`),
// arm64, go1.26.1: 2,632 -> 692 allocations and 380 kB -> 176 kB per
// render for the builder change, then 692 -> 212 and 176 kB -> 162 kB once
// the per-event-binding fmt.Sprintf below went with it. Output is
// byte-identical: the walk order, the escaping and the emission order are
// untouched, which is what `xtask repro` and `build-run --golden` pin.
func renderVNode(n VNode, handlers map[string]any) string {
	return renderVNodeSized(n, handlers, 0)
}

// renderVNodeSized is renderVNode with a capacity hint for the builder.
//
// A page body is tens of kilobytes and the builder starts at nothing, so it
// reaches that size through a dozen doublings, each of which allocates a
// buffer and copies everything written so far into it. On a 37.5 kB
// reference page that cost 162 kB of allocation to produce 37.5 kB of
// output — 4.3x the bytes, all of it copying.
//
// The hint is the length of the body this session rendered LAST time, which
// is the best available predictor: a view's size is stable across the
// interactions of a session, and being wrong only costs the growth that
// would have happened anyway (too small) or one oversized buffer that is
// immediately released (too large). A fixed constant was rejected for the
// second reason — it would make every small page allocate as if it were a
// large one.
//
// hint <= 0 means "no idea", which is what the subtree renders inside the
// diff pass use; those are small and have no session to ask.
func renderVNodeSized(n VNode, handlers map[string]any, hint int) string {
	var sb strings.Builder
	if hint > 0 {
		sb.Grow(hint)
	}
	renderVNodeInto(&sb, n, handlers)
	return sb.String()
}

// renderChildrenHTML serialises a node's children as the innerHTML of a
// subtree-replace patch.
//
// It passes a nil handler table on purpose. Every id inside this subtree
// was registered by the whole-tree render that this diff runs against, so
// there is nothing here to record; the three call sites used to say that
// by handing renderVNode a fresh `map[string]any{}` and dropping it on the
// floor, which allocated a map per patch and read as though the
// registrations were wanted.
func renderChildrenHTML(children []VNode) string {
	var sb strings.Builder
	for _, c := range children {
		renderVNodeInto(&sb, c, nil)
	}
	return sb.String()
}

// renderChildrenHTMLOf serialises parent's children exactly as they sit
// inside parent's own rendering — which is NOT the same as rendering each
// child alone. Under a <select value=v> the option whose value is v carries
// `selected`, and under <style>/<script> a text child is emitted verbatim.
// A subtree-replace patch at a <select> used renderChildrenHTML, lost the
// `selected` marking, and the browser fell back to the first option: the
// select showed a value the model never held.
func renderChildrenHTMLOf(parent *VNode) string {
	var sb strings.Builder
	for i := range parent.Children {
		renderChildInto(&sb, parent, &parent.Children[i], nil)
	}
	return sb.String()
}

// renderChildHTMLOf is renderChildrenHTMLOf for one child.
func renderChildHTMLOf(parent, c *VNode) string {
	var sb strings.Builder
	renderChildInto(&sb, parent, c, nil)
	return sb.String()
}

// renderChildInto renders one child of parent with its parent context.
func renderChildInto(sb *strings.Builder, parent, c *VNode, handlers map[string]any) {
	StackGuard()
	// <script> and <style> bodies are raw text in HTML (CDATA-like):
	// escaping `'` to `&#39;` breaks the JS at parse time. Sky users
	// pass the body as a plain string (`script [] "code here"`), which
	// becomes a text VNode. Emit text children verbatim under these
	// tags; sub-elements still render normally (rare but valid for
	// <style> @import chains). Matches html/template's behaviour for
	// JSStr / CSSText contexts.
	//
	// Raw text cannot hold its own end tag: `</script` / `</style` in the
	// body is written as `<\/script` / `<\/style` (rawTextFor), so a body
	// built from data cannot end the element and start markup.
	// A raw child (`Html.styleNode` writes its CSS as one) gets the same
	// rule: its text can only end the element by mistake or by attack.
	if (parent.Tag == "script" || parent.Tag == "style") && (c.Kind == "text" || c.Kind == "raw") {
		sb.WriteString(rawTextFor(parent.Tag, c.Text))
		return
	}
	// <select> uses child <option selected> to indicate the chosen
	// value. Mark the matching option inline — less invasive than
	// rebuilding the children tree.
	if parent.Tag == "select" && c.Kind == "element" && c.Tag == "option" {
		if sv := parent.Attrs["value"]; sv != "" {
			// Copy the option, flipping `selected` on the matching value.
			// Shallow copy of Attrs so we don't mutate the caller's VNode.
			picked := *c
			picked.Attrs = copyAttrs(c.Attrs)
			if picked.Attrs["value"] == sv {
				picked.Attrs["selected"] = "selected"
			} else {
				delete(picked.Attrs, "selected")
			}
			renderVNodeInto(sb, picked, handlers)
			return
		}
	}
	renderVNodeInto(sb, *c, handlers)
}

func renderVNodeInto(sb *strings.Builder, n VNode, handlers map[string]any) {
	StackGuard()
	if n.Kind == "text" {
		sb.WriteString(html.EscapeString(n.Text))
		return
	}
	if n.Kind == "raw" {
		sb.WriteString(n.Text)
		return
	}
	// Html.doctype wraps children in a pseudo-element; render as
	// <!DOCTYPE html> followed by the children directly.
	if n.Tag == "!doctype-wrapper" {
		sb.WriteString("<!DOCTYPE html>")
		for _, c := range n.Children {
			renderVNodeInto(sb, c, handlers)
		}
		return
	}
	// A VNode built in Go (not through htmlShapeToVNode) meets the same tag
	// check before its name is written.
	if !checkTagName(n.Tag) {
		return
	}
	sb.WriteString("<")
	sb.WriteString(n.Tag)
	// Stamp the element with its sky-id so diff patches can address it.
	if n.SkyID != "" {
		sb.WriteString(` sky-id="`)
		sb.WriteString(html.EscapeString(n.SkyID))
		sb.WriteString(`"`)
	}
	// <textarea> has no `value` attribute in the HTML spec — its
	// displayed value is the TEXT CONTENT between the tags. Emitting
	// `<textarea value="...">` renders empty in every browser, which
	// means any server re-render (full-body fallback or innerHTML
	// patch at an ancestor) wipes the user's text out of the DOM.
	// Strip the value attr here and splice it in as child content
	// further down. A redundant `value="..."` kept on <select>
	// similarly has no effect (selection lives on <option selected>),
	// so strip there too.
	textareaValue := ""
	isTextarea := n.Tag == "textarea"
	if isTextarea || n.Tag == "select" {
		if v, ok := n.Attrs["value"]; ok {
			textareaValue = v
		}
	}
	// Deterministic attribute order — Go map iteration is randomised,
	// so without sorting the same VNode emits attrs in a different
	// order across renders.  That doesn't affect the diff's correctness
	// (diffNodes walks new.Attrs and key-looks-up in old.Attrs, which
	// is order-independent) BUT it does mean:
	//   * Two identical states produce byte-different HTML strings
	//     — golden/snapshot tests can flake, log diffs are noisy.
	//   * Browsers parse innerHTML into DOM in source order; when a
	//     parent's subtree gets replaced via the focus-preserving
	//     splicer, deterministic attr order on the re-parsed nodes
	//     lets future attribute-level patches target stable property
	//     positions (modern browsers don't care, but tooling that
	//     inspects the serialised HTML does).
	//   * Server-side caching (ETag of rendered HTML, Sky.Doc HTML
	//     diffing in CI) collapses to a no-op when the rendered bytes
	//     are stable across runs.
	// Sort by key — alphabetical is fine; the only authority-controlled
	// attrs (value/checked/selected) are still routed via the diff's
	// alignment path, not via render order.
	attrKeys := make([]string, 0, len(n.Attrs))
	for k := range n.Attrs {
		attrKeys = append(attrKeys, k)
	}
	sort.Strings(attrKeys)
	for _, k := range attrKeys {
		if (isTextarea || n.Tag == "select") && k == "value" {
			continue
		}
		sb.WriteString(" ")
		sb.WriteString(k)
		sb.WriteString(`="`)
		sb.WriteString(html.EscapeString(n.Attrs[k]))
		sb.WriteString(`"`)
	}
	// Same determinism for event attributes — also a Go map, also
	// previously emitted in randomised order.
	evKeys := make([]string, 0, len(n.Events))
	for ev := range n.Events {
		evKeys = append(evKeys, ev)
	}
	sort.Strings(evKeys)
	for evIdx, ev := range evKeys {
		msg := n.Events[ev]
		// Sky.Live TEA protocol:
		//   * Every event attribute is `sky-<event>="<MsgName>"` —
		//     MsgName is the Sky-side Msg constructor (e.g. "Increment",
		//     "UpdateEmail"). Derived from the Msg ADT's SkyName field
		//     (or from a Go function name for curried constructors).
		//   * Handler lookup table: <sky-id>.<event> → msg value. This
		//     stays deterministic per model state so re-rendering a view
		//     rebuilds the same table — required for DB-backed stores
		//     that can't serialise the handler map.
		id := n.SkyID + "." + ev
		// A nil map is the caller saying "render the bytes, drop the
		// registrations" — what diffNodes wants when it re-serialises a
		// subtree for a replace patch, since the ids in that subtree were
		// already registered by the whole-tree render this diff follows.
		// It used to say that by passing a throwaway `map[string]any{}`
		// and discarding it, which allocated a map per replace patch and
		// read as though the registrations mattered.
		if handlers != nil {
			handlers[id] = msg
		}
		msgName := liveEventAttrValue(msg)
		// Event names starting with `sky-` are side-channel meta-events
		// (onImage, onFile) — not real DOM events that __skyBindOne
		// would addEventListener on. Render them as `data-sky-ev-<name>`
		// so the file/image driver can pick them up via the standard
		// HTML5 data-attribute convention. Plain DOM events (click,
		// input, change, …) keep the legacy `sky-<eventName>` naming
		// since __skyBindOne queries by that selector.
		//
		// Written out rather than composed through fmt.Sprintf: the format
		// string ran once per event binding on every render, and each run
		// allocated the result plus the []any of its arguments. The bytes
		// emitted are the same; only the route to the builder changed.
		sb.WriteString(" ")
		if strings.HasPrefix(ev, "sky-") {
			sb.WriteString("data-sky-ev-")
		} else {
			sb.WriteString("sky-")
		}
		sb.WriteString(ev)
		sb.WriteString(`="`)
		sb.WriteString(html.EscapeString(msgName))
		sb.WriteString(`"`)
		// ONE data-sky-hid per element. It used to be written once PER
		// EVENT, so an element with two handlers carried the attribute
		// twice; the HTML parser keeps the first, and every event of the
		// element dispatched the first event's handler (onChange+onEnter
		// sent Send on each keystroke). The clients now derive each
		// event's handler id from `sky-id` + "." + event name, which is
		// exactly the key registered above. The attribute stays (first
		// event, sorted) for tools that scrape a handler id from a page.
		if evIdx == 0 {
			sb.WriteString(` data-sky-hid="`)
			sb.WriteString(id)
			sb.WriteString(`"`)
		}
	}
	// SECURITY (defense-in-depth): a <form> with a submit handler is
	// intercepted by the client (live.go's `if (ev.type === "submit")
	// ev.preventDefault()` and, in a Sky.Spa wasm client, the TEA loop). But
	// if that interceptor has NOT run yet — the wasm client's hydration
	// window, or JS disabled — a native submit of a method-less <form>
	// defaults to GET and leaks its fields (e.g. a password) into the URL
	// query string (browser history, access logs, Referer, CDN cache). Emit
	// method="post" so the fallback submit is a POST body, never a URL query.
	// Only for a form that actually has a submit handler; a user-set method
	// (e.g. a GET search form) is left untouched.
	if n.Tag == "form" {
		if _, hasSubmit := n.Events["submit"]; hasSubmit {
			if _, hasMethod := n.Attrs["method"]; !hasMethod {
				sb.WriteString(` method="post"`)
			}
		}
	}
	if isVoidTag(n.Tag) {
		sb.WriteString(" />")
		return
	}
	sb.WriteString(">")
	// Textarea special-case: write the captured value as text content.
	// If the VNode already has text children (user wrote `textarea []
	// [ text "hi" ]`), those take precedence and the attr-derived
	// value is ignored — preserves existing behaviour.
	if isTextarea && textareaValue != "" && len(n.Children) == 0 {
		sb.WriteString(html.EscapeString(textareaValue))
	}
	// <script> and <style> bodies are raw text in HTML (CDATA-like):
	// escaping `'` to `&#39;` breaks the JS at parse time. Sky users
	// pass the body as a plain string (`script [] "code here"`), which
	// becomes a text VNode. Emit text children verbatim under these
	// tags; sub-elements still render normally (rare but valid for
	// <style> @import chains). Matches html/template's behaviour for
	// JSStr / CSSText contexts.
	// An island renders no children: the widget owns them (island_core.go).
	if !isIsland(&n) {
		for i := range n.Children {
			renderChildInto(sb, &n, &n.Children[i], handlers)
		}
	}
	sb.WriteString("</")
	sb.WriteString(n.Tag)
	sb.WriteString(">")
}

func copyAttrs(src map[string]string) map[string]string {
	if src == nil {
		return map[string]string{}
	}
	dst := make(map[string]string, len(src))
	for k, v := range src {
		dst[k] = v
	}
	return dst
}

// msgDisplayName extracts a Sky Msg constructor name from its runtime
// representation.
//
//   - ADT struct values (e.g. Msg{Tag: 1, SkyName: "Increment"}) expose
//     their constructor name via the SkyName field the compiler emits.
//   - Function values are Msg constructors whose name is discoverable
//     via runtime.FuncForPC — we pull the last `_`-segment so
//     `main.Msg_UpdateEmail` → "UpdateEmail".
//   - Anything else falls back to "" so the client knows to treat it
//     as an opaque handler-id only.
func msgDisplayName(msg any) string {
	if msg == nil {
		return ""
	}
	// v0.17 sealed-iface ADT: variant structs have a SkyVariantName()
	// method instead of a SkyName field. Check the SkyVariant interface
	// FIRST so codegen-emitted variants resolve cleanly. Falls through
	// to legacy SkyADT.SkyName + reflect-based FieldByName for rt-side
	// builders and pre-v0.17 codegen.
	if sv, ok := msg.(SkyVariant); ok {
		return sv.SkyVariantName()
	}
	// Legacy SkyADT carries SkyName as a plain field, so a type assertion
	// reads it directly. Without this the value fell through to the
	// reflect.ValueOf + FieldByName("SkyName") path below — a by-name field
	// search, on a function the render loop calls once per event binding
	// and the diff calls twice more. Measured 46 ns -> 3 ns per call on an
	// arm64 workstation. The reflect path stays for struct shapes that are neither
	// (rt-side builders that embed SkyName in a bespoke struct).
	if adt, ok := msg.(SkyADT); ok {
		return adt.SkyName
	}
	rv := reflect.ValueOf(msg)
	if rv.Kind() == reflect.Struct {
		if f := rv.FieldByName("SkyName"); f.IsValid() && f.Kind() == reflect.String {
			return f.String()
		}
	}
	if rv.Kind() == reflect.Func {
		name := runtime.FuncForPC(rv.Pointer()).Name()
		// #532 — reflect.MakeFunc-wrapped closures report
		// "reflect.makeFuncStub" as their PC name. Naively trimming on
		// the last `_` returns "makeFuncStub" and routes it onto the
		// wire as the Msg name; the server's LookupAdtTag then fails
		// silently and `{"patches":[]}` comes back. Returning "" here
		// makes the dispatcher fall back to the per-binding-site
		// handlerId — the canonical robust path for reflect-MakeFunc
		// closures (typical when a Msg constructor is partial-applied
		// onto a form onSubmit). The compiler-side fix is tracked
		// separately; this is the runtime-side defence.
		if strings.HasPrefix(name, "reflect.") {
			return ""
		}
		// An anonymous closure (Go names these `pkg.Outer.funcN`) is an
		// eta-expanded handler (`onSubmit SendMessage` lowered to
		// `func(p){ return Msg_SendMessage(p) }`). Its name is NOT a Msg
		// name, so trimming it (`…SendMessage.func1` → "func1") would route a
		// bogus name onto the wire and LookupAdtTag would fail silently. Fall
		// back to the per-binding-site handlerId — same defence as the
		// reflect.MakeFunc case above (#532).
		if strings.Contains(name, ".func") {
			return ""
		}
		// Trim main.Msg_UpdateEmail → UpdateEmail.
		if idx := strings.LastIndex(name, "_"); idx >= 0 {
			return name[idx+1:]
		}
		if idx := strings.LastIndex(name, "."); idx >= 0 {
			return name[idx+1:]
		}
		return name
	}
	return ""
}

// liveEventAttrValue is the value of an element's `sky-<event>`
// attribute: the Msg constructor name, or "_" when the handler has no
// name (a closure, e.g. an eta-expanded `onSubmit SendMessage`). It is
// never "": a patch attribute value of "" means "remove the attribute",
// so an element GAINING an unnamed handler used to have the attribute
// removed instead of added, and the event was never bound (F7). The
// value is informational; dispatch goes by the handler id.
func liveEventAttrValue(msg any) string {
	if name := msgDisplayName(msg); name != "" {
		return name
	}
	return "_"
}

// isDOMEventName: true when `ev` is a plain lowercase identifier safe
// to embed in `on<name>=`. Rejects hyphens, dots, digits-first, etc.
func isDOMEventName(ev string) bool {
	if ev == "" {
		return false
	}
	for i := 0; i < len(ev); i++ {
		c := ev[i]
		if !(c >= 'a' && c <= 'z') {
			return false
		}
	}
	return true
}

// assignSkyIDs walks a tree and stamps every element (not text/raw) with
// a deterministic structural path id. Each non-root segment is
// `.<index>#<tag>[:<key>]` — the embedded tag means two structurally
// different subtrees never share an id at the same positional depth
// (e.g. a signIn `<input>` and a signUp `<fieldset>` at index 3 get
// different ids), so the diff walker cannot accidentally merge them.
// When an element carries a stable key (explicit `sky-key` attribute,
// or implicit from `name` on form-bearing tags), it's appended so
// keyed list items and named form fields keep identity across reorder.
// See docs/skylive/input-authority-protocol.md §Sky-id grammar.
//
// A KEYED child whose key is unique among its element siblings (same tag +
// key) drops the index: its segment is `.#<tag>:<key>`. Its id therefore
// does not move when a sibling is inserted or removed before it, or when
// the list is reordered — which is what lets the diff match it by key and
// keep its DOM node (and a focused input's focus, caret and IME state). A
// key shared by several siblings (a radio group's common `name`) cannot
// identify one of them, so those keep the index: `.<index>#<tag>:<key>`.
func assignSkyIDs(n *VNode, path string) {
	StackGuard()
	if n.Kind != "element" {
		return
	}
	n.SkyID = path
	if n.Tag == "select" {
		markSelectedOptions(n)
	}
	// Keys are rare; compute them only when a child carries one, and count
	// duplicates only when two or more children are keyed.
	var keys []string
	keyed := 0
	for i := range n.Children {
		c := &n.Children[i]
		if c.Kind != "element" {
			continue
		}
		if k := skyIDKey(c); k != "" {
			if keys == nil {
				keys = make([]string, len(n.Children))
			}
			keys[i] = k
			keyed++
		}
	}
	var seen map[string]int
	if keyed > 1 {
		seen = make(map[string]int, keyed)
		for i, k := range keys {
			if k != "" {
				seen[n.Children[i].Tag+":"+k]++
			}
		}
	}
	for i := range n.Children {
		child := &n.Children[i]
		if child.Kind != "element" {
			// Text/raw children don't get sky-ids; skip the tag lookup but
			// keep their positional index as-is so element siblings get the
			// same index they'd have had under the old scheme.
			continue
		}
		var seg string
		if keys != nil && keys[i] != "" {
			if seen == nil || seen[child.Tag+":"+keys[i]] == 1 {
				seg = path + ".#" + child.Tag + ":" + keys[i]
			} else {
				seg = path + "." + itoa(i) + "#" + child.Tag + ":" + keys[i]
			}
		} else {
			seg = path + "." + itoa(i) + "#" + child.Tag
		}
		assignSkyIDs(child, seg)
	}
}

// markSelectedOptions makes a <select value=v>'s choice part of the TREE:
// the option whose value is v carries `selected`, every other option has
// none. The renderer always marked the option in its HTML output, but the
// VNode did not say so, which left two holes:
//
//   - the diff compared options without the marking, so when the options
//     changed (one inserted before the chosen one, the list re-rendered) no
//     patch moved the selection and the select showed a value the model
//     never held;
//   - the Sky.Spa client builds the DOM from the VNode, reflected `.value`
//     onto the select before its options existed (a no-op), and so painted
//     the first option.
//
// Run from assignSkyIDs, which every render path calls before it diffs or
// builds DOM. The option attribute maps are copied, never written through.
func markSelectedOptions(n *VNode) {
	sv, ok := n.Attrs["value"]
	if !ok || sv == "" {
		return
	}
	for i := range n.Children {
		c := &n.Children[i]
		if c.Kind != "element" || c.Tag != "option" {
			continue
		}
		_, has := c.Attrs["selected"]
		want := c.Attrs["value"] == sv
		if has == want && (!has || c.Attrs["selected"] == "selected") {
			continue
		}
		c.Attrs = copyAttrs(c.Attrs)
		if want {
			c.Attrs["selected"] = "selected"
		} else {
			delete(c.Attrs, "selected")
		}
	}
}

// skyIDIsIndexFree reports whether a child id (under parentID) is
// independent of the child's position — a uniquely-keyed element
// (`.#tag:key`) or an injected <style> (`.~mq` …). The diff matches these
// by id alone; every other child is matched by shape.
func skyIDIsIndexFree(parentID, childID string) bool {
	if len(childID) < len(parentID)+2 || !strings.HasPrefix(childID, parentID) || childID[len(parentID)] != '.' {
		return false
	}
	c := childID[len(parentID)+1]
	return c == '#' || c == '~'
}

// injectMediaQueryStyles walks the tree after assignSkyIDs and rewrites
// every element that carries a `data-sky-mq-q` + `data-sky-mq-rules`
// marker pair (set by `Std.Ui.mediaQuery` / `Ui.breakpoint`, issue
// #376) into a base wrapper with a sky-id-scoped `<style>` child:
//
//	<div sky-id="r.0.2#div" ...>
//	    <style data-sky-mq="r.0.2#div">
//	        @media (max-width: 767px) {
//	            [sky-id="r.0.2#div"] { padding: 8px; flex-direction: column; }
//	        }
//	    </style>
//	    <child ... />
//	</div>
//
// The marker attrs are stripped from the wire output (the runtime
// has fully consumed them); the `<style>` block is scoped per-
// element so multiple `Ui.breakpoint`s on the same page cannot
// cross-contaminate each other's selectors. The browser's CSS
// engine handles reactivity natively — instant, no JS round-trip,
// no re-render needed when the viewport crosses the breakpoint.
//
// Composition: nested `Ui.breakpoint` calls produce nested
// wrappers, each with its own scoped style block.
//
// Pre-condition: assignSkyIDs has already stamped n.SkyID on every
// element. Post-condition: marker attrs removed; style child
// prepended where present.
// mediaQuerySpec and its three siblings are package-level values, built
// once, NOT struct literals rebuilt inside the walk.
//
// They used to be constructed inside the inject* function -- which is also
// the function the walk recursed through, so every element in the tree
// re-allocated a `markerAttrs` slice and a `build` closure, on each of the
// four passes. That, not the children-slice rebuild, was the dominant
// per-element allocation in style injection: 7.0 allocations per element
// against the 0.02 the slice rebuild costs.
//
// None of the four `build` funcs captures anything, so hoisting them is a
// pure lifetime change. The walk is byte-for-byte the same walk.
var mediaQuerySpec = styleMarkerSpec{
	markerAttrs: []string{"data-sky-mq-q", "data-sky-mq-rules"},
	styleAttr:   "data-sky-mq",
	build: func(skyID string, attrs map[string]string) string {
		query := attrs["data-sky-mq-q"]
		rules := attrs["data-sky-mq-rules"]
		if query == "" || rules == "" {
			return ""
		}
		selector := `[sky-id="` + skyID + `"]`
		safeRules := strings.ReplaceAll(rules, "</style", "")
		safeRules = strings.ReplaceAll(safeRules, "</STYLE", "")
		safeQuery := strings.ReplaceAll(query, "</style", "")
		safeQuery = strings.ReplaceAll(safeQuery, "</STYLE", "")
		// The wrapper `Ui.breakpoint` / `Ui.mediaQuery` builds carries Std.Ui's
		// inline base style (`display: flex; flex-direction: column;`), and an
		// inline declaration beats any selector rule. Without `!important` a
		// breakpoint could set only what the wrapper does not set inline, so
		// `Ui.breakpoint Ui.mdAndUp [ Ui.style "display" "none" ] child` never
		// hid the child (v0.27.16). The rule is scoped to one sky-id, so the
		// `!important` reaches nothing else. Same fix as the pseudo-class pass.
		safeRules = markImportant(safeRules)
		return "@media " + safeQuery + " { " + selector +
			" {" + safeRules + " } }"
	},
}

func injectMediaQueryStyles(n *VNode) {
	injectStyleMarker(n, mediaQuerySpec)
}

// injectPseudoClassStyles walks the tree after assignSkyIDs and
// rewrites every element that carries a `data-sky-pc-rules` marker
// (set by `Std.Ui.onPseudo` and its sub-module sugar
// `Background.hoverColor`, `Font.focusColor`, etc. — issue #377)
// into a base wrapper with a sky-id-scoped `<style>` child:
//
//	<button sky-id="r.0.2#button" ...>
//	    <style data-sky-pc="r.0.2#button">
//	        @media (hover: hover) {
//	            [sky-id="r.0.2#button"]:hover { background-color: …; }
//	        }
//	        [sky-id="r.0.2#button"]:focus-visible { border-color: …; }
//	    </style>
//	    <!-- original children -->
//	</button>
//
// Per-pseudo rules are emitted in deterministic order (h, f, v, a,
// d — see `pseudoClassTag` in Std.Ui.sky); `:hover` rules are
// auto-wrapped in `@media (hover: hover)` so they don't fire as
// sticky-hover on touch devices.
//
// The marker attr is stripped from the wire output (the runtime
// has fully consumed it). Composition with
// `injectMediaQueryStyles` is order-independent: nested
// `Ui.breakpoint` wrappers don't see this marker (it lives on the
// inner element, not the wrapper), and pseudo-rules attach to
// their element regardless of which breakpoint wraps it. Since
// pseudo-rules don't open their own `@media` block they nest
// naturally under the breakpoint's `@media` block via CSS
// inheritance.
//
// Pre-condition: assignSkyIDs has already stamped n.SkyID on every
// element. Post-condition: marker attr removed; style child
// prepended where present.
var pseudoClassSpec = styleMarkerSpec{
	markerAttrs: []string{"data-sky-pc-rules"},
	styleAttr:   "data-sky-pc",
	build: func(skyID string, attrs map[string]string) string {
		return buildPseudoClassStyleText(skyID, attrs["data-sky-pc-rules"])
	},
}

func injectPseudoClassStyles(n *VNode) {
	injectStyleMarker(n, pseudoClassSpec)
}

// styleMarkerSpec describes one style-injection pass. All four passes
// (media-query / pseudo-class / transition / animation) share the
// same shape: locate a marker attr on an element with a sky-id, build
// a CSS block scoped to that id, drop the marker, attach a <style>
// element carrying the CSS block.
//
// v0.15.57 #409 — the canonical "attach as first child" path silently
// drops the <style> when the element is a VOID HTML element (<input>,
// <img>, <br>, …) because renderVNode skips children for void tags.
// The shared injector hoists the <style> to a sibling slot in that
// case (handled by the parent's child-loop pass).
type styleMarkerSpec struct {
	// markerAttrs is the list of data-* attrs the pass consumes (all
	// stripped from the wire output after processing, even on
	// no-match — so an empty marker doesn't leak as inert data-*).
	markerAttrs []string
	// styleAttr is the data-* attr stamped on the emitted <style>
	// element (e.g. "data-sky-pc" / "data-sky-mq" / "data-sky-tr" /
	// "data-sky-anim"), keyed to the element's sky-id.
	styleAttr string
	// build builds the CSS body. Returns "" if there's nothing to
	// emit (the marker was empty / malformed).
	build func(skyID string, attrs map[string]string) string
}

// injectStyleMarker applies a single style-injection spec to a VNode
// + its descendants. An element that can hold a <style> gets its own as
// its first child. An element that cannot (see canHoldInjectedStyle) hands
// its style to its parent, which places it directly after the element, or
// hands it further up when the parent cannot hold one either (an <option>
// inside a <select>). The root has no parent: a root that cannot hold its
// style drops it.
func injectStyleMarker(n *VNode, spec styleMarkerSpec) {
	_ = injectStyleMarkerEscaping(n, spec)
}

// canHoldInjectedStyle reports whether an injected <style> may be a child
// of an element with this tag without changing what the element shows.
// Void elements render no children (#409). A <textarea> or <title> shows
// its children as its text, so a <style> child became the textarea's
// value (#326). <select>, <option>, <optgroup> and <datalist> hold only
// options: the HTML parser drops a <style> there. A <script>, <style>,
// <iframe> or <noscript> child is text, and a <template> child is inert.
func canHoldInjectedStyle(tag string) bool {
	if isVoidTag(tag) {
		return false
	}
	switch tag {
	case "textarea", "title", "select", "option", "optgroup", "datalist",
		"script", "style", "iframe", "noscript", "template":
		return false
	}
	return true
}

// injectStyleMarkerEscaping runs the pass over n and returns the styles n
// could not hold, in document order, for the parent to place after n.
func injectStyleMarkerEscaping(n *VNode, spec styleMarkerSpec) []VNode {
	StackGuard()
	if n.Kind != "element" {
		return nil
	}
	hosts := canHoldInjectedStyle(n.Tag)
	own := buildMarkerStyle(n, spec)
	var escaped []VNode
	if own != nil && !hosts {
		escaped = append(escaped, *own)
	}
	n.Children, escaped = placeChildStyles(n.Children, spec, hosts, escaped)
	if own != nil && hosts {
		n.Children = append([]VNode{*own}, n.Children...)
	}
	return escaped
}

// buildMarkerStyle builds the <style> for n's marker(s) and strips the
// marker(s) from n. It returns nil when n has no sky-id (no scope), no
// marker, or a marker that builds no CSS. The markers are stripped in every
// case, so an empty marker does not leak as an inert data-* attribute.
func buildMarkerStyle(n *VNode, spec styleMarkerSpec) *VNode {
	StackGuard()
	hasAny := false
	for _, ma := range spec.markerAttrs {
		if v, ok := n.Attrs[ma]; ok && v != "" {
			hasAny = true
			break
		}
	}
	if !hasAny || n.SkyID == "" {
		for _, ma := range spec.markerAttrs {
			delete(n.Attrs, ma)
		}
		return nil
	}
	styleText := spec.build(n.SkyID, n.Attrs)
	for _, ma := range spec.markerAttrs {
		delete(n.Attrs, ma)
	}
	if styleText == "" {
		return nil
	}
	return &VNode{
		Kind: "element",
		Tag:  "style",
		Attrs: map[string]string{
			spec.styleAttr: n.SkyID,
		},
		Children: []VNode{{Kind: "raw", Text: styleText}},
		SkyID:    injectedStyleID(n.SkyID, spec),
	}
}

// injectedStyleID is the sky-id of the <style> a pass injects for the
// element `owner`: `<owner>.~<pass>` (`.~mq`, `.~pc`, `.~tr`, `.~anim`).
// The style needs an id of its own so the diff can address it: without
// one, a CSS change (a hover colour that follows the model) was never
// patched, and a moved owner left its old <style> behind. The `~` segment
// cannot collide with a child segment (`.<index>#` / `.#`), and it is
// index-free, so the style keeps its id whenever its owner does.
func injectedStyleID(owner string, spec styleMarkerSpec) string {
	return owner + ".~" + strings.TrimPrefix(spec.styleAttr, "data-sky-")
}

// placeChildStyles recurses into each child and places the styles a child
// could not hold directly after that child. When the parent itself cannot
// hold a style (hosts is false), they join the parent's escaped list
// instead. See #409 (void elements) and #326 (textarea, select).
//
// It rebuilds the slice ONLY when a style is placed. Copying every child for
// every element, on each of the four injection passes, was 17% of what a
// session retains (`docs/perf/skylive-interaction-cost.md`, "The
// attribution"), and a placement is rare: it needs a child that cannot hold
// its style. The recursive call mutates through the pointer either way, so
// when nothing is placed the input slice already holds the result.
func placeChildStyles(children []VNode, spec styleMarkerSpec, hosts bool, escaped []VNode) ([]VNode, []VNode) {
	StackGuard()
	var out []VNode // nil until the first placement forces a rebuild
	for i := range children {
		child := &children[i]
		esc := injectStyleMarkerEscaping(child, spec)
		if len(esc) == 0 || !hosts {
			escaped = append(escaped, esc...)
			if out != nil {
				out = append(out, *child)
			}
			continue
		}
		if out == nil {
			out = make([]VNode, 0, len(children)+len(esc))
			out = append(out, children[:i+1]...)
		} else {
			out = append(out, *child)
		}
		out = append(out, esc...)
	}
	if out == nil {
		return children, escaped
	}
	return out, escaped
}

// buildPseudoClassStyleText parses the `data-sky-pc-rules` marker
// string and produces a CSS block scoped to the given sky-id.
//
// Marker grammar (mirror of `encodePseudoRules` in Std.Ui.sky):
//
//	rules    = entry ("||" entry)*
//	entry    = tag "|" css
//	tag      = "h" | "f" | "v" | "a" | "d"
//	css      = arbitrary CSS property string
//
// Unknown tags are skipped (forward-compat: a future Sky compiler
// can emit new pseudo-class tags without breaking older
// runtimes). `</style` sequences in the css portion are stripped
// defensively — they'd otherwise terminate the <style> element
// prematurely.
func buildPseudoClassStyleText(skyID, encoded string) string {
	if encoded == "" {
		return ""
	}
	selector := `[sky-id="` + skyID + `"]`
	var sb strings.Builder
	for _, entry := range strings.Split(encoded, "||") {
		sep := strings.IndexByte(entry, '|')
		if sep < 0 {
			continue
		}
		tag := entry[:sep]
		css := entry[sep+1:]
		if css == "" {
			continue
		}
		pseudo, hoverGated, knownTag := pseudoSelectorForTag(tag)
		if !knownTag {
			continue
		}
		safeCSS := strings.ReplaceAll(css, "</style", "")
		safeCSS = strings.ReplaceAll(safeCSS, "</STYLE", "")
		// Std.Ui sets an element's BASE styles as an inline `style=""`
		// attribute (specificity 1,0,0,0 — the maximum). A pseudo-class rule
		// selects via `[sky-id="…"]:hover`, which loses to inline every time —
		// so a `:hover` / `:active` colour would emit but never apply. Mark each
		// declaration `!important` so it overrides the inline base (the standard
		// elm-ui-style inline-first fix).
		safeCSS = markImportant(safeCSS)
		// One rule per pseudo. `:hover` wrapped in `@media (hover:
		// hover)` to suppress sticky-hover on touch devices.
		if hoverGated {
			sb.WriteString("@media (hover: hover) { ")
			sb.WriteString(selector)
			sb.WriteString(pseudo)
			sb.WriteString(" { ")
			sb.WriteString(safeCSS)
			sb.WriteString(" } } ")
		} else {
			sb.WriteString(selector)
			sb.WriteString(pseudo)
			sb.WriteString(" { ")
			sb.WriteString(safeCSS)
			sb.WriteString(" } ")
		}
	}
	return strings.TrimSpace(sb.String())
}

// markImportant appends `!important` to every declaration in a CSS property
// string, so a pseudo-class rule (`[sky-id]:hover { … }`) overrides the
// element's inline base `style=""` (which otherwise wins by specificity).
// Declarations are `;`-separated; rgba()/hsl() values contain no `;`, so a
// naive split is safe. Idempotent — a declaration already carrying `!important`
// is left as-is.
func markImportant(css string) string {
	var b strings.Builder
	for _, decl := range splitDeclarations(css) {
		t := strings.TrimSpace(decl)
		if t == "" {
			continue
		}
		b.WriteByte(' ')
		b.WriteString(t)
		if !strings.HasSuffix(strings.ToLower(strings.ReplaceAll(t, " ", "")), "!important") {
			b.WriteString(" !important")
		}
		b.WriteByte(';')
	}
	return b.String()
}

// splitDeclarations splits a CSS declaration list at the `;` that END a
// declaration, not at one inside a quoted string or a parenthesised value
// (`url("data:image/svg+xml;utf8,…")`), so `markImportant` never cuts a value
// in two and appends `!important` to its middle.
func splitDeclarations(css string) []string {
	var out []string
	depth := 0
	var quote byte
	start := 0
	for i := 0; i < len(css); i++ {
		c := css[i]
		switch {
		case quote != 0:
			if c == '\\' {
				i++
			} else if c == quote {
				quote = 0
			}
		case c == '"' || c == '\'':
			quote = c
		case c == '(':
			depth++
		case c == ')':
			if depth > 0 {
				depth--
			}
		case c == ';' && depth == 0:
			out = append(out, css[start:i])
			start = i + 1
		}
	}
	return append(out, css[start:])
}

// pseudoSelectorForTag maps a wire-format pseudo-class tag (single
// letter) to its CSS pseudo-class selector + whether `:hover`-style
// `@media (hover: hover)` gating applies. Keep in lock-step with
// `pseudoClassTag` / `pseudoClassSelector` in Std.Ui.sky.
func pseudoSelectorForTag(tag string) (selector string, hoverGated bool, known bool) {
	switch tag {
	case "h":
		return ":hover", true, true
	case "f":
		return ":focus", false, true
	case "v":
		return ":focus-visible", false, true
	case "a":
		return ":active", false, true
	case "d":
		return ":disabled", false, true
	}
	return "", false, false
}

// applyStyleInjections runs every Std.Ui style-marker rewriter on
// the rendered tree in a fixed order:
//  1. injectMediaQueryStyles — `@media`-scoped CSS (issue #376)
//  2. injectPseudoClassStyles — `:hover`/`:focus` etc. (issue #377)
//  3. injectTransitionStyles — CSS `transition` shorthand (issue #378)
//  4. injectAnimationStyles  — CSS `@keyframes` + `animation` shorthand (issue #378)
//
// Single funnel so future style-injection passes (container
// queries, …) add ONE call site here instead of hunting down every
// render hook. All passes are idempotent on already-processed
// elements (they strip their marker attrs on first run) so
// re-invoking is safe.
//
// Pre-condition: assignSkyIDs has already stamped n.SkyID.
// liveBaseCSS is the base reset the server splices into <head> (live.go) AND the
// Sky.Spa wasm client injects at boot (live_wasm.go) — one shared source, so the
// client renders with the SAME box-sizing / flex-fill root / form resets as the
// server. Shared (no build tag) precisely so both the //go:build !js server and
// the //go:build js client can reference it. The root rule targets BOTH mounts:
// `#sky-root` (Sky.Live / Sky.Webview) and `#app` (Sky.Spa) — otherwise a
// `Ui.height Ui.fill` root has no resolvable parent height and collapses to
// content height (issue #63).
//
// It has two parts (issue #328):
//
//   - The VISUAL reset (margins, heading sizes, button chrome, link colour, the
//     default font) sits in the cascade layer `sky-reset`. Every page writes
//     this style FIRST in <head> (liveBaseStyleTag), so `sky-reset` is the
//     first layer the browser sees and therefore the LOWEST-priority layer. Any
//     app CSS — unlayered, or in the app's own layers, from a <link>, the head
//     config or the view — wins over it, whatever its order or specificity. An
//     external design system that uses `@layer` can style plain `h2` / `button`
//     / `p` without fighting Sky.
//   - The default font and line-height are set on `html`, not `body`, so a
//     design that sets its typography on `html` reaches the whole page by
//     inheritance. An explicit `body` declaration, even in a low layer, would
//     stop that inheritance.
//   - The RUNTIME rules stay outside the layer: the flex column on `body` and
//     the `#sky-root` / `#app` mount (what makes `Ui.height Ui.fill` resolve),
//     and the Sky.Spa hydration overlay. They are layout and behaviour, not
//     style, and an app layer must not silently remove them.
const liveBaseCSS = `@layer sky-reset{` +
	`*,*::before,*::after{box-sizing:border-box}` +
	`html,body{margin:0;padding:0}` +
	`html{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif;line-height:1.4}` +
	`h1,h2,h3,h4,h5,h6,p,ul,ol,li,figure,blockquote,pre,dl,dd{margin:0;padding:0;font-weight:inherit;font-size:inherit}` +
	`button,input,select,textarea{font:inherit;color:inherit}` +
	`button{background:none;border:0;padding:0;cursor:pointer;text-align:inherit}` +
	`a{color:inherit;text-decoration:none}` +
	`img,video,canvas,svg{display:block;max-width:100%}` +
	`}` +
	`html,body{min-height:100%}` +
	`body{min-height:100vh;display:flex;flex-direction:column}` +
	`#sky-root,#app{display:flex;flex-direction:column;flex:1 0 auto;min-height:0}` +
	// Sky.Spa hydration affordance. A wasm client attaches its click handlers
	// only after it boots + hydrates; on the heavy web target that download is
	// not instant, so a click on the server-rendered DOM before boot is silently
	// dead ("unresponsive until a few tries"). While `<html data-sky-hydrating>`
	// is set (first paint, both the SSR page and the static shell; the client
	// clears it after the first render — spaClearHydratingMarker in live_wasm.go)
	// show a progress cursor + a thin indeterminate top bar, so the not-yet-
	// interactive state is VISIBLE rather than a click vanishing with no feedback.
	`html[data-sky-hydrating]{cursor:progress}` +
	// A thin indeterminate top bar (the progress cue).
	`html[data-sky-hydrating]::before{content:"";position:fixed;top:0;left:-35%;width:35%;height:3px;z-index:2147483647;background:currentColor;opacity:.55;animation:sky-spa-hydrating 1.1s ease-in-out infinite;pointer-events:none}` +
	// A full-viewport overlay that INTERCEPTS pointer events until the client
	// hydrates, so a click on the not-yet-live server-rendered controls is caught
	// here (and shows "Loading…") instead of silently doing nothing — the user is
	// told to wait rather than click into dead buttons. A neutral 15%-grey veil
	// reads on both light and dark themes; `pointer-events:auto` does the blocking.
	// Cleared with the marker after hydration (spaClearHydratingMarker), and by a
	// safety timeout in the boot shell so a failed wasm load never locks the page.
	`html[data-sky-hydrating]::after{content:"Loading\2026";position:fixed;inset:0;z-index:2147483646;display:grid;place-items:center;background:rgba(127,127,127,.15);color:currentColor;font:600 15px/1 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;letter-spacing:.02em;cursor:progress;pointer-events:auto;-webkit-backdrop-filter:blur(1px);backdrop-filter:blur(1px)}` +
	`@keyframes sky-spa-hydrating{0%{left:-35%}100%{left:100%}}`

// liveBaseResetID names the base-reset <style>. The Sky.Spa client looks for it
// so a server-rendered page that already carries the reset is not given a
// second copy at boot.
const liveBaseResetID = "sky-base-reset"

// liveBaseStyleTag is the <style> element carrying liveBaseCSS. Every page
// shell writes it as the FIRST stylesheet in <head>, before any app head
// content, so the `sky-reset` layer is declared first and ranks lowest
// (issue #328).
const liveBaseStyleTag = `<style id="` + liveBaseResetID + `">` + liveBaseCSS + `</style>`

func applyStyleInjections(n *VNode) {
	StackGuard()
	applyRadioGroupNames(n, "")
	present := scanStyleMarkers(n)
	if present == 0 {
		return
	}
	for _, p := range styleMarkerPasses {
		if present&p.bit != 0 {
			p.run(n)
		}
	}
}

// The four passes each walked the WHOLE tree, unconditionally, on every
// render. A page using no `Ui.hover` and no `Ui.transition` — most pages,
// and every page for at least three of the four passes — paid four full
// traversals to find nothing and delete nothing.
//
// scanStyleMarkers replaces that with one traversal reporting which passes
// have work. It reads KEY PRESENCE, not value: a marker attr present with
// an EMPTY value still needs its pass to run, because stripping empty
// markers so they cannot leak into the wire output is part of what the
// pass does (`buildMarkerStyle` deletes them on the no-match path
// too). Skipping a pass whose key appears on no element is exactly
// equivalent, because every effect a pass has is keyed on that attr.
//
// The marker sets are disjoint from the `styleAttr` names the passes stamp
// on the <style> elements they emit (`data-sky-mq` vs `data-sky-mq-q` /
// `data-sky-mq-rules`), so no pass can see a marker another pass created
// and running one cannot invalidate the scan.
type styleMarkerPass struct {
	bit  int
	spec *styleMarkerSpec
	run  func(*VNode)
}

// The order here IS the documented pass order above; the scan does not
// reorder anything, it only drops passes with nothing to do.
var styleMarkerPasses = []styleMarkerPass{
	{markerMediaQuery, &mediaQuerySpec, injectMediaQueryStyles},
	{markerPseudoClass, &pseudoClassSpec, injectPseudoClassStyles},
	{markerTransition, &transitionSpec, injectTransitionStyles},
	{markerAnimation, &animationSpec, injectAnimationStyles},
}

const (
	markerMediaQuery = 1 << iota
	markerPseudoClass
	markerTransition
	markerAnimation
)

// styleMarkerBits is DERIVED from the specs rather than restating their
// marker names. A second hand-written copy of the attr list is exactly how
// a pass gets silently skipped later: someone adds a marker attr to a spec,
// the scan does not know it, and the pass stops running for the trees that
// need it — with no test failing, because the pass still works whenever
// some OTHER marker of the same spec is also present.
var styleMarkerBits = func() map[string]int {
	m := make(map[string]int, 8)
	for _, p := range styleMarkerPasses {
		for _, a := range p.spec.markerAttrs {
			m[a] |= p.bit
		}
	}
	return m
}()

func scanStyleMarkers(n *VNode) int {
	found := 0
	scanStyleMarkersInto(n, &found)
	return found
}

func scanStyleMarkersInto(n *VNode, found *int) {
	StackGuard()
	if n.Kind == "element" {
		for k := range n.Attrs {
			// Every marker starts with this prefix and almost no ordinary
			// attribute does, so one prefix test rejects `class`, `id`,
			// `href`, … before the map is touched at all.
			if !strings.HasPrefix(k, "data-sky-") {
				continue
			}
			*found |= styleMarkerBits[k]
		}
	}
	for i := range n.Children {
		scanStyleMarkersInto(&n.Children[i], found)
	}
}

// injectTransitionStyles walks the tree after assignSkyIDs and
// rewrites every element that carries a `data-sky-tr-rules` marker
// (set by `Transition.attribute` / `Ui.transitionRaw`, issue #378)
// into a base wrapper with a sky-id-scoped `<style>` child:
//
//	<button sky-id="r.0#button" ...>
//	    <style data-sky-tr="r.0#button">
//	        @media (prefers-reduced-motion: no-preference) {
//	            [sky-id="r.0#button"] {
//	                transition: background-color 200ms ease-out;
//	            }
//	        }
//	    </style>
//	    <!-- original children -->
//	</button>
//
// `data-sky-tr-respect="0"` opts OUT of the `prefers-reduced-motion`
// gate — the rule is emitted unwrapped. Default is "1" (respect).
//
// The marker attrs are stripped from the wire output (the runtime
// has fully consumed them). Composes with `injectMediaQueryStyles`
// + `injectPseudoClassStyles` naturally: the transition CSS lives
// on the BASE selector while pseudo-class rules target the same
// selector with `:hover` / `:focus-visible` suffixes — the browser
// animates the change between the base and pseudo state without
// further coordination.
//
// Pre-condition: assignSkyIDs has already stamped n.SkyID.
var transitionSpec = styleMarkerSpec{
	markerAttrs: []string{"data-sky-tr-rules", "data-sky-tr-respect"},
	styleAttr:   "data-sky-tr",
	build: func(skyID string, attrs map[string]string) string {
		rules := attrs["data-sky-tr-rules"]
		respectRaw := attrs["data-sky-tr-respect"]
		if rules == "" {
			return ""
		}
		respect := respectRaw != "0"
		safeRules := strings.ReplaceAll(rules, "</style", "")
		safeRules = strings.ReplaceAll(safeRules, "</STYLE", "")
		selector := `[sky-id="` + skyID + `"]`
		if respect {
			return "@media (prefers-reduced-motion: no-preference) { " +
				selector + " { transition: " + safeRules + "; } }"
		}
		return selector + " { transition: " + safeRules + "; }"
	},
}

func injectTransitionStyles(n *VNode) {
	injectStyleMarker(n, transitionSpec)
}

// injectAnimationStyles walks the tree after assignSkyIDs and
// rewrites every element that carries a `data-sky-anim-rules`
// marker (set by `Animation.attribute` / `Ui.animateRaw`, issue
// #378) into a base wrapper with a sky-id-scoped `<style>` child:
//
//	<div sky-id="r.0#div" ...>
//	    <style data-sky-anim="r.0#div">
//	        @keyframes fadeIn__r_0_div { 0% { ... } 100% { ... } }
//	        @media (prefers-reduced-motion: no-preference) {
//	            [sky-id="r.0#div"] {
//	                animation: fadeIn__r_0_div 300ms ease-out 0ms 1 forwards;
//	            }
//	        }
//	    </style>
//	    <!-- original children -->
//	</div>
//
// Wire format (mirror of `encodeAnimations` in Std.Ui.sky):
//
//	rules = entry ("@@" entry)*
//	entry = name "||" shorthandTail "||" keyframesBody "||" respect
//
// `respect` is "1" (default) / "0" (opt out of reduced-motion gate).
//
// The @keyframes name is auto-suffixed with a sky-id-derived
// disambiguator so two elements naming their animation `"fadeIn"`
// with DIFFERENT keyframes don't collide globally. The sky-id is
// already structurally unique within a page; we strip the
// non-CSS-ident chars to produce a safe @keyframes name suffix.
var animationSpec = styleMarkerSpec{
	markerAttrs: []string{"data-sky-anim-rules"},
	styleAttr:   "data-sky-anim",
	build: func(skyID string, attrs map[string]string) string {
		return buildAnimationStyleText(skyID, attrs["data-sky-anim-rules"])
	},
}

func injectAnimationStyles(n *VNode) {
	injectStyleMarker(n, animationSpec)
}

// skyIDToCSSIdent rewrites a sky-id (`r.0.2#div`) into a CSS-safe
// identifier suffix (`r_0_2_div`) for use in @keyframes names.
// Replaces `.` and `#` (the sky-id structural separators) with `_`;
// drops anything else outside [A-Za-z0-9_-] defensively.
func skyIDToCSSIdent(s string) string {
	var sb strings.Builder
	for i := 0; i < len(s); i++ {
		c := s[i]
		switch {
		case (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
			(c >= '0' && c <= '9') || c == '_' || c == '-':
			sb.WriteByte(c)
		case c == '.' || c == '#':
			sb.WriteByte('_')
		default:
			// Drop unknown chars — keeps the result safe to splice
			// into @keyframes <name> and into a CSS animation
			// shorthand.
		}
	}
	return sb.String()
}

// buildAnimationStyleText parses the `data-sky-anim-rules` marker
// and produces a CSS block scoped to the given sky-id. Emits ONE
// @keyframes block per animation entry + ONE animation rule
// applying them all to the element (CSS `animation: a, b, c`
// shorthand). The reduced-motion gate wraps the animation rule
// (NOT the @keyframes — those are inert definitions).
//
// Per-entry `respect` flags are honoured: if ANY entry opts out,
// the entire animation rule is split into a gated portion + an
// always-on portion. Most elements have a single animation so this
// rare case is handled correctly without complicating the common
// path.
func buildAnimationStyleText(skyID, encoded string) string {
	if encoded == "" {
		return ""
	}
	ident := skyIDToCSSIdent(skyID)
	selector := `[sky-id="` + skyID + `"]`
	var keyframesPart strings.Builder
	var gatedAnimRefs []string
	var ungatedAnimRefs []string

	for _, entry := range strings.Split(encoded, "@@") {
		parts := strings.SplitN(entry, "||", 4)
		if len(parts) < 4 {
			continue
		}
		name := parts[0]
		tail := parts[1]
		body := parts[2]
		respectRaw := parts[3]
		if name == "" || body == "" {
			continue
		}
		// Defensive `</style>` strip.
		safeBody := strings.ReplaceAll(body, "</style", "")
		safeBody = strings.ReplaceAll(safeBody, "</STYLE", "")
		safeTail := strings.ReplaceAll(tail, "</style", "")
		safeTail = strings.ReplaceAll(safeTail, "</STYLE", "")
		// Strip any chars from the user-supplied name that would
		// break a CSS @keyframes ident. Keep letters/digits/_/-.
		safeName := sanitiseAnimationName(name)
		if safeName == "" {
			continue
		}
		effective := safeName + "__" + ident
		keyframesPart.WriteString("@keyframes ")
		keyframesPart.WriteString(effective)
		keyframesPart.WriteString(" { ")
		keyframesPart.WriteString(safeBody)
		keyframesPart.WriteString(" } ")
		ref := effective + " " + safeTail
		if respectRaw == "0" {
			ungatedAnimRefs = append(ungatedAnimRefs, ref)
		} else {
			gatedAnimRefs = append(gatedAnimRefs, ref)
		}
	}

	if keyframesPart.Len() == 0 {
		return ""
	}
	var sb strings.Builder
	sb.WriteString(keyframesPart.String())
	if len(gatedAnimRefs) > 0 {
		sb.WriteString("@media (prefers-reduced-motion: no-preference) { ")
		sb.WriteString(selector)
		sb.WriteString(" { animation: ")
		sb.WriteString(strings.Join(gatedAnimRefs, ", "))
		sb.WriteString("; } } ")
	}
	if len(ungatedAnimRefs) > 0 {
		sb.WriteString(selector)
		sb.WriteString(" { animation: ")
		sb.WriteString(strings.Join(ungatedAnimRefs, ", "))
		sb.WriteString("; } ")
	}
	return strings.TrimSpace(sb.String())
}

// sanitiseAnimationName strips chars that would break a CSS
// @keyframes ident. CSS allows [a-zA-Z0-9_-]+ (Unicode escapes are
// supported in spec but rare; keep ASCII for simplicity); a leading
// digit is illegal so we prefix with an underscore in that case.
func sanitiseAnimationName(s string) string {
	if s == "" {
		return ""
	}
	var sb strings.Builder
	for i := 0; i < len(s); i++ {
		c := s[i]
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
			(c >= '0' && c <= '9') || c == '_' || c == '-' {
			sb.WriteByte(c)
		} else {
			sb.WriteByte('_')
		}
	}
	out := sb.String()
	if out == "" {
		return ""
	}
	first := out[0]
	if first >= '0' && first <= '9' {
		return "_" + out
	}
	return out
}

// skyIDKey returns a stable disambiguator for `n`, or "" if none applies.
// Priority: explicit `sky-key` attribute (set by `Html.keyed`) first,
// then `name` on form-bearing tags. Any matched value is sanitised to
// `[A-Za-z0-9_-]+` so it can't corrupt the sky-id grammar.
func skyIDKey(n *VNode) string {
	if k, ok := n.Attrs["sky-key"]; ok && k != "" {
		return sanitiseSkyIDKey(k)
	}
	switch n.Tag {
	case "input", "textarea", "select", "form", "button", "fieldset":
		if k, ok := n.Attrs["name"]; ok && k != "" {
			return sanitiseSkyIDKey(k)
		}
	}
	return ""
}

// sanitiseSkyIDKey replaces anything outside `[A-Za-z0-9_-]` with `_`.
// Prevents the key from breaking sky-id parsing, CSS selector escaping,
// or HTML attribute quoting.
func sanitiseSkyIDKey(s string) string {
	var b strings.Builder
	b.Grow(len(s))
	for _, r := range s {
		switch {
		case r >= 'a' && r <= 'z',
			r >= 'A' && r <= 'Z',
			r >= '0' && r <= '9',
			r == '-', r == '_':
			b.WriteRune(r)
		default:
			b.WriteByte('_')
		}
	}
	return b.String()
}

func itoa(n int) string {
	if n == 0 {
		return "0"
	}
	neg := false
	if n < 0 {
		neg = true
		n = -n
	}
	var buf [20]byte
	i := len(buf)
	for n > 0 {
		i--
		buf[i] = byte('0' + n%10)
		n /= 10
	}
	if neg {
		i--
		buf[i] = '-'
	}
	return string(buf[i:])
}

// VNode equality — compare without recursing on SkyID (since that's
// assigned per render). Two nodes are attribute-equal if their tag,
// attributes, and events match; children are compared structurally.
func vnodeEqualShallow(a, b *VNode) bool {
	if a.Kind != b.Kind || a.Tag != b.Tag || a.Text != b.Text {
		return false
	}
	if len(a.Attrs) != len(b.Attrs) {
		return false
	}
	for k, v := range a.Attrs {
		if b.Attrs[k] != v {
			return false
		}
	}
	return true
}

// Patch describes one DOM mutation the client will apply.
//
// Operations, applied in this order when several are set:
//
//   - Replace: replace the target element ITSELF (outerHTML). Emitted when
//     the root changes tag — every other tag change is handled at the
//     parent by Kids / HTML, and an innerHTML write at the old root nested
//     the new root inside it — and, at any depth, for a form that became
//     another form (sameForm) and a widget island whose identity changed
//     (island_core.go).
//   - Text: the target's only child becomes this text.
//   - HTML: the target's children become this markup.
//   - Kids: reconcile the target's children in place (see KidOp).
//   - Attrs: set (or, for "", remove) attributes.
//   - Remove: remove the target.
type Patch struct {
	ID      string            `json:"id"` // target element's sky-id
	Text    *string           `json:"text,omitempty"`
	HTML    *string           `json:"html,omitempty"`
	Kids    []KidOp           `json:"kids,omitempty"`
	Replace *string           `json:"replace,omitempty"`
	Attrs   map[string]string `json:"attrs,omitempty"` // value "" => remove
	Remove  bool              `json:"remove,omitempty"`
}

// KidOp is one slot of a children-reconcile patch. Kids lists the target's
// NEW children in order, one KidOp per new child:
//
//   - Keep: the existing child element with this sky-id moves (if needed) to
//     this slot, as the SAME DOM node — so a focused input keeps its focus,
//     caret, IME composition and uncommitted value. When ID is set and differs
//     from Keep, the kept node was renamed: every sky-id in its subtree that
//     equals Keep or starts with Keep+"." is rewritten to start with ID (and
//     data-sky-hid likewise). Later patches in the same batch address the
//     node by its new id.
//   - HTML: a new node (or text) for this slot, as markup.
//
// Every existing child that no KidOp keeps is removed. Kept nodes appear in
// DOM order unless the list was reordered, so the applier inserts new nodes
// around them and moves a kept node only for a real reorder.
type KidOp struct {
	Keep string  `json:"keep,omitempty"`
	ID   string  `json:"id,omitempty"`
	HTML *string `json:"html,omitempty"`
}

// inputStateEntry carries the client's current idea of a dirty input.
// Sent inside eventRequest.InputState so the server can reconcile the
// rendered tree against the actual DOM before diffing. See
// docs/skylive/input-authority-protocol.md §Wire format.
type inputStateEntry struct {
	Value string `json:"value"`
	Seq   int64  `json:"seq"`
}

// batchedEvent is one entry inside eventRequest.Batch (set by
// navigator.sendBeacon on tab unload). Shape mirrors the top-level
// single-event fields minus SessionID / InputState, both of which
// live on the outer envelope so the server ingests them once before
// processing the batch.
type batchedEvent struct {
	Seq       int64             `json:"seq,omitempty"`
	Msg       string            `json:"msg"`
	Args      []json.RawMessage `json:"args"`
	HandlerID string            `json:"handlerId,omitempty"`
	Value     string            `json:"value,omitempty"`
	// View — content id of the render the entry's handler id belongs to
	// (captured when the keystroke happened). See live_view_version.go.
	View string `json:"view,omitempty"`
	// currentCookie — set by handleEvent, never from JSON: the request was
	// bound by the session's current cookie (resolveHandlerFor).
	currentCookie bool
	// req — the request the batch came in, for liveApp.userMsgHook.
	req *http.Request
}

// diffTrees: produce patches to transform `old` into `new_`. If either
// tree is missing (first render) the caller should fall back to a full
// innerHTML replace — diffTrees returns a single patch with the full
// new HTML.
//
// clientState is an optional per-sky-id map of "what the DOM actually
// shows right now" reported by the client in its last inputState
// snapshot. When present and a new_ element is a form field (input /
// textarea / select) whose value/checked/selected matches the client-
// reported value, we skip emitting the attr patch — the server
// re-deriving the user's own typing and shipping it back to them
// would otherwise race against ongoing keystrokes. See
// docs/skylive/input-authority-protocol.md §I5.
func diffTrees(old, new_ *VNode, clientState map[string]string) []Patch {
	var out []Patch
	diffNodes(old, new_, clientState, &out)
	return out
}

func diffNodes(old, new_ *VNode, clientState map[string]string, out *[]Patch) {
	StackGuard()
	if old == nil || new_ == nil {
		return
	}
	// Tag / kind change → replace the element itself. diffChildren never
	// pairs children of different tags, so this is reached only for the ROOT
	// pair. It used to emit an HTML (innerHTML) patch carrying the whole new
	// element, which every applier wrote INSIDE the old root: the old tag
	// survived with the new root nested in it (and the Spa applier rebuilt
	// only the children). A <form> that became a different form (sameForm)
	// is replaced too, at any depth, so no field value carries over.
	// An island whose identity (name + id) changed, or an element that
	// became or stopped being an island, is replaced too, so the client
	// destroys the old widget and mounts the new one (island_core.go).
	island := islandIdentity(new_)
	if old.Tag != new_.Tag || old.Kind != new_.Kind || !sameForm(old, new_) ||
		islandIdentity(old) != island {
		html := renderVNode(*new_, nil)
		*out = append(*out, Patch{ID: old.SkyID, Replace: &html})
		return
	}
	// Attrs diff — with client-value alignment for form fields so the
	// diff can't emit a value attr that reverts the user's typing.
	var attrChanges map[string]string
	inputTag := isFormInputTag(new_.Tag)
	clientVal, hasClient := "", false
	if inputTag && clientState != nil && new_.SkyID != "" {
		clientVal, hasClient = clientState[new_.SkyID]
	}
	for k, nv := range new_.Attrs {
		if ov, ok := old.Attrs[k]; !ok || ov != nv {
			if hasClient && isAuthorityControlledAttr(k) && nv == clientVal {
				// Server's intended value matches what the DOM actually
				// shows — no patch needed. Any keystrokes in flight stay
				// unclobbered; the client already has this value.
				continue
			}
			if attrChanges == nil {
				attrChanges = map[string]string{}
			}
			attrChanges[k] = nv
		}
	}
	for k := range old.Attrs {
		if _, ok := new_.Attrs[k]; !ok {
			if attrChanges == nil {
				attrChanges = map[string]string{}
			}
			attrChanges[k] = ""
		}
	}
	// Events diff — VNode.Events stores DOM event handlers separately
	// from Attrs, but renderVNode emits them as `sky-<event>` /
	// `data-sky-ev-<event>` attributes plus a `data-sky-hid` companion.
	// Without diffing Events, an element that toggles handlers (a
	// canvas-wrap gaining `Events.onKeyDown` when an edit overlay
	// closes, a button losing its onClick when a permission changes)
	// produces no patch for those attributes — the previous bound
	// listeners stay attached but the runtime's per-event lookup via
	// `target.getAttribute("sky-<event>")` returns null, so no Msg is
	// dispatched and the user's keypress / click is silently dropped.
	//
	// Repro that surfaced this: sky-diagram's canvas-wrap conditionally
	// includes `Events.onKeyDown (keyDown model)` only when
	// `editingShapeId == Nothing`. After CommitText flips back to
	// Nothing, the HTTP diff used to emit only a `p.html` patch on the
	// canvas child div (overlay removed), never touching canvas-wrap's
	// own attrs. Result: every subsequent keypress on canvas-wrap was a
	// no-op. Pre-v0.15.13 the full-body SSE frame following Cmd
	// completions accidentally re-rendered #sky-root and restored the
	// attribute; v0.15.13's Tick suppression + v0.15.14's runPerform
	// suppression both peeled away that safety net and exposed the
	// genuine diff bug.
	evChanged := false
	for ev, newMsg := range new_.Events {
		attrName := "sky-" + ev
		if strings.HasPrefix(ev, "sky-") {
			attrName = "data-sky-ev-" + ev
		}
		newMsgName := liveEventAttrValue(newMsg)
		if oldMsg, ok := old.Events[ev]; !ok || liveEventAttrValue(oldMsg) != newMsgName {
			if attrChanges == nil {
				attrChanges = map[string]string{}
			}
			attrChanges[attrName] = newMsgName
			evChanged = true
		}
	}
	for ev := range old.Events {
		if _, ok := new_.Events[ev]; !ok {
			attrName := "sky-" + ev
			if strings.HasPrefix(ev, "sky-") {
				attrName = "data-sky-ev-" + ev
			}
			if attrChanges == nil {
				attrChanges = map[string]string{}
			}
			attrChanges[attrName] = ""
			evChanged = true
		}
	}
	// data-sky-hid mirrors renderVNodeInto: the FIRST event (sorted) of
	// the element, or absent when it has none. Dispatch no longer reads
	// it (clients derive each event's id from sky-id), so it only has to
	// match what a fresh render of the element would carry.
	if hid := firstEventHID(new_); evChanged && (hid != "" || firstEventHID(old) != "") {
		if attrChanges == nil {
			attrChanges = map[string]string{}
		}
		attrChanges["data-sky-hid"] = hid
	}
	if attrChanges != nil && old.SkyID != "" {
		*out = append(*out, Patch{ID: old.SkyID, Attrs: attrChanges})
	}
	// The same island: its attributes (the props) are all the server owns.
	// The widget owns the children, so the diff never descends.
	if island != "" {
		return
	}

	// Single-text-child fast path — common for buttons / spans.
	if len(old.Children) == 1 && len(new_.Children) == 1 &&
		old.Children[0].Kind == "text" && new_.Children[0].Kind == "text" {
		if old.Children[0].Text != new_.Children[0].Text && old.SkyID != "" {
			txt := new_.Children[0].Text
			*out = append(*out, Patch{ID: old.SkyID, Text: &txt})
		}
		return
	}

	diffChildren(old, new_, clientState, out)
}

// sameForm reports whether two <form> VNodes in the same slot are the same
// form. A form owns the values of its uncontrolled fields (a named input with
// no `value`, the pinned password-form pattern): nothing in the tree states
// them, so a kept <input> keeps whatever the user typed. When a page swaps one
// form for another in the same slot (a password reset, then a sign-in) and both
// have a field of the same name, the diff kept the node and the new password
// showed in the sign-in field (W2). A form whose submit handler or action
// differs is a different form, so it is replaced with fresh nodes; a form that
// only re-renders (the same handler, a field shown or hidden, a show-password
// toggle) is still patched in place and keeps focus and typing.
func sameForm(old, new_ *VNode) bool {
	if new_.Tag != "form" || old.Tag != "form" {
		return true
	}
	return formIdentity(old) == formIdentity(new_)
}

func formIdentity(n *VNode) string {
	submit := ""
	if h, ok := n.Events["submit"]; ok {
		submit = handlerIdentity(h)
	}
	return submit + "|" + n.Attrs["action"]
}

// handlerIdentity names where a handler comes from: the Msg constructor name
// when it has one, else the handler function's code (a closure is named after
// the function and position that create it, "main.Main_view.func2", so the
// same binding site gives the same name on every render). An eta-expanded
// `Ui.onSubmit SignIn` is such a closure and has no constructor name; two
// different forms' handlers were both "_" to liveEventAttrValue. When the Go
// compiler inlines one view helper at two call sites, each copy has its own
// name; a form that moves between those two paths is then rebuilt, which costs
// its uncontrolled text but never carries text into another form.
func handlerIdentity(h any) string {
	if name := msgDisplayName(h); name != "" {
		return name
	}
	if rv := reflect.ValueOf(h); rv.Kind() == reflect.Func {
		if f := runtime.FuncForPC(rv.Pointer()); f != nil {
			return f.Name()
		}
	}
	return "_"
}

// diffChildren reconciles old.Children into new_.Children.
//
// Fast path: the same children in the same slots (same kinds, equal text,
// same element ids) — recurse pairwise, as the diff always has.
//
// Otherwise the children are MATCHED, not compared by position:
//
//  1. a child whose id is index-free (a uniquely keyed element, an injected
//     <style>) matches the old child with the same id, wherever it moved;
//  2. the remaining elements match by shape (tag, key, type/name, child tags)
//     along a longest common subsequence, so an unkeyed sibling inserted or
//     removed before an element does not steal its identity;
//  3. leftover unkeyed elements of the same tag between two matches pair up
//     in order, so an element that changed shape is still updated in place.
//
// Matched children are KEPT (the same DOM node) and diffed recursively;
// everything else is new markup. One Kids patch carries the result. A kept
// child whose positional id changed is renamed in the same patch, so the DOM
// never holds a node whose sky-id differs from the new tree's — the drift
// that made later patches miss ("target not found") and a Spa listener
// dispatch the old message.
//
// Children holding raw HTML (Std.Html.raw) cannot be addressed one by one
// (a raw string may parse to any number of nodes), and <style>/<script>/
// <textarea> children are text, so those parents still get one HTML patch.
func diffChildren(old, new_ *VNode, clientState map[string]string, out *[]Patch) {
	StackGuard()
	if childrenSameSlots(old.Children, new_.Children) {
		for i := range old.Children {
			if old.Children[i].Kind == "element" {
				diffNodes(&old.Children[i], &new_.Children[i], clientState, out)
			}
		}
		return
	}
	if old.SkyID == "" {
		return
	}
	if childrenNeedWholeHTML(old, new_) {
		html := renderChildrenHTMLOf(new_)
		*out = append(*out, Patch{ID: old.SkyID, HTML: &html})
		return
	}
	match := alignChildren(old, new_)
	kept := 0
	for _, j := range match {
		if j >= 0 {
			kept++
		}
	}
	if kept == 0 {
		html := renderChildrenHTMLOf(new_)
		*out = append(*out, Patch{ID: old.SkyID, HTML: &html})
		return
	}
	kids := make([]KidOp, len(new_.Children))
	for i := range new_.Children {
		nc := &new_.Children[i]
		if j := match[i]; j >= 0 {
			oc := &old.Children[j]
			kids[i] = KidOp{Keep: oc.SkyID}
			if oc.SkyID != nc.SkyID {
				kids[i].ID = nc.SkyID
			}
			continue
		}
		h := renderChildHTMLOf(new_, nc)
		kids[i] = KidOp{HTML: &h}
	}
	*out = append(*out, Patch{ID: old.SkyID, Kids: kids})
	for i := range new_.Children {
		j := match[i]
		if j < 0 {
			continue
		}
		oc := &old.Children[j]
		nc := &new_.Children[i]
		cs := clientState
		if oc.SkyID != nc.SkyID {
			renamed := renameSubtreeIDs(*oc, oc.SkyID, nc.SkyID)
			cs = renameClientState(clientState, oc.SkyID, nc.SkyID)
			oc = &renamed
		}
		diffNodes(oc, nc, cs, out)
	}
}

// childrenSameSlots: the fast path's precondition.
func childrenSameSlots(a, b []VNode) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		x, y := &a[i], &b[i]
		if x.Kind != y.Kind {
			return false
		}
		switch x.Kind {
		case "text", "raw":
			if x.Text != y.Text {
				return false
			}
		default:
			if x.Tag != y.Tag || x.SkyID != y.SkyID {
				return false
			}
		}
	}
	return true
}

// childrenNeedWholeHTML: parents whose children cannot be reconciled one by
// one (see diffChildren).
func childrenNeedWholeHTML(old, new_ *VNode) bool {
	switch new_.Tag {
	case "style", "script", "textarea":
		return true
	}
	for i := range old.Children {
		if old.Children[i].Kind == "raw" {
			return true
		}
	}
	for i := range new_.Children {
		if new_.Children[i].Kind == "raw" {
			return true
		}
	}
	return false
}

// childShape is the matching key for step 2 of alignChildren.
func childShape(n *VNode) string {
	var sb strings.Builder
	sb.WriteString(n.Tag)
	sb.WriteByte('|')
	sb.WriteString(n.Attrs["sky-key"])
	sb.WriteByte('|')
	sb.WriteString(n.Attrs["name"])
	sb.WriteByte('|')
	sb.WriteString(n.Attrs["type"])
	for _, sa := range injectedStyleAttrs {
		if _, ok := n.Attrs[sa]; ok {
			sb.WriteString("|" + sa)
		}
	}
	sb.WriteByte('|')
	for i := range n.Children {
		c := &n.Children[i]
		if c.Kind == "element" {
			sb.WriteString(c.Tag)
		} else {
			sb.WriteString(c.Kind)
		}
		sb.WriteByte(',')
	}
	return sb.String()
}

var injectedStyleAttrs = []string{"data-sky-mq", "data-sky-pc", "data-sky-tr", "data-sky-anim"}

// alignChildrenLCSLimit bounds the O(n·m) subsequence table. Past it the
// matcher is greedy (each new child takes the next old child of the same
// shape) — still correct, since any pairing is diffed recursively, only
// less economical for a pathological reorder of a very long list.
const alignChildrenLCSLimit = 1 << 18

// alignChildren returns, for each new child, the index of the old child it
// keeps, or -1. Only elements are ever matched, only to elements of the same
// tag, and each old child at most once.
func alignChildren(old, new_ *VNode) []int {
	StackGuard()
	oc, nc := old.Children, new_.Children
	match := make([]int, len(nc))
	for i := range match {
		match[i] = -1
	}
	used := make([]bool, len(oc))
	oldKeyed := func(j int) bool {
		return oc[j].Kind == "element" && skyIDIsIndexFree(old.SkyID, oc[j].SkyID)
	}
	newKeyed := func(i int) bool {
		return nc[i].Kind == "element" && skyIDIsIndexFree(new_.SkyID, nc[i].SkyID)
	}

	// 1. Index-free ids (uniquely keyed elements, injected styles). The id
	// is relative to the parent, so compare the suffix after it.
	var byID map[string]int
	for j := range oc {
		if oldKeyed(j) {
			if byID == nil {
				byID = map[string]int{}
			}
			byID[oc[j].SkyID[len(old.SkyID):]] = j
		}
	}
	for i := range nc {
		if !newKeyed(i) {
			continue
		}
		if j, ok := byID[nc[i].SkyID[len(new_.SkyID):]]; ok && oc[j].Tag == nc[i].Tag {
			match[i] = j
			used[j] = true
		}
	}

	// 2. Shape LCS over the unkeyed elements.
	var ai, bi []int
	for j := range oc {
		if oc[j].Kind == "element" && !used[j] && !oldKeyed(j) {
			ai = append(ai, j)
		}
	}
	for i := range nc {
		if nc[i].Kind == "element" && match[i] < 0 && !newKeyed(i) {
			bi = append(bi, i)
		}
	}
	if len(ai) > 0 && len(bi) > 0 {
		as := make([]string, len(ai))
		for k, j := range ai {
			as[k] = childShape(&oc[j])
		}
		bs := make([]string, len(bi))
		for k, i := range bi {
			bs[k] = childShape(&nc[i])
		}
		// Common prefix and suffix match without a table — the usual shape
		// (an append, a removal, one insert) never reaches the O(n·m) part.
		for len(as) > 0 && len(bs) > 0 && as[0] == bs[0] {
			match[bi[0]] = ai[0]
			used[ai[0]] = true
			as, bs, ai, bi = as[1:], bs[1:], ai[1:], bi[1:]
		}
		for len(as) > 0 && len(bs) > 0 && as[len(as)-1] == bs[len(bs)-1] {
			match[bi[len(bi)-1]] = ai[len(ai)-1]
			used[ai[len(ai)-1]] = true
			as, bs = as[:len(as)-1], bs[:len(bs)-1]
			ai, bi = ai[:len(ai)-1], bi[:len(bi)-1]
		}
		if len(as) == 0 || len(bs) == 0 {
			// Everything left is unmatched; step 3 pairs what it can.
		} else if len(ai)*len(bi) <= alignChildrenLCSLimit {
			n, m := len(as), len(bs)
			// dp[x][y] = LCS length of as[x:], bs[y:].
			dp := make([][]int32, n+1)
			for x := range dp {
				dp[x] = make([]int32, m+1)
			}
			for x := n - 1; x >= 0; x-- {
				for y := m - 1; y >= 0; y-- {
					if as[x] == bs[y] {
						dp[x][y] = dp[x+1][y+1] + 1
					} else if dp[x+1][y] >= dp[x][y+1] {
						dp[x][y] = dp[x+1][y]
					} else {
						dp[x][y] = dp[x][y+1]
					}
				}
			}
			x, y := 0, 0
			for x < n && y < m {
				if as[x] == bs[y] {
					match[bi[y]] = ai[x]
					used[ai[x]] = true
					x++
					y++
				} else if dp[x+1][y] >= dp[x][y+1] {
					x++
				} else {
					y++
				}
			}
		} else {
			x := 0
			for y := range bs {
				for k := x; k < len(as); k++ {
					if as[k] == bs[y] {
						match[bi[y]] = ai[k]
						used[ai[k]] = true
						x = k + 1
						break
					}
				}
			}
		}
	}

	// 3. Between two matches, pair leftover unkeyed elements of the same tag
	// in order.
	lo := 0
	for i := 0; i < len(nc); {
		if match[i] >= 0 {
			if match[i] >= lo {
				lo = match[i] + 1
			}
			i++
			continue
		}
		e := i
		for e < len(nc) && match[e] < 0 {
			e++
		}
		hi := len(oc)
		for k := e; k < len(nc); k++ {
			if match[k] >= lo {
				hi = match[k]
				break
			}
		}
		j := lo
		for k := i; k < e; k++ {
			if nc[k].Kind != "element" || newKeyed(k) {
				continue
			}
			for ; j < hi; j++ {
				if !used[j] && oc[j].Kind == "element" && oc[j].Tag == nc[k].Tag && !oldKeyed(j) {
					match[k] = j
					used[j] = true
					j++
					break
				}
			}
		}
		i = e
	}
	return match
}

// renameSubtreeIDs returns a deep copy of n in which every sky-id equal to
// from, or starting with from+".", starts with to instead — the diff-side
// twin of the applier's rename of a kept node (see KidOp).
func renameSubtreeIDs(n VNode, from, to string) VNode {
	StackGuard()
	out := n
	if n.SkyID == from {
		out.SkyID = to
	} else if strings.HasPrefix(n.SkyID, from+".") {
		out.SkyID = to + n.SkyID[len(from):]
	}
	if len(n.Children) > 0 {
		out.Children = make([]VNode, len(n.Children))
		for i := range n.Children {
			out.Children[i] = renameSubtreeIDs(n.Children[i], from, to)
		}
	}
	return out
}

// renameClientState re-keys the client's reported input values for a
// renamed subtree, so input-authority alignment still finds them.
func renameClientState(cs map[string]string, from, to string) map[string]string {
	if len(cs) == 0 {
		return cs
	}
	out := make(map[string]string, len(cs))
	for k, v := range cs {
		out[k] = v
		if k == from {
			out[to] = v
		} else if strings.HasPrefix(k, from+".") {
			out[to+k[len(from):]] = v
		}
	}
	return out
}

// firstEventHID is the handler id renderVNodeInto writes as the
// element's data-sky-hid: its first event in sorted order, or "".
func firstEventHID(n *VNode) string {
	first := ""
	for ev := range n.Events {
		if first == "" || ev < first {
			first = ev
		}
	}
	if first == "" {
		return ""
	}
	return n.SkyID + "." + first
}

// isFormInputTag — tags whose value/checked/selected attrs are
// directly driven by the user rather than the server's model. A
// diff targeting these must defer to the client's in-flight typing
// (client-value alignment in diffNodes).
func isFormInputTag(t string) bool {
	return t == "input" || t == "textarea" || t == "select"
}

// isAuthorityControlledAttr — attrs the user drives directly on
// input/textarea/select. These get filtered through the client-
// value alignment check; everything else (class, style, aria-*,
// disabled, placeholder) diffs normally.
func isAuthorityControlledAttr(k string) bool {
	return k == "value" || k == "checked" || k == "selected"
}

func isVoidTag(t string) bool {
	switch t {
	case "area", "base", "br", "col", "embed", "hr", "img", "input",
		"link", "meta", "param", "source", "track", "wbr":
		return true
	}
	return false
}

func randID() string {
	b := make([]byte, 8)
	rand.Read(b)
	return hex.EncodeToString(b)
}

type cmdT struct {
	// kind values:
	//   "none"          — Cmd.none — no-op
	//   "batch"         — Cmd.batch — fan out a list of Cmds
	//   "perform"       — Cmd.perform task toMsg — spawn task in goroutine
	//   "publish"       — Cmd.publish topic payload (Cycle 3 P46/P48 —
	//                     echo-by-default: publisher's own subscription
	//                     receives the broadcast)
	//   "publishNoEcho" — Cmd.publishNoEcho topic payload (Cycle 4 NE,
	//                     issue #359 — broker skips delivery to
	//                     subscribers whose ownerSid matches the
	//                     publisher's sid)
	//   "island"        — Cmd.toIsland id name payload: a command for a
	//                     widget island (island_core.go); payload is an
	//                     islandCmd
	kind  string
	task  any
	toMsg any
	batch []any
	// Pub/sub fields (kind = "publish" or "publishNoEcho").
	topic   string
	payload any
}

// SkyCmd is the public type for Sky's Cmd msg type.
type SkyCmd = cmdT

// SkyCmd_T is the v0.17 C15 dual-alias for Sky's Cmd msg type.
// Transparent at runtime (same underlying cmdT), but lets the
// compiler emit `rt.SkyCmd_T[Msg]` at Sky-side typed call sites
// (`update : Msg -> Model -> (Model, Cmd Msg)`) instead of bare
// `rt.SkyCmd` — Sky source becomes more legible without changing
// any runtime code.  Matches the C13/C14 pattern for Std.Ui's
// Element/Attribute dual-alias.
type SkyCmd_T[T any] = cmdT

type subT struct {
	// kind values:
	//   "none"            — Sub.none — no subscription
	//   "every"           — Sub.every intervalMs toMsg — periodic tick
	//   "batch"           — Sub.batch — combine multiple Subs
	//   "subscribeTopic"  — Sub.subscribeTopic topic toMsg
	//                       (Cycle 3 P46 stub; P48 wires setupSubscriptions
	//                       to spawn the subscriber goroutine)
	//   "subscribeStream" — Http.Stream.chunks streamId toMsg
	//                       (Cycle 4 HS — Sub leaf reads streamHandle.ch
	//                       and dispatches ChunkEvent values to update)
	//   "subscribeSource" — Process.events / Watch.changes: a runtime
	//                       source object (sub_source.go)
	kind  string
	ms    int
	toMsg any
	batch []any
	// Pub/sub field (kind = "subscribeTopic"). Cycle 3 P46.
	topic string
	// payloadKind is the primitive kind the decoder takes ("String", "Int",
	// "Float", "Bool"), or "" when the lowerer could not tag it
	// (topic_decode.go). A payload of another kind is a classified decode
	// error, not a lenient narrowing.
	payloadKind string
	// Streaming-HTTP field (kind = "subscribeStream"). Cycle 4 HS.
	streamID int64
	// WebSocket fields (kind = "subscribeWebSocket"). v0.15.46.
	// wsKind selects which event class this subscription receives:
	// "message" | "open" | "close" | "error".
	socketID int64
	wsKind   string
	// Source fields (kind = "subscribeSource"): a subscription fed by a
	// runtime object — a child process (Process.events) or a file watcher
	// (Watch.changes). source is a subSource (sub_source.go, server only;
	// typed `any` here so this file stays buildable for the wasm client);
	// sourceKey identifies it for reconciliation across updates.
	source    any
	sourceKey string
	// Viewport field (kind = "breakpoint"): the app's widths, positive,
	// sorted, without repeats (sub_viewport.go).
	breakpoints []int
}

// SkySub is the public type for Sky's Sub msg type.
type SkySub = subT

// SkySub_T is the v0.17 C15 dual-alias for Sky's Sub msg type.
// Same shape as SkyCmd_T — transparent at runtime, lets the
// compiler emit `rt.SkySub_T[Msg]` at typed call sites.
type SkySub_T[T any] = subT

func Cmd_none() SkyCmd { return cmdT{kind: "none"} }

func Cmd_batch(list any) SkyCmd { return cmdT{kind: "batch", batch: asList(list)} }

func Cmd_perform(task, to any) SkyCmd { return cmdT{kind: "perform", task: task, toMsg: to} }

func Sub_none() SkySub { return subT{kind: "none"} }

func Sub_every(ms any, to any) SkySub {
	return subT{kind: "every", ms: AsInt(ms), toMsg: to}
}

// Sub_batch combines a list of Sub values into one. Used by Sky.Tui /
// Sky.Cli when a model needs to subscribe to multiple sources at once
// (e.g. a stopwatch ticking every 100 ms AND a quit-signal watcher).
// Sky.Live's setupSubscriptions honours every leaf of the batch: each
// Sub.every runs, reconciled by interval so a timer still requested keeps
// running across dispatches (live_view_version.go, applyEverySubsDiff);
// the non-Live backends use tea_subs.go's subManager.
func Sub_batch(list any) SkySub {
	return subT{kind: "batch", batch: asList(list)}
}

// Time.every is an alias of Sub.every in Sky code
func Time_every(ms any, to any) SkySub { return Sub_every(ms, to) }

// Cmd_publish builds a "publish" Cmd. Sky-side surface:
//
//	Std.Cmd.publish : String -> any -> Cmd msg
//
// Fire-and-forget; no result feedback to the publisher (per design
// doc §2.1). topic is the wire channel id (exact-match string;
// pattern subs out of scope per design doc §1.2 non-goal 4).
//
// Echo-by-default: the publisher's own subscription on the same
// topic receives the broadcast — matches Redis / NATS / MQTT
// semantics. Use Cmd_publishNoEcho to opt out (issue #359).
func Cmd_publish(topic, payload any) SkyCmd {
	return cmdT{
		kind:    "publish",
		topic:   fmt.Sprintf("%v", stackShallow(topic)),
		payload: payload,
	}
}

// Cmd_publishNoEcho builds a "publishNoEcho" Cmd. Sky-side surface:
//
//	Std.Cmd.publishNoEcho : String -> any -> Cmd msg
//
// Cycle 4 NE / issue #359 — opt out of echo-by-default. The broker
// suppresses delivery to any subscriber whose ownerSid matches the
// publisher's sid; every OTHER subscriber receives the broadcast
// normally.
//
// Use this when the publisher updates its own model directly (in
// `update`) and wants the broker to skip the round-trip back to
// itself. In v0.16+ cross-process broker tiers (Redis / Cloud
// Pub/Sub / NATS) the saved hop becomes 10-100ms+ of latency.
func Cmd_publishNoEcho(topic, payload any) SkyCmd {
	return cmdT{
		kind:    "publishNoEcho",
		topic:   fmt.Sprintf("%v", stackShallow(topic)),
		payload: payload,
	}
}

// Sub_subscribeTopic builds a "subscribeTopic" Sub. Sky-side surface:
//
//	Std.Sub.subscribeTopic : String -> (any -> msg) -> Sub msg
//
// The toMsg function is the user-supplied decoder; the subscriber
// goroutine (P48) calls it with each incoming SessionEvent.Payload
// to produce a Msg for `update`.
func Sub_subscribeTopic(topic, toMsg any) SkySub {
	fn, kind := topicDecoderParts(toMsg)
	return subT{
		kind:        "subscribeTopic",
		topic:       fmt.Sprintf("%v", stackShallow(topic)),
		toMsg:       fn,
		payloadKind: kind,
	}
}

// Sub_subscribeStream builds a "subscribeStream" Sub. Sky-side surface:
//
//	Http.Stream.chunks : StreamId -> (ChunkEvent -> msg) -> Sub msg
//
// The toMsg function receives a ChunkEvent ADT value (Chunk String /
// Done / Errored Error); the runtime constructs the ADT before
// invoking it. The Sky wrapper unwraps `StreamId Int` to the inner
// int before passing here.
//
// Cycle 4 HS / docs/skylive/http-streaming.md.
func Sub_subscribeStream(streamID, toMsg any) SkySub {
	return subT{
		kind:     "subscribeStream",
		streamID: asInt64(streamID),
		toMsg:    toMsg,
	}
}

// applyMsgArgs consumes a resolved Msg-handler value from the handler map
// and, when it's a curried constructor (onInput: \s -> GotInput s), applies
// each wire-supplied argument in order to produce a concrete Msg ADT.
// Falls back to the legacy single-value form (sky_call(msg, value)) when
// the client didn't supply structured args — keeps older inputs working.
//
// A type-mismatch between the argument the client sent and the constructor's
// declared parameter type (e.g. a radio's onInput sending [true] into a
// String -> Msg constructor) used to panic deep inside reflect.Call. The
// guard below detects the mismatch before the call, logs a useful message
// with the msg/tag/expected-type/actual-type, and returns (msgDecodeError)
// so dispatch can drop the event without mutating model state.
func applyMsgArgs(msg any, args []json.RawMessage, fallbackValue string) any {
	if msg == nil {
		return msg
	}
	if ih, ok := msg.(islandEventHandler); ok {
		return ih.applyWire(args)
	}
	rv := reflect.ValueOf(msg)
	isFunc := rv.Kind() == reflect.Func
	if !isFunc {
		return msg
	}
	if len(args) == 0 {
		return safeSkyCall(msg, fallbackValue)
	}
	cur := msg
	for _, raw := range args {
		v := decodeMsgArg(cur, raw)
		if _, bad := v.(msgDecodeError); bad {
			return v
		}
		if !argAssignableToFunc(cur, v) {
			logMsgDecodeError(cur, v, raw)
			return msgDecodeError{}
		}
		cur = safeSkyCall(cur, v)
		if _, ok := cur.(msgDecodeError); ok {
			return cur
		}
		if reflect.ValueOf(cur).Kind() != reflect.Func {
			break
		}
	}
	return cur
}

// decodeMsgArg JSON-decodes a wire arg directly into the concrete Go
// type the Msg constructor's first parameter declares (looked up
// via reflect on the function value). When the typed-codegen
// emits `func StateMsg_DoSignIn(c State_AuthCreds_R) any`, the
// wire bytes `{"email":"...","password":"..."}` decode straight
// into `State_AuthCreds_R{Email, Password}` — Go's
// json.Unmarshal does case-insensitive field matching, so Sky's
// lowercase source field names land in the PascalCase Go fields
// without any runtime guesswork.
//
// Falls back to the generic `var v any` decode when:
//   - The function's first param is `interface{}` (untyped Msg ctor —
//     most curried Sky lambdas land here, since the lowerer emits
//     `func(any) any` for them and reflect can't see a concrete
//     param type at the boundary).
//   - The typed decode fails (wire shape doesn't match the target —
//     dispatch then surfaces a structured msgDecodeError).
//
// Replaces the previous "decode to any then reshape via reflect"
// strategy: that approach worked but pushed type knowledge into
// runtime guessing; this one uses the type information that's
// already in scope at the dispatch boundary.
func decodeMsgArg(fn any, raw json.RawMessage) any {
	rv := reflect.ValueOf(fn)
	// A JSON object is a form submit (the only event whose payload is an
	// object — see __skyExtractArgs). It decodes strictly into the handler's
	// record (form_decode.go): a typed record parameter is built here, and an
	// `any` parameter receives FormFields, which the handler's own rt.Coerce
	// decodes with the same rules. A Dict-typed handler keeps the plain map
	// decode below.
	if trimmed := bytes.TrimSpace(raw); len(trimmed) > 0 && trimmed[0] == '{' &&
		rv.Kind() == reflect.Func && rv.Type().NumIn() > 0 {
		paramT := rv.Type().In(0)
		if paramT.Kind() == reflect.Struct || paramT.Kind() == reflect.Interface {
			var m map[string]any
			if err := json.Unmarshal(trimmed, &m); err == nil {
				fields := NewFormFields(m)
				if paramT.Kind() == reflect.Interface {
					return fields
				}
				rec, derr := decodeFormRecord(fields, paramT)
				if derr != nil {
					logFormDecodeError(derr.(*FormDecodeError))
					return msgDecodeError{}
				}
				return rec.Interface()
			}
		}
	}
	if rv.Kind() == reflect.Func && rv.Type().NumIn() > 0 {
		paramT := rv.Type().In(0)
		if paramT.Kind() != reflect.Interface {
			ptr := reflect.New(paramT)
			if err := json.Unmarshal(raw, ptr.Interface()); err == nil {
				return ptr.Elem().Interface()
			}
			// Typed decode failed — fall through to the any-decode
			// path; narrowMsgArg handles the cases where the wire
			// JSON shape needs reshaping (typed slices, Sky generic
			// container cross-instantiation) before reflect.Call.
		}
	}
	var v any
	if err := json.Unmarshal(raw, &v); err != nil {
		v = string(raw)
	}
	return narrowMsgArg(fn, v)
}

// narrowMsgArg attempts to narrow a wire-decoded `arg` to the first
// parameter type of `fn` for structural reshapes only (map[K]any →
// map[K]X, []any → []X, SkyResult/Maybe/Tuple cross-instantiation).
// Lossy any-to-primitive conversions (the `target.Kind() == String`
// fmt.Sprintf path inside narrowReflectValue) are intentionally NOT
// applied here — a radio's onInput sending [true] into a
// `String -> Msg` constructor must still return msgDecodeError, not
// silently coerce to "true".
//
// The shape this fixes: `<form onSubmit=...>` extracts formData and
// JSON-decodes the wire arg as `map[string]interface {}`, but the
// user's Msg constructor is typed `Dict String String -> Msg` so
// the typed-codegen lowers it to `map[string]string`. The plain
// reflect AssignableTo check rejects the assignment without this
// narrowing; same map-narrowing logic the rest of the runtime uses
// at FFI / record-update boundaries (rt.AsMapT, narrowReflectValue).
func narrowMsgArg(fn any, arg any) any {
	if arg == nil {
		return arg
	}
	rv := reflect.ValueOf(fn)
	if rv.Kind() != reflect.Func || rv.Type().NumIn() == 0 {
		return arg
	}
	paramT := rv.Type().In(0)
	if paramT.Kind() == reflect.Interface {
		return arg
	}
	srcV := reflect.ValueOf(arg)
	if !srcV.IsValid() || srcV.Type().AssignableTo(paramT) {
		return arg
	}
	// Only structural reshapes: map / slice / Sky-container struct /
	// map → record-alias struct. Skip the fmt.Sprintf-into-string
	// fallback in narrowReflectValue — that would silently turn a
	// wrong-type radio bool into the string "true" and pass it to a
	// String-typed Msg constructor.
	//
	// EXCEPTION (v0.17 #4 fix): Number→String IS coerced via
	// strconv.FormatFloat / strconv.FormatInt. Range/number inputs
	// (Input.slider, type=number) send their values as wire Float per
	// the documented wire-event shape; the matching stdlib Input.slider
	// declares `onChange : String -> msg` because it round-trips
	// through the DOM as text.  Stringifying Float→String here closes
	// the contract gap without forcing every range-using app to
	// declare a Float-typed Msg ctor.  Bool→String stays rejected
	// (the radio "[true] into String" case in the comment above) —
	// only numeric types coerce.
	if isSkyDictType(paramT) {
		if out := narrowToSkyDict(srcV, paramT); out.IsValid() {
			return out.Interface()
		}
		return arg
	}
	switch {
	case paramT.Kind() == reflect.String && (srcV.Kind() == reflect.Float64 ||
		srcV.Kind() == reflect.Float32):
		f := srcV.Float()
		// Integer-valued floats print without trailing ".0" (matches
		// browser behaviour and Sky's ToString.fromInt convention) —
		// "55" not "55.0".
		if f == float64(int64(f)) {
			return strconv.FormatInt(int64(f), 10)
		}
		return strconv.FormatFloat(f, 'f', -1, 64)
	case paramT.Kind() == reflect.String && (srcV.Kind() == reflect.Int ||
		srcV.Kind() == reflect.Int8 || srcV.Kind() == reflect.Int16 ||
		srcV.Kind() == reflect.Int32 || srcV.Kind() == reflect.Int64):
		return strconv.FormatInt(srcV.Int(), 10)
	case paramT.Kind() == reflect.String && (srcV.Kind() == reflect.Uint ||
		srcV.Kind() == reflect.Uint8 || srcV.Kind() == reflect.Uint16 ||
		srcV.Kind() == reflect.Uint32 || srcV.Kind() == reflect.Uint64):
		return strconv.FormatUint(srcV.Uint(), 10)
	case paramT.Kind() == reflect.Map && srcV.Kind() == reflect.Map:
		out := coerceMapValue(srcV, paramT)
		if out.IsValid() {
			return out.Interface()
		}
	case paramT.Kind() == reflect.Slice && srcV.Kind() == reflect.Slice:
		out := coerceSliceValue(srcV, paramT)
		if out.IsValid() {
			return out.Interface()
		}
	case paramT.Kind() == reflect.Struct && srcV.Kind() == reflect.Struct:
		if out, ok := narrowSkyContainer(srcV, paramT); ok {
			return out.Interface()
		}
	case paramT.Kind() == reflect.Struct && srcV.Kind() == reflect.Map:
		// Record-alias Msg arg fed by form data: the wire payload is
		// `map[string]any` (JSON-decoded form fields), but the Sky
		// constructor takes a typed record alias which lowers to a
		// named Go struct (e.g. `State_AuthCreds_R{Email, Password}`).
		// Walk the target struct's fields and look up each by lower-
		// camel name in the source map (Sky's field naming becomes Go
		// PascalCase via capitaliseFirst on emit, so "email" in the
		// form maps to the "Email" struct field).
		if out, ok := mapToRecordStruct(srcV, paramT); ok {
			return out.Interface()
		}
	}
	return arg
}

// mapToRecordStruct narrows a map[string]any (or map[string]string)
// payload to a typed record-alias struct (the Go shape Sky emits
// for `type alias X = { ... }`). Field lookup is case-insensitive
// on the first character so Sky's lowercase field names match Go's
// PascalCase struct field names. Each value is narrowed to its
// target field type via narrowReflectValue (which handles
// nested maps / slices / Sky-container struct reshaping).
//
// Returns (zero, false) when the source isn't a string-keyed map,
// when no fields could be populated, or when any required field
// has an incompatible value type — caller falls back to the
// existing decode-error path so the user still sees a structured
// log line.
func mapToRecordStruct(src reflect.Value, target reflect.Type) (reflect.Value, bool) {
	if src.Kind() != reflect.Map || src.Type().Key().Kind() != reflect.String {
		return reflect.Value{}, false
	}
	out := reflect.New(target).Elem()
	matched := 0
	for i := 0; i < target.NumField(); i++ {
		fname := target.Field(i).Name
		// Lookup variants: PascalCase (struct field), lowercase
		// first letter (Sky source convention), exact match.
		var srcField reflect.Value
		for _, k := range []string{fname, lowerFirst(fname)} {
			if v := src.MapIndex(reflect.ValueOf(k)); v.IsValid() {
				srcField = v
				break
			}
		}
		if !srcField.IsValid() {
			continue
		}
		// Map values come out as reflect.Value wrapping `any`;
		// unwrap before narrowing to the target field type.
		if srcField.Kind() == reflect.Interface {
			if srcField.IsNil() {
				continue
			}
			srcField = srcField.Elem()
		}
		outF := out.Field(i)
		if !outF.CanSet() {
			continue
		}
		if srcField.Type().AssignableTo(outF.Type()) {
			outF.Set(srcField)
			matched++
			continue
		}
		narrowed := narrowReflectValue(srcField, outF.Type())
		if narrowed.IsValid() {
			outF.Set(narrowed)
			matched++
		}
	}
	if matched == 0 {
		return reflect.Value{}, false
	}
	return out, true
}

// lowerFirst lowercases the first rune of s using Unicode rules,
// preserving the rest of the string unchanged. Used to map Go's
// PascalCase struct field names back to Sky's lowerCamelCase source
// convention so map-decoded form data finds the right struct field
// regardless of script (Latin, Greek, Cyrillic, etc.). ASCII char
// comparison would have silently mishandled non-Latin field names.
func lowerFirst(s string) string {
	if s == "" {
		return s
	}
	first, size := utf8.DecodeRuneInString(s)
	if first == utf8.RuneError {
		return s
	}
	lo := unicode.ToLower(first)
	if lo == first {
		return s
	}
	return string(lo) + s[size:]
}

// msgDecodeError — sentinel value returned from applyMsgArgs when the
// client's wire-level arguments can't be coerced onto the Msg
// constructor's parameters. dispatch() recognises it and drops the
// event cleanly (no model mutation, no view re-render). Not a Go
// error because it flows through the Msg pipeline and has to be
// distinguished from legitimate Msg ADT values.
type msgDecodeError struct{}

// argAssignableToFunc — reports whether the first parameter of `fn`
// will accept `arg` via reflect.Call. Returns true for interface
// params (the common Sky case — most curried constructors take
// `any`) and for exact-type matches. The check is intentionally
// conservative: we'd rather let a near-miss through to reflect's own
// error handling than reject legitimate dispatches.
func argAssignableToFunc(fn any, arg any) bool {
	rv := reflect.ValueOf(fn)
	if rv.Kind() != reflect.Func {
		return true
	}
	ft := rv.Type()
	if ft.NumIn() == 0 {
		return true
	}
	paramT := ft.In(0)
	if paramT.Kind() == reflect.Interface {
		// `any` (or any interface type the arg satisfies) — defer to
		// runtime. Nearly every Sky lambda lands here.
		if arg == nil {
			return true
		}
		return reflect.TypeOf(arg).Implements(paramT)
	}
	if arg == nil {
		// Typed param can't accept a nil for most kinds; let reflect
		// surface the specific error if we're wrong.
		switch paramT.Kind() {
		case reflect.Ptr, reflect.Interface, reflect.Map, reflect.Slice, reflect.Chan, reflect.Func:
			return true
		}
		return false
	}
	argT := reflect.TypeOf(arg)
	return argT.AssignableTo(paramT)
}

// safeSkyCall wraps sky_call with a panic recover so a reflect-level
// type mismatch that slips past argAssignableToFunc (custom func shapes,
// variadics, etc.) still surfaces as a logged msgDecodeError rather than
// crashing the dispatch goroutine. The outer panic-recover in /_sky/event
// would otherwise catch it too, but with less context.
func safeSkyCall(fn any, arg any) (result any) {
	defer func() {
		if r := recover(); r != nil {
			if fe, ok := asFormDecodeError(r); ok {
				logFormDecodeError(fe)
				result = msgDecodeError{}
				return
			}
			fmt.Fprintf(os.Stderr,
				"[sky.live] Msg dispatch recovered from panic: %v "+
					"(fn kind=%s, arg=%T %v)\n",
				stackShallow(r), reflect.ValueOf(fn).Kind(), stackShallow(arg), stackShallow(arg))
			result = msgDecodeError{}
		}
	}()
	return sky_call(fn, arg)
}

// tupleFirst / tupleSecond extract V0 / V1 from a Sky-emitted 2-tuple.
//
// v0.13 codegen erases all tuples to `rt.SkyTuple2 = T2[any, any]` — see
// the design comment in `Sky.Build.Compile.solvedTypeToGo`'s TTuple
// arm. The TEA dispatch path (`update` returning `(Model, Cmd msg)`)
// is the hot caller. Fast-path the common case via direct type
// assertion, falling back to reflect for shape-erased values arriving
// from generic kernels (`AsTuple2`-style wideners).
func tupleFirst(v any) any {
	if t, ok := v.(SkyTuple2); ok {
		return t.V0
	}
	if t, ok := v.(SkyTuple3); ok {
		return t.V0
	}
	r := reflect.ValueOf(v)
	if r.Kind() == reflect.Struct {
		f := r.FieldByName("V0")
		if f.IsValid() {
			return f.Interface()
		}
	}
	if s, ok := v.([2]any); ok {
		return s[0]
	}
	if s, ok := v.([]any); ok && len(s) >= 1 {
		return s[0]
	}
	return v
}

func tupleSecond(v any) any {
	if t, ok := v.(SkyTuple2); ok {
		return t.V1
	}
	if t, ok := v.(SkyTuple3); ok {
		return t.V1
	}
	r := reflect.ValueOf(v)
	if r.Kind() == reflect.Struct {
		f := r.FieldByName("V1")
		if f.IsValid() {
			return f.Interface()
		}
	}
	if s, ok := v.([2]any); ok {
		return s[1]
	}
	if s, ok := v.([]any); ok && len(s) >= 2 {
		return s[1]
	}
	return nil
}

func isFunc(v any) bool {
	if v == nil {
		return false
	}
	return reflect.ValueOf(v).Kind() == reflect.Func
}

// coerceReflectArg converts a reflect.Value to the target type when they
// are struct-layout-compatible but different generic instantiations.
// E.g. SkyResult[any, any] → SkyResult[any, Payload_R]. Copies fields
// by name so Tag, OkValue, ErrValue, JustValue, Fields, SkyName all
// transfer regardless of the generic parameters.
func coerceReflectArg(av reflect.Value, want reflect.Type) reflect.Value {
	StackGuard()
	if !av.IsValid() {
		return reflect.Zero(want)
	}
	// Unwrap interface values to their concrete type
	for av.Kind() == reflect.Interface && !av.IsNil() {
		av = av.Elem()
	}
	if av.Type().AssignableTo(want) {
		return av
	}
	if isSkyTaskType(want) && av.CanInterface() {
		return taskReflectValue(av.Interface(), want)
	}
	// A Dict slot, or a Dict bound for a map / record: narrowReflectValue's
	// Dict rules (the field copy below cannot see a Dict's unexported store).
	if isSkyDictType(want) || isSkyDictType(av.Type()) {
		if n := narrowReflectValue(av, want); n.IsValid() {
			return n
		}
		return reflect.Zero(want)
	}
	// A numeric conversion is exact or the classified NumericOverflow
	// (convertValue): sky_call(func(n int64) int64, 1.5) must not run with 1.
	if av.Type().ConvertibleTo(want) {
		return convertValue(av, want)
	}
	// Struct-to-struct: copy fields by name (handles cross-generic SkyResult, SkyMaybe, SkyADT)
	if av.Kind() == reflect.Struct && want.Kind() == reflect.Struct {
		dst := reflect.New(want).Elem()
		for i := 0; i < av.NumField(); i++ {
			name := av.Type().Field(i).Name
			df := dst.FieldByName(name)
			sf := av.Field(i)
			if !df.IsValid() || !df.CanSet() {
				continue
			}
			// Unwrap interface-typed source fields
			for sf.Kind() == reflect.Interface && !sf.IsNil() {
				sf = sf.Elem()
			}
			if sf.Type().AssignableTo(df.Type()) {
				df.Set(sf)
			} else if df.Type().Kind() == reflect.Interface {
				df.Set(sf)
			} else if sf.Kind() == reflect.Struct && df.Kind() == reflect.Struct {
				df.Set(coerceReflectArg(sf, df.Type()))
			} else {
				// Last resort: set via interface boxing
				df.Set(convertValue(reflect.ValueOf(sf.Interface()), df.Type()))
			}
		}
		return dst
	}
	// Map-to-struct: Sky's untyped record rep is map[string]any, but a
	// typed function parameter (e.g. an empty-record Model) wants the
	// struct. Build it, pulling each field by name — the map key may be
	// the lowercase Sky field name or the exported Go name, so try both.
	// Extra keys are ignored and missing fields stay zero, so this also
	// covers the empty-record case (struct{}) — the reflective dispatch
	// previously panicked there ("Call using map[string]interface {}").
	if av.Kind() == reflect.Map && want.Kind() == reflect.Struct &&
		av.Type().Key().Kind() == reflect.String {
		dst := reflect.New(want).Elem()
		for i := 0; i < want.NumField(); i++ {
			df := dst.Field(i)
			if !df.CanSet() {
				continue
			}
			name := want.Field(i).Name
			mv := av.MapIndex(reflect.ValueOf(name))
			if !mv.IsValid() && name != "" {
				mv = av.MapIndex(reflect.ValueOf(strings.ToLower(name[:1]) + name[1:]))
			}
			if !mv.IsValid() {
				continue
			}
			sv := mv
			for sv.Kind() == reflect.Interface && !sv.IsNil() {
				sv = sv.Elem()
			}
			if sv.Type().AssignableTo(df.Type()) {
				df.Set(sv)
			} else if df.Kind() == reflect.Interface {
				df.Set(sv)
			} else {
				narrowed := coerceReflectArg(sv, df.Type())
				if narrowed.IsValid() && narrowed.Type().AssignableTo(df.Type()) {
					df.Set(narrowed)
				}
			}
		}
		return dst
	}
	// Map-to-map with a differing element (or key) type. Sky's Dict is
	// map[string]any, but a typed `Dict String String` parameter/field wants
	// map[string]string (and likewise map[string]Int → map[string]int64, etc.).
	// A plain assign/convert cannot bridge these — Go maps are invariant — so
	// rebuild element-wise, coercing each value (and key) recursively. Without
	// this a request record delivered to `init`/`withRequest` arrives with its
	// headers/params/cookies Dicts EMPTY (only the String fields survive).
	if av.Kind() == reflect.Map && want.Kind() == reflect.Map &&
		av.Type().Key().Kind() == reflect.String && want.Key().Kind() == reflect.String {
		dst := reflect.MakeMapWithSize(want, av.Len())
		for _, mk := range av.MapKeys() {
			ck := mk
			if !mk.Type().AssignableTo(want.Key()) {
				ck = coerceReflectArg(mk, want.Key())
			}
			ev := av.MapIndex(mk)
			for ev.Kind() == reflect.Interface && !ev.IsNil() {
				ev = ev.Elem()
			}
			cv := coerceReflectArg(ev, want.Elem())
			if ck.IsValid() && cv.IsValid() &&
				ck.Type().AssignableTo(want.Key()) && cv.Type().AssignableTo(want.Elem()) {
				dst.SetMapIndex(ck, cv)
			}
		}
		return dst
	}
	// Interface target: wrap as-is
	if want.Kind() == reflect.Interface {
		return av
	}
	// Concrete target from interface value: try direct conversion (exact
	// for numbers, as above).
	if av.Type().ConvertibleTo(want) {
		return convertValue(av, want)
	}
	return av
}

func sky_call(f any, arg any) any {
	StackGuard()
	if f == nil {
		return nil
	}
	// Reflection-free fast paths for the boxed-Sky-closure convention: a
	// first-class Sky function value is emitted as `func(any) any` (see
	// lower::Ctx::widen). Type-assert + call directly so event dispatch,
	// task-completion `toMsg`, route-param fill, and sub mapping carry no
	// reflect.Value — TinyGo implements neither reflect.Value.Call nor
	// reflect.Type.NumIn, so this is also what lets sky_call run there.
	if g, ok := f.(func(any) any); ok {
		return g(arg)
	}
	if g, ok := f.(func() any); ok {
		return g()
	}
	// A Task is forced, as its thunk form was (`sky_call(task, nil)` is how
	// Cmd.perform, durable TEA and the Spa perform paths run one). The arg is
	// ignored, exactly as the `func() any` fast path above ignores it.
	if _, ok := taskNodeOf(f); ok {
		return forceTask(f)
	}
	rv := reflect.ValueOf(f)
	if rv.Kind() != reflect.Func {
		return f
	}
	if rv.Type().NumIn() == 0 {
		out := rv.Call(nil)
		if len(out) > 0 {
			return out[0].Interface()
		}
		return nil
	}
	av := reflect.ValueOf(arg)
	if !av.IsValid() {
		av = reflect.Zero(rv.Type().In(0))
	}
	av = coerceReflectArg(av, rv.Type().In(0))
	out := rv.Call([]reflect.Value{av})
	if len(out) > 0 {
		return out[0].Interface()
	}
	return nil
}

func sky_call2(f any, a, b any) any {
	StackGuard()
	// v0.17 Phase 4 Stage 6 — typed-arm CONSUMPTION at sky_call2.
	//
	// Stage 5 shipped a pure probe (lookup + counters; always fell
	// through).  Stage 6 makes the fast-path observation actionable:
	// when 'a' is a registered SkyADT message AND the dispatch
	// table exists, we KNOW the Msg parameter is already a typed
	// SkyADT struct value — no map→struct narrowing, no struct→
	// struct field copy is needed at coerceReflectArg time.  The
	// model param ('b') still goes through coerceReflectArg in case
	// the call site passed an untyped map (e.g. session restore).
	//
	// Why this is correctness-safe (no rt.Coerce regression):
	//   * The eligibility predicate ('table != nil' for the SkyADT's
	//     ADT name) is checked structurally — any SkyADT whose
	//     SkyName is registered.  Pre-Stage-6 every such call went
	//     through coerceReflectArg(av, rv.Type().In(0)) which, for
	//     a SkyADT value vs an interface-typed In(0), already takes
	//     the AssignableTo fast-path (line 7811).  Skipping the
	//     coerceReflectArg call for 'a' when av is already a typed
	//     SkyADT therefore produces a byte-identical reflect.Value
	//     to what coerceReflectArg returned — zero behaviour change
	//     beyond bypassing the 4-branch check.
	//   * The model 'b' still routes through coerceReflectArg so
	//     map-restored sessions (Cmd.perform completion + sub-app
	//     model rehydration) keep their map→struct narrowing path.
	//
	// rt.Coerce drop expectation: Stage 6 is a runtime perf lever
	// (fewer reflect operations on the steady-state event loop) and
	// does NOT directly drop rt.Coerce wrap emission in codegen.
	// The user-facing rt.Coerce count is dominated by view-side
	// typed-record returns + record-field initialisation; Msg
	// dispatch contributes negligibly.  Stage 7+ (typed UPDATE arms
	// per case-arm) is the lever that would let us replace the
	// reflect.Call entirely on the steady-state event loop AND let
	// codegen drop wraps around Msg-routing call sites.  Stage 6
	// is the necessary CONSUMER scaffold for that future close.
	_, fastPathOk := tryFastPathMsgUpdate(a)
	rv := reflect.ValueOf(f)
	if rv.Kind() != reflect.Func {
		return f
	}
	if rv.Type().NumIn() == 2 {
		var av reflect.Value
		if fastPathOk {
			// Typed SkyADT — bypass coerceReflectArg's branch chain.
			// 'a' is already the concrete struct value, so its
			// reflect.Value is directly assignable to the function's
			// In(0) (which is rt.SkyADT or any).  Symmetric with the
			// AssignableTo / Interface-target fast paths inside
			// coerceReflectArg.
			av = reflect.ValueOf(a)
			if !av.IsValid() {
				av = reflect.Zero(rv.Type().In(0))
			} else if want := rv.Type().In(0); want.Kind() != reflect.Interface &&
				!av.Type().AssignableTo(want) {
				// Defensive fallback: assignability mismatch (e.g.
				// generic SkyADT_T[Msg] vs SkyADT) — route through
				// the full coerce path so we don't regress correctness.
				av = coerceReflectArg(av, want)
			}
		} else {
			av = reflect.ValueOf(a)
			if !av.IsValid() {
				av = reflect.Zero(rv.Type().In(0))
			}
			av = coerceReflectArg(av, rv.Type().In(0))
		}
		bv := reflect.ValueOf(b)
		if !bv.IsValid() {
			bv = reflect.Zero(rv.Type().In(1))
		}
		bv = coerceReflectArg(bv, rv.Type().In(1))
		out := rv.Call([]reflect.Value{av, bv})
		if len(out) > 0 {
			return out[0].Interface()
		}
		return nil
	}
	// Curried: f(a)(b)
	return sky_call(sky_call(f, a), b)
}

// applyRadioGroupNames names the radios of every Std.Ui radio group. A radio
// with no `name` is not grouped by the browser: several can be checked at
// once, and the arrow keys do not move between them. Std.Ui's radio and
// radioRow mark their container with `data-sky-radio-group`; every unnamed
// `<input type="radio">` inside it gets the group's name — the container's own
// `name` attribute when the app set one (`Ui.name`), else the container's
// sky-id, which is deterministic (server and client render the same name, so
// hydration and diffs agree) and unique on the page. A radio that already has
// a `name` is left alone. It runs after assignSkyIDs, from
// applyStyleInjections, on every render path (Sky.Live, Sky.Spa, webview).
func applyRadioGroupNames(n *VNode, group string) {
	StackGuard()
	if n == nil || n.Kind != "element" {
		return
	}
	if _, ok := n.Attrs["data-sky-radio-group"]; ok {
		if nm := n.Attrs["name"]; nm != "" {
			group = nm
		} else if n.SkyID != "" {
			group = n.SkyID
		}
	}
	if group != "" && n.Tag == "input" && strings.EqualFold(n.Attrs["type"], "radio") {
		if n.Attrs["name"] == "" {
			n.setAttr("name", group)
		}
	}
	for i := range n.Children {
		applyRadioGroupNames(&n.Children[i], group)
	}
}
