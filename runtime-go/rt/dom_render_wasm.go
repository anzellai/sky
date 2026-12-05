//go:build js

package rt

import (
	"encoding/json"
	"strconv"
	"strings"
	"syscall/js"
)

// dom_render_wasm.go — the Sky.Spa per-platform DOM renderer.
//
// Two paths:
//
//   - spaMount: the FIRST render builds the whole tree into real DOM nodes
//     (buildDOM), attaching event listeners per node. Ported from the spike's
//     toDOM/renderInto but over the runtime's VNode.
//
//   - spaApplyPatches: EVERY subsequent render diffs the previous VNode tree
//     against the new one (diffTrees, shared with Sky.Live's server renderer)
//     and applies the resulting []Patch to the live DOM by sky-id — NOT a full
//     rebuild. This keeps DOM node identity stable, so a focused text input
//     keeps its focus, its caret/selection, and its uncommitted value while the
//     user is typing. The focus/cursor/dirty-input AUTHORITY logic is ported
//     from live.go's battle-tested __skyApplyPatches (which applies HTML-string
//     patches in JS); here we apply the Patch VALUE model in Go over syscall/js.

// spaDispatch is the single event entry point; live_wasm.go installs it before
// the first render so event closures built here can call back into the loop.
var spaDispatch func(msg any)

// spaEventSrc is the form control whose input or change event is being
// dispatched now, or nil. The first dispatch it makes takes it
// (spaTakeEventSrc), so the scheduler knows which control the Msg came from
// and the render leaves that control's value alone while the Msg waits
// (spa_typing.go).
var spaEventSrc any

// spaTakeEventSrc returns the control of the event being dispatched, once.
func spaTakeEventSrc() any {
	src := spaEventSrc
	spaEventSrc = nil
	return src
}

// dispatchFromControl dispatches an input or change event of the control el.
func dispatchFromControl(el js.Value, handler any, payload any) {
	spaEventSrc = el
	defer func() { spaEventSrc = nil }()
	dispatchEvent(handler, payload)
}

// spaNodeFns maps a DOM element's sky-id to the listeners bound on it. A
// rebuild, removal, or handler change releases them before dropping the node:
// an unreleased js.Func leaks its Go closure for the life of the process.
//
// Each entry keeps the NODE and the event it was added for, because releasing a
// js.Func does not detach it. A handler change rebinds a KEPT node in place
// (applyAttrs), and the old listener used to stay attached as a released
// function: every later click logged "call to released function" (W1). A
// release now removes the listener from its node first, and only the listeners
// of the node being released are touched, never those of another node that
// carries the same sky-id for the moment.
var spaNodeFns = map[string][]spaListener{}

// spaListener is one event listener the client added to a DOM node.
type spaListener struct {
	node js.Value
	evt  string
	fn   js.Func
}

// spaListen adds f as n's listener for evt and records it under id.
func spaListen(n js.Value, id, evt string, f js.Func) {
	n.Call("addEventListener", evt, f)
	spaNodeFns[id] = append(spaNodeFns[id], spaListener{node: n, evt: evt, fn: f})
}

// spaNodeHandlers holds each element's CURRENT handlers (see spa_handlers.go). A
// listener reads its message from here when it fires rather than capturing it at
// bind time, and renderCurrent refreshes the table after every patch, so a
// payload-only change (`Pick "a1"` -> `Pick "b2"`, which the shared diff does not
// patch) still dispatches the new payload.
var spaNodeHandlers = spaHandlerSlots{}

// spaMount replaces mount's content with a freshly-built DOM tree for root and
// records the event listeners it attaches. Used for the initial render only.
func spaMount(mount js.Value, root VNode) {
	for id := range spaNodeFns {
		releaseNodeFns(id, js.Value{})
	}
	mount.Set("innerHTML", "")
	mount.Call("appendChild", buildDOM(root))
}

// spaShouldHydrate decides whether the DOM already under `mount` was
// server-rendered (SSR, design §4.4) and can be HYDRATED in place, or whether
// the client must fall back to today's spaMount wipe-and-rebuild. Three gates,
// all required:
//
//   - the mount carries the `data-sky-ssr` marker the SSR backend stamps (so a
//     non-SSR / static-shell deploy still boots via spaMount, unchanged);
//   - the mount actually has a server-painted element child (an empty `#app`
//     from a stale/failed render is rebuilt, not hydrated onto nothing);
//   - the server DOM shows what the freshly-computed VNode tree says
//     (spaCanHydrate, spa_hydrate.go): tags, sky-ids, attributes and text. A
//     run of adjacent text children is ONE server text node (the parser
//     merges it) and is accepted when its text is the run's text; spaHydrate
//     then splits it to the client's structure. A valued <textarea> holds its
//     value as server text and gets the .value property on hydrate. When the
//     server DOM differs we rebuild rather than adopt a mismatched tree.
func spaShouldHydrate(mount js.Value, root VNode) bool {
	if !mount.Truthy() {
		return false
	}
	if !mount.Call("getAttribute", spaSSRMarker).Truthy() {
		return false
	}
	if !mount.Get("firstElementChild").Truthy() {
		return false
	}
	ok, reason := spaCanHydrate(spaJSDOM(mount.Get("firstElementChild")), &root)
	if !ok {
		if c := js.Global().Get("console"); c.Truthy() {
			c.Call("warn", "[sky.spa] SSR hydrate skipped, full rebuild:", reason)
		}
		return false
	}
	return true
}

// spaJSDOM adapts a browser DOM node to the portable spaDOM interface
// (spa_hydrate.go). A missing node (null / undefined) is the nil interface.
func spaJSDOM(n js.Value) spaDOM {
	if !n.Truthy() {
		return nil
	}
	return spaJSNode{n}
}

type spaJSNode struct{ v js.Value }

func (n spaJSNode) NodeType() int { return n.v.Get("nodeType").Int() }
func (n spaJSNode) Tag() string   { return strings.ToLower(tagName(n.v)) }
func (n spaJSNode) Attr(k string) (string, bool) {
	a := n.v.Call("getAttribute", k)
	if a.Type() != js.TypeString {
		return "", false
	}
	return a.String(), true
}
func (n spaJSNode) FirstChild() spaDOM  { return spaJSDOM(n.v.Get("firstChild")) }
func (n spaJSNode) NextSibling() spaDOM { return spaJSDOM(n.v.Get("nextSibling")) }
func (n spaJSNode) Data() string {
	d := n.v.Get("data")
	if d.Type() != js.TypeString {
		return ""
	}
	return d.String()
}
func (n spaJSNode) SplitText(offsetUTF16 int) spaDOM {
	return spaJSDOM(n.v.Call("splitText", offsetUTF16))
}

// spaHydrate attaches the client's real event closures (and input-prop
// reflections) to the EXISTING server-rendered DOM nodes — matched by the
// `sky-id` both sides compute identically — WITHOUT any createElement /
// innerHTML="" / appendChild. It is the non-destructive replacement for spaMount
// on an SSR first paint (design §4.4). The server's inert sky-<event> /
// data-sky-hid attributes are left in place: the client neither reads nor
// manages them (it dispatches from the in-memory VNode.Events map bound here),
// so they are harmless bytes a later pass may strip. renderCurrent sets spaPrev
// to this tree afterwards, so every subsequent render takes the diff path.
func spaHydrate(mount js.Value, root VNode) {
	// Split each server text node that holds a run of client text children
	// (spa_hydrate.go), so later patches see the structure spaMount builds.
	spaHydrateTextRuns(spaJSDOM(mount.Get("firstElementChild")), &root)
	hydrateVNode(mount, root)
}

// hydrateVNode walks the VNode tree, binding events + reflecting input props onto
// the matching existing DOM node. Text/raw nodes carry no sky-id (assignSkyIDs
// skips non-elements) so they bind nothing; spaShouldHydrate has already proven
// the child structure matches the server DOM, so positional text is aligned.
func hydrateVNode(scope js.Value, el VNode) {
	StackGuard()
	// The server painted a canvas-drawn scene as its SVG (the first paint
	// works before the client runs): swap in the canvas.
	if el.SkyID != "" && spaSceneCanvas(&el) {
		node := scope.Call("querySelector", `[sky-id="`+escAttr(el.SkyID)+`"]`)
		if node.Truthy() && !spaIsSceneCanvas(node) {
			releaseDOMSubtree(node)
			node.Call("replaceWith", buildDOM(el))
		}
		return
	}
	if el.SkyID != "" {
		node := scope.Call("querySelector", `[sky-id="`+escAttr(el.SkyID)+`"]`)
		if node.Truthy() {
			bindNodeEvents(node, el)
			for k, v := range el.Attrs {
				reflectInputProp(node, k, v)
			}
		}
	}
	for i := range el.Children {
		hydrateVNode(scope, el.Children[i])
	}
}

// spaInjectBaseCSS puts a <style id="sky-base-reset"> carrying liveBaseCSS
// (the shared server/client reset) at the START of the document <head>, once.
// It must come before every app stylesheet: the first layer the browser sees
// ranks lowest, so `sky-reset` stays below the app's own layers (issue #328).
// Idempotent — a page that already ships the reset (the SSR page writes the
// same id) or a hot reload is a no-op.
func spaInjectBaseCSS(doc js.Value) {
	head := doc.Get("head")
	if !head.Truthy() {
		return
	}
	if doc.Call("getElementById", liveBaseResetID).Truthy() {
		return
	}
	style := doc.Call("createElement", "style")
	style.Call("setAttribute", "id", liveBaseResetID)
	style.Set("textContent", liveBaseCSS)
	head.Call("insertBefore", style, head.Get("firstChild"))
}

// buildDOM interprets a VNode into a real DOM node, attaching real event
// listeners (recorded under the node's sky-id for later release) and reflecting
// user-facing input properties (.value/.checked/.disabled) so the live DOM
// tracks the model from the first mount.
func buildDOM(el VNode) js.Value {
	StackGuard()
	return buildDOMNS(el, "")
}

// spaSVGNS is the SVG namespace. An element inside an <svg> must be created
// in it: document.createElement("rect") makes an HTMLUnknownElement that
// draws nothing, so a Std.Ui.Chart or Std.Ui.Canvas scene the Sky.Spa client
// built or patched was blank (the server-rendered first paint was right,
// because the HTML parser switches namespace at <svg> itself).
const spaSVGNS = "http://www.w3.org/2000/svg"

// buildDOMUnder builds el as a child of parent, in parent's namespace: the
// SVG namespace inside an <svg> (except under a <foreignObject>, whose
// children are HTML again), else the HTML one.
func buildDOMUnder(parent js.Value, el VNode) js.Value {
	StackGuard()
	return buildDOMNS(el, spaChildNS(parent))
}

func spaChildNS(parent js.Value) string {
	if !parent.Truthy() {
		return ""
	}
	ns := parent.Get("namespaceURI")
	if ns.Type() != js.TypeString || ns.String() != spaSVGNS {
		return ""
	}
	if strings.EqualFold(tagName(parent), "foreignObject") {
		return ""
	}
	return spaSVGNS
}

// buildDOMNS is buildDOM in namespace ns ("" is HTML). An <svg> element
// opens the SVG namespace whatever its parent.
func buildDOMNS(el VNode, ns string) js.Value {
	StackGuard()
	doc := js.Global().Get("document")
	switch el.Kind {
	case "text":
		return doc.Call("createTextNode", el.Text)
	case "raw":
		// A raw node's content is its PARENT's innerHTML (Std.Html.raw), exactly
		// as SSR serialises it inline (live_core.go renderVNodeInto). It is never
		// a standalone DOM node, so buildDOM is not called on a raw child — the
		// element case below routes children through spaSetChildren, which
		// innerHTMLs a raw-containing child list verbatim. This case is reached
		// only if a raw node is a render ROOT (no parent to inject into); we then
		// isolate it in a <span> as a last resort. Wrapping a raw CHILD in a
		// <span> was the hydration bug: a <style>'s CSS wrapped in a <span> is
		// never applied, so a server-rendered stylesheet vanished on first paint.
		span := doc.Call("createElement", "span")
		span.Set("innerHTML", el.Text)
		return span
	default: // "element"
		// A Std.Ui.Canvas scene the client draws on a canvas (scene_canvas.go).
		if el.Tag == "svg" && spaSceneCanvas(&el) {
			return spaBuildSceneCanvas(el)
		}
		if el.Tag == "svg" {
			ns = spaSVGNS
		}
		var n js.Value
		if ns == spaSVGNS {
			n = doc.Call("createElementNS", spaSVGNS, el.Tag)
		} else {
			n = doc.Call("createElement", el.Tag)
		}
		// Stamp the sky-id so diff patches can address this node by
		// querySelector('[sky-id="..."]') — the same addressing the server diff
		// uses. Without it the applier below could not find its targets.
		if el.SkyID != "" {
			n.Call("setAttribute", "sky-id", el.SkyID)
		}
		for k, v := range el.Attrs {
			n.Call("setAttribute", k, v)
			// A <select>'s value can only be reflected once its options
			// exist; before that `.value = v` is a no-op and the first
			// option wins the first paint (F5). It is reflected below,
			// after spaSetChildren.
			if el.Tag == "select" && k == "value" {
				continue
			}
			reflectInputProp(n, k, v)
		}
		// A submit-handled <form> with no explicit method gets method="post", so a
		// native submit in the JS-off / pre-hydration window is a POST, not a GET
		// that leaks fields into the URL. Mirrors the SSR path (live_core.go
		// renderVNodeInto); the client also preventDefaults the submit once
		// hydrated (bindNodeEvents), so this is the belt to that braces.
		if el.Tag == "form" {
			if _, hasSubmit := el.Events["submit"]; hasSubmit {
				if _, hasMethod := el.Attrs["method"]; !hasMethod {
					n.Call("setAttribute", "method", "post")
				}
			}
		}
		bindNodeEvents(n, el)
		// An island's children are the widget's (island_core.go).
		if !isIsland(&el) {
			spaSetChildren(n, el.Children)
		}
		spaSyncSelectValue(n, &el)
		return n
	}
}

// spaSyncSelectValue sets a <select>'s .value from its VNode once the
// options are in place. The options already carry `selected` for the
// model's value (markSelectedOptions), so this is the belt to those
// braces — and the only thing that moves the selection when the options
// were rebuilt under a select the user had already touched.
func spaSyncSelectValue(n js.Value, el *VNode) {
	if el == nil || el.Tag != "select" {
		return
	}
	if v, ok := el.Attrs["value"]; ok && v != "" {
		if cur := n.Get("value"); cur.Type() != js.TypeString || cur.String() != v {
			n.Set("value", v)
		}
	}
}

// spaSetChildren populates parent's children from a VNode list.
//
// The default path builds a real DOM node per child (createElement + real event
// listeners), preserving node identity for focus/caret handling.
//
// When ANY child is a raw-HTML node, that per-child path is wrong: a raw node's
// content is the PARENT's innerHTML (Std.Html.raw — the trusted-raw-HTML escape
// hatch), which cannot be modelled as a standalone child DOM node. So the
// raw-present case serialises the ENTIRE child list with the SSR renderer
// (renderChildrenHTML) and assigns parent.innerHTML once — byte-identical to
// what SSR produced and parsed in the parent's own element context (so a
// <style>'s CSS becomes the style element's text and is applied, not wrapped in
// a spurious <span>). It then walks the children binding real event listeners +
// reflecting input props onto the freshly-parsed descendant elements by sky-id
// (hydrateVNode), so interactive siblings of a raw node stay wired. Raw content
// itself carries no sky-id and is left verbatim.
func spaSetChildren(parent js.Value, children []VNode) {
	StackGuard()
	if spaChildrenContainRaw(children) {
		parent.Set("innerHTML", renderChildrenHTML(children))
		for i := range children {
			hydrateVNode(parent, children[i])
		}
		return
	}
	for i := range children {
		parent.Call("appendChild", buildDOMUnder(parent, children[i]))
	}
}

// reflectInputProp mirrors the value/checked/disabled ATTRIBUTES onto the live
// DOM PROPERTIES. setAttribute("value", …) only sets the default value; the
// live .value property is what the user sees and edits.
func reflectInputProp(n js.Value, k, v string) {
	switch k {
	case "value":
		n.Set("value", v)
	case "checked":
		n.Set("checked", boolAttr(v))
	case "selected":
		n.Set("selected", boolAttr(v))
	case "disabled":
		n.Set("disabled", boolAttr(v))
	}
}

func boolAttr(v string) bool { return v != "" && v != "false" }

// bindNodeEvents attaches a real listener per DOM event on el.Events and records
// the js.Funcs under el.SkyID. `sky-`-prefixed meta events (onImage/onFile) are
// side-channel data attributes, not DOM events, and are skipped.
func bindNodeEvents(n js.Value, el VNode) {
	StackGuard()
	spaNodeHandlers.set(el.SkyID, el.Events)
	bound := el.SkyID
	// The listener resolves its node's sky-id when it FIRES, not when it is
	// bound: a kept node can be renamed by a children-reconcile patch (see
	// KidOp), and a listener holding the old id would look up the old
	// handler slot and dispatch the old message.
	idOf := func(this js.Value) string {
		if this.Type() == js.TypeObject {
			if s := this.Call("getAttribute", "sky-id"); s.Type() == js.TypeString && s.String() != "" {
				return s.String()
			}
		}
		return bound
	}
	for evt, handler := range el.Events {
		// File / image inputs. `Ui.onFile` / `Ui.onImage` lower to the meta
		// events "sky-file" / "sky-image" (Std/Html/Events.sky). Sky.Live wires
		// these in its client JS (and resizes an image via a canvas); the Sky.Spa
		// wasm client had NO handler, so an admin upload never reached the app
		// under --target web:app. Wire a change listener that reads the selected
		// file as a data URL and dispatches the handler with it. The file is
		// delivered RAW (no client-side resize) — the backend Std.Image resizes,
		// so the wasm binary carries no image codec and the resize is server-side.
		if evt == "sky-image" || evt == "sky-file" {
			h := handler
			ek := evt
			node := n
			f := js.FuncOf(func(this js.Value, args []js.Value) any {
				StackGuard()
				// A TEA entry (spa_after_idle.go): the handler table is loop state.
				path := spaEventPathOf(args)
				spaAfterIdle.entry(func() {
					StackGuard()
					if cur, ok := spaEventHandler(this, args, path, ek, idOf, h); ok {
						spaReadFileAndDispatch(node, cur)
					}
				})
				return nil
			})
			spaListen(n, el.SkyID, "change", f)
			continue
		}
		// Synthetic "enter" event (Ui.onEnter). The DOM has no "enter" event, so
		// bind keydown and fire only on a plain Enter (no Shift), then
		// preventDefault so a <textarea> does not also insert a newline for the
		// sending keystroke. Shift-Enter is left untouched, so it inserts a
		// newline as normal. Sky.Live does the same in its client JS. The handler
		// is a bare Msg (no payload), so dispatch it with an empty string. An
		// Enter that CONFIRMS an IME composition is not a send.
		if evt == "enter" {
			h := handler
			f := js.FuncOf(func(this js.Value, args []js.Value) any {
				StackGuard()
				if len(args) > 0 && args[0].Truthy() {
					ev := args[0]
					if ev.Get("key").String() != "Enter" || ev.Get("shiftKey").Truthy() || ev.Get("isComposing").Truthy() {
						return nil
					}
					ev.Call("preventDefault")
				}
				// The key decision above reads only the event; the handler
				// lookup and the Msg are a TEA entry (spa_after_idle.go).
				path := spaEventPathOf(args)
				spaAfterIdle.entry(func() {
					StackGuard()
					if cur, ok := spaEventHandler(this, args, path, "enter", idOf, h); ok {
						dispatchEvent(cur, "")
					}
				})
				return nil
			})
			spaListen(n, el.SkyID, "keydown", f)
			continue
		}
		if strings.HasPrefix(evt, "sky-") {
			continue
		}
		h := handler // fallback only; the live handler is read at dispatch time
		e := evt
		f := js.FuncOf(func(this js.Value, args []js.Value) any {
			StackGuard()
			// A form submit MUST preventDefault now, inside the callback, or
			// the browser does a native submit (see spaRunDomEvent). That
			// reads only the event. The rest is a TEA entry
			// (spa_after_idle.go): it reads the handler table the render
			// writes, and an event that a render fires synchronously (a blur
			// when the focused node goes) must not read it half written.
			if e == "submit" && len(args) > 0 && args[0].Truthy() {
				args[0].Call("preventDefault")
			}
			path := spaEventPathOf(args)
			spaAfterIdle.entry(func() { spaRunDomEvent(this, args, path, e, idOf, h) })
			return nil
		})
		spaListen(n, el.SkyID, evt, f)
		if evt == "input" {
			spaBindComposition(n, el.SkyID, h, idOf)
		}
	}
}

// spaRunDomEvent runs one DOM event of a bound node as a TEA entry: it finds
// the handler the node had when the event started and dispatches its Msg.
func spaRunDomEvent(this js.Value, args []js.Value, path []js.Value, e string, idOf func(js.Value) string, h any) {
	StackGuard()
	cur, run := spaEventHandler(this, args, path, e, idOf, h)
	if !run {
		// This node had no handler for the event when it started
		// (the listener was bound by a render during the event).
		// A form submit was still kept from a native submit (the
		// listener prevents it before this runs).
		return
	}
	// A form submit is the one event that carries structured data (the
	// field values), and it MUST preventDefault or the browser does a
	// native submit — which, on a form with no method, is a GET that
	// leaks the fields (a password) into the URL. Sky.Live intercepts
	// this in its client JS; the Sky.Spa wasm client must do the same.
	// The handler is `\p -> SomeMsg p` (onSubmit takes the form record),
	// so hand it the field map — update's rt.Coerce narrows it to the
	// declared record type (Credentials, a ProductForm, …), exactly as
	// the Live path narrows form data to the record.
	if e == "submit" {
		if len(args) > 0 && args[0].Truthy() {
			dispatchSubmit(cur, spaFormData(args[0].Get("target")))
			return
		}
	}
	// IME (UF-11): while a composition is open the input events carry
	// the PRE-EDIT text (romaji, a half-built syllable). Dispatching them
	// ran update on text the user never committed and re-rendered the
	// field under the IME. Wait for compositionend (bound below), which
	// dispatches the committed text once.
	if e == "input" && len(args) > 0 && args[0].Truthy() {
		if args[0].Get("isComposing").Truthy() || this.Get("__skyComposing").Truthy() {
			return
		}
		// Firefox fires one more input AFTER compositionend with the
		// committed value: that one was already dispatched.
		if done := this.Get("__skyComposed"); done.Type() == js.TypeString {
			this.Set("__skyComposed", js.Undefined())
			if v := this.Get("value"); v.Type() == js.TypeString && v.String() == done.String() {
				return
			}
		}
	}
	// A widget island's event: the Sky decoder gets the detail as
	// JSON text (island_core.go). Any other CustomEvent with a detail
	// decodes it like the Live server decodes a wire arg.
	if strings.HasPrefix(e, islandEventPrefix) {
		detail, _ := spaEventDetailJSON(args, true)
		dispatchEvent(cur, detail)
		return
	}
	if detail, ok := spaEventDetailJSON(args, false); ok {
		if _, isIH := cur.(islandEventHandler); !isIH && isFunc(cur) {
			p := decodeMsgArg(cur, json.RawMessage(detail))
			if _, bad := p.(msgDecodeError); bad {
				return
			}
			dispatchEvent(cur, p)
			return
		}
	}
	if e == "input" || e == "change" {
		dispatchFromControl(this, cur, eventPayload(e, args))
		return
	}
	dispatchEvent(cur, eventPayload(e, args))
}

// spaEventViews holds the handler view of each DOM event in flight
// (dom_event_view.go): a listener runs the handler its node had when the event
// started, never one a render bound or renamed while the event was dispatching.
var spaEventViews = newDomEventViews[js.Value](32)

// spaEventViewKey is the expando on the DOM Event object that carries the
// token of its recorded view.
const spaEventViewKey = "__skyEventView"

// spaEventHandler returns the handler `this` runs for the event in args under
// key (the VNode event name: "click", "input", the synthetic "enter", …), and
// false when it must run nothing. The first Sky listener an event reaches
// records the view; every later one reads it (the H-2 fix).
//
// path is the event's propagation path, read by the listener while the event
// dispatches (spaEventPathOf): the lookup runs as a TEA entry, which may wait
// until the event is over, and the browser empties composedPath() then.
func spaEventHandler(this js.Value, args []js.Value, path []js.Value, key string, idOf func(js.Value) string, fallback any) (any, bool) {
	StackGuard()
	if this.Type() != js.TypeObject {
		return fallback, true
	}
	// An element without a sky-id has no handler slot: its bind-time handler.
	if s := this.Call("getAttribute", "sky-id"); s.Type() != js.TypeString || s.String() == "" {
		return spaNodeHandlers.lookup(idOf(this), key, fallback), true
	}
	if len(args) == 0 || args[0].Type() != js.TypeObject {
		return spaNodeHandlers.lookup(idOf(this), key, fallback), true
	}
	ev := args[0]
	tok := ev.Get(spaEventViewKey)
	if tok.Type() != js.TypeNumber {
		t := spaEventViews.open(path, spaNodeSkyID, spaNodeHandlers)
		ev.Set(spaEventViewKey, t)
		tok = js.ValueOf(t)
	}
	h, ok, known := spaEventViews.lookup(tok.Int(), this, func(a, b js.Value) bool { return a.Equal(b) }, key)
	if !known {
		return spaNodeHandlers.lookup(idOf(this), key, fallback), true
	}
	return h, ok
}

// spaEventPathOf is the propagation path of the event in a listener's args,
// nil when there is no event object.
func spaEventPathOf(args []js.Value) []js.Value {
	if len(args) == 0 || args[0].Type() != js.TypeObject {
		return nil
	}
	return spaEventPath(args[0])
}

// spaEventPath is the event's propagation path (target first), fixed by the
// browser before dispatch.
func spaEventPath(ev js.Value) []js.Value {
	if ev.Get("composedPath").Type() != js.TypeFunction {
		return nil
	}
	p := ev.Call("composedPath")
	out := make([]js.Value, 0, p.Length())
	for i := 0; i < p.Length(); i++ {
		out = append(out, p.Index(i))
	}
	return out
}

// spaNodeSkyID reads a node's sky-id attribute.
func spaNodeSkyID(n js.Value) (string, bool) {
	if n.Type() != js.TypeObject || n.Get("getAttribute").Type() != js.TypeFunction {
		return "", false
	}
	s := n.Call("getAttribute", "sky-id")
	if s.Type() != js.TypeString || s.String() == "" {
		return "", false
	}
	return s.String(), true
}

// spaBindComposition wires compositionstart / compositionend on a node with
// an input handler: the start marks the node composing (so input events and
// value patches leave it alone), the end dispatches the committed text once.
func spaBindComposition(n js.Value, id string, h any, idOf func(js.Value) string) {
	StackGuard()
	start := js.FuncOf(func(this js.Value, args []js.Value) any {
		this.Set("__skyComposing", true)
		return nil
	})
	end := js.FuncOf(func(this js.Value, args []js.Value) any {
		StackGuard()
		this.Set("__skyComposing", false)
		val := ""
		if v := this.Get("value"); v.Type() == js.TypeString {
			val = v.String()
		}
		this.Set("__skyComposed", val)
		// A TEA entry (spa_after_idle.go): the handler table is loop state.
		path := spaEventPathOf(args)
		spaAfterIdle.entry(func() {
			StackGuard()
			if cur, ok := spaEventHandler(this, args, path, "input", idOf, h); ok {
				dispatchFromControl(this, cur, val)
			}
		})
		return nil
	})
	spaListen(n, id, "compositionstart", start)
	spaListen(n, id, "compositionend", end)
}

// spaFormData reads a submitted <form>'s named controls into a map[string]any
// (control name -> its string value), the shape rt.Coerce narrows to a record
// (e.g. Credentials { email, password }) in update. Unnamed controls and an
// unchecked checkbox/radio are skipped, mirroring the browser's own FormData.
func spaFormData(form js.Value) FormFields {
	out := FormFields{}
	if !form.Truthy() {
		return out
	}
	els := form.Get("elements")
	if !els.Truthy() {
		return out
	}
	n := els.Get("length").Int()
	for i := 0; i < n; i++ {
		el := els.Index(i)
		name := el.Get("name")
		if name.Type() != js.TypeString || name.String() == "" {
			continue
		}
		if t := el.Get("type"); t.Type() == js.TypeString {
			if t.String() == "checkbox" || t.String() == "radio" {
				if !el.Get("checked").Truthy() {
					continue
				}
			}
		}
		if v := el.Get("value"); v.Type() == js.TypeString {
			out[name.String()] = v.String()
		}
	}
	return out
}

// dispatchSubmit turns a form-submit handler into a Msg and dispatches it. The
// onSubmit value is a `func(any) any` wrapping the form record in a Msg
// constructor (`Ui.onSubmit DoSignIn`, DoSignIn taking a record built from the
// fields), so hand it the field map. A plain nullary Msg value (onSubmit with a
// no-arg Msg) is dispatched as-is. A panic (an rt.Coerce mismatch) is recovered
// so the instance stays alive, like dispatchEvent.
func dispatchSubmit(handler any, data FormFields) {
	StackGuard()
	if spaDispatch == nil {
		return
	}
	defer func() {
		if r := recover(); r != nil {
			// A field the handler's record cannot take (form_decode.go): the
			// submit is dropped and reported, never zero-filled.
			if fe, ok := asFormDecodeError(r); ok {
				spaReportFormDecodeError(fe)
				return
			}
			spaReportPanic("submit", r)
		}
	}()
	switch h := handler.(type) {
	case func(any) any:
		spaDispatch(h(data))
	case func(string) any:
		// A form submit is a record of fields, never one String; the compiler
		// rejects a String handler ([E2010]). Report it rather than dispatch a
		// made-up value.
		spaReportFormDecodeError(&FormDecodeError{Record: "String", Field: "", Reason: "cannot receive a form submit: the handler takes a String"})
	default:
		if isFunc(handler) {
			spaDispatch(sky_call(handler, data))
		} else {
			spaDispatch(handler)
		}
	}
}

// spaReadFileAndDispatch reads the file chosen in a file input as a data URL and
// dispatches the onFile/onImage handler with it (a `String -> Msg`). The file is
// delivered raw — no client-side resize (the backend Std.Image resizes). An
// optional data-sky-ev-sky-file-max-size (bytes) rejects an over-large file with
// an alert, matching Sky.Live + Std.Ui.maxFileSize. The input is reset after so
// the same file can be re-picked. FileReader js.Funcs are released one-shot.
func spaReadFileAndDispatch(input js.Value, handler any) {
	StackGuard()
	files := input.Get("files")
	if !files.Truthy() || files.Get("length").Int() == 0 {
		return
	}
	file := files.Index(0)
	if maxAttr := input.Call("getAttribute", "data-sky-ev-sky-file-max-size"); maxAttr.Type() == js.TypeString && maxAttr.String() != "" {
		if max, err := strconv.Atoi(maxAttr.String()); err == nil && max > 0 {
			if sz := file.Get("size"); sz.Type() == js.TypeNumber && sz.Int() > max {
				if alert := js.Global().Get("alert"); alert.Type() == js.TypeFunction {
					alert.Invoke(spaFileTooLargeMessage(max))
				}
				input.Set("value", "")
				return
			}
		}
	}
	reader := js.Global().Get("FileReader").New()
	var onload, onerr js.Func
	release := func() {
		onload.Release()
		onerr.Release()
	}
	onload = js.FuncOf(func(this js.Value, a []js.Value) any {
		defer release()
		StackGuard()

		if res := reader.Get("result"); res.Type() == js.TypeString {
			dispatchEvent(handler, res.String())
		}
		input.Set("value", "")
		return nil
	})
	onerr = js.FuncOf(func(this js.Value, a []js.Value) any {
		defer release()
		StackGuard()

		input.Set("value", "")
		return nil
	})
	reader.Set("onload", onload)
	reader.Set("onerror", onerr)
	reader.Call("readAsDataURL", file)
}

// eventPayload extracts the argument a handler expects, with the same
// convention as Sky.Live's __skyExtractArgs (live.go):
//
//   - input / change on a checkbox or radio → its .checked (a Bool), so
//     Html.Events.onCheck gets the Bool it is typed for (F11: it used to get
//     the string "" and the dispatch panicked);
//   - input / change otherwise → the target's .value;
//   - keydown / keyup / keypress → event.key (F10: it used to be "");
//   - anything else → no payload.
func eventPayload(evt string, args []js.Value) any {
	if len(args) == 0 || !args[0].Truthy() {
		return ""
	}
	ev := args[0]
	switch evt {
	case "keydown", "keyup", "keypress":
		if k := ev.Get("key"); k.Type() == js.TypeString {
			return k.String()
		}
		return ""
	case "input", "change":
		target := ev.Get("target")
		if !target.Truthy() {
			return ""
		}
		if t := target.Get("type"); t.Type() == js.TypeString && (t.String() == "checkbox" || t.String() == "radio") {
			return target.Get("checked").Truthy()
		}
		if v := target.Get("value"); v.Type() == js.TypeString {
			return v.String()
		}
	}
	return ""
}

// dispatchEvent turns an event handler value into a Msg and dispatches it.
// A plain Msg value (onClick Increment) is dispatched as-is; a handler
// function (onInput toMsg) is applied to the event payload first.
func dispatchEvent(handler any, payload any) {
	StackGuard()
	if spaDispatch == nil {
		return
	}
	// The handler application (turning an onInput/onChange toMsg into a Msg)
	// runs BEFORE step, so a panic here (e.g. an rt.Coerce in the toMsg) is
	// outside step's guard. Recover it too: log loudly and drop this event,
	// leaving the model untouched and the instance alive for the next event.
	// step itself is guarded separately (spaTransition), so update/view panics
	// are handled there.
	defer func() {
		if r := recover(); r != nil {
			spaReportPanic("event", r)
		}
	}()
	// Reflection-free (Sky.Spa client): a payload handler emits as
	// `func(string) any` (onInput/onChange), `func(bool) any` (onCheck) or
	// `func(any) any`; apply by TYPED ASSERTION rather than
	// `reflect.Value.Call` (TinyGo cannot compile it). A plain Msg value
	// (onClick Increment) is not a func → dispatched as-is.
	switch h := handler.(type) {
	case islandEventHandler:
		// Ok is the Msg; a decode failure is logged and dropped.
		if msg, ok := h.decode(payloadString(payload)); ok {
			spaDispatch(msg)
		}
	case func(string) any:
		spaDispatch(h(payloadString(payload)))
	case func(bool) any:
		spaDispatch(h(payloadBool(payload)))
	case func(any) any:
		spaDispatch(h(payload))
	default:
		if isFunc(handler) {
			spaDispatch(sky_call(handler, payload))
		} else {
			spaDispatch(handler)
		}
	}
}

// spaApplyPatches applies a []Patch (produced by diffTrees) to the live DOM,
// addressing each target by sky-id. newRoot is the source of truth for every
// node the patches create (so real listeners get attached); listeners of
// removed nodes are released by walking the removed DOM. Focus/cursor/
// dirty-input authority is ported from live.go's __skyApplyPatches.
//
// The open-<select> defence is not here: renderCurrent passes only the
// patches spaPlanRender lets through (spa_select_defer.go), so every patch
// given here is applied. It returns the sky-ids of patch targets missing from
// the DOM (the DOM drifted from the recorded tree); renderCurrent rebuilds
// around them (spaResyncMissing) instead of dropping them.
func spaApplyPatches(patches []Patch, oldRoot, newRoot *VNode) (missing []string) {
	if len(patches) == 0 {
		return nil
	}
	doc := js.Global().Get("document")

	// Patches inside a Std.Ui.Canvas scene drawn on a canvas have no DOM node
	// to land on: they become draw-list updates, sent after the loop.
	scenes := newSpaScenePass(newRoot)
	for i := range patches {
		p := patches[i]
		if scenes != nil && scenes.take(&p) {
			continue
		}
		el := doc.Call("querySelector", `[sky-id="`+escAttr(p.ID)+`"]`)
		if !el.Truthy() {
			if c := js.Global().Get("console"); c.Truthy() {
				c.Call("warn", "[sky.spa] patch target not found, rebuilding around it:", p.ID)
			}
			missing = append(missing, p.ID)
			continue
		}

		// A form's server-injected CSRF token input is not in the VNode tree,
		// so every child rewrite below would drop it. Take it out first and
		// put it back as the form's first child afterwards (spaIsServerCsrfInput).
		tok := spaDetachCsrfToken(el)
		if p.Replace != nil {
			spaReplaceNode(el, p.ID, newRoot)
			spaRestoreCsrfToken(tok, doc.Call("querySelector", `[sky-id="`+escAttr(p.ID)+`"]`))
			continue
		}
		if p.Text != nil {
			// textContent on a container that holds the focused input would
			// also wipe the input. Guard like the HTML path.
			if containsFocusedInput(el) {
				rebuildChildrenPreservingFocus(el, p.ID, newRoot)
			} else {
				releaseDOMChildren(el)
				el.Set("textContent", *p.Text)
			}
		}
		if p.HTML != nil {
			rebuildChildrenPreservingFocus(el, p.ID, newRoot)
		}
		if p.Kids != nil {
			spaApplyKids(el, p, newRoot)
		}
		spaRestoreCsrfToken(tok, el)
		if p.Attrs != nil {
			applyAttrs(el, p.Attrs, p.ID, newRoot)
		}
		if p.Remove {
			releaseDOMSubtree(el)
			el.Call("remove")
		}
	}
	if scenes != nil {
		scenes.finish(newRoot)
	}
	return missing
}

// spaResyncMissing brings the DOM back to the recorded tree around patch
// targets that were missing: each nearest present ancestor gets its children
// rebuilt from dom (the tree renderCurrent records as applied), keeping a
// focused input's focus and caret. Before this, a missing target was skipped
// and its region stayed wrong for good, since the next diff ran against a
// tree the DOM never got.
func spaResyncMissing(missing []string, dom VNode) {
	StackGuard()
	if len(missing) == 0 {
		return
	}
	doc := js.Global().Get("document")
	find := func(id string) js.Value {
		return doc.Call("querySelector", `[sky-id="`+escAttr(id)+`"]`)
	}
	done := map[string]bool{}
	for _, id := range missing {
		anchor := spaResyncAnchor(id, func(c string) bool { StackGuard(); return find(c).Truthy() })
		if anchor == "" {
			// Not even the root is there: mount the recorded tree afresh.
			spaMount(spaRoot, dom)
			return
		}
		if done[anchor] {
			continue
		}
		done[anchor] = true
		rebuildChildrenPreservingFocus(find(anchor), anchor, &dom)
	}
}

// spaDetachCsrfToken removes and returns the server-injected CSRF token input
// (spaIsServerCsrfInput) when it is the first child of the form el, or a
// zero js.Value. The token keeps a native POST valid before the client runs
// and after it: a patch never loses it.
func spaDetachCsrfToken(el js.Value) js.Value {
	if tagName(el) != "FORM" {
		return js.Value{}
	}
	first := el.Get("firstChild")
	if !spaIsServerCsrfInput(spaJSDOM(first)) {
		return js.Value{}
	}
	el.Call("removeChild", first)
	return first
}

// spaRestoreCsrfToken puts a token detached by spaDetachCsrfToken back as the
// first child of form (the patched form, or the form that replaced it).
func spaRestoreCsrfToken(tok, form js.Value) {
	if !tok.Truthy() || !form.Truthy() || tagName(form) != "FORM" {
		return
	}
	form.Call("insertBefore", tok, form.Get("firstChild"))
}

// spaReplaceNode replaces el itself with a node built from the new tree (a
// root that changed tag, K3). It used to rebuild only el's children, so the
// old root tag survived.
func spaReplaceNode(el js.Value, id string, newRoot *VNode) {
	nv := findVNode(newRoot, id)
	if nv == nil {
		return
	}
	pool := spaIslandPool(el)
	focus := spaSaveIslandFocus(el)
	releaseDOMSubtree(el)
	n := buildDOMUnder(el.Get("parentNode"), *nv)
	n = spaAdoptIslands(pool, n, newRoot)
	el.Call("replaceWith", n)
	focus.restore()
}

// spaApplyKids applies a children-reconcile patch (see KidOp): kept children
// stay the SAME DOM node (moved only on a real reorder), new children are
// built from the new tree, everything else is removed, and a kept child whose
// id changed is renamed. A focused input inside a kept child keeps its focus,
// caret, IME state and uncommitted value.
func spaApplyKids(el js.Value, p Patch, newRoot *VNode) {
	nv := findVNode(newRoot, p.ID)
	byID := map[string]js.Value{}
	for c := el.Get("firstElementChild"); c.Truthy(); c = c.Get("nextElementSibling") {
		if s := c.Call("getAttribute", "sky-id"); s.Type() == js.TypeString {
			byID[s.String()] = c
		}
	}
	doc := js.Global().Get("document")
	active := doc.Get("activeElement")
	focusInside := active.Truthy() && el.Call("contains", active).Bool() && !el.Equal(active)
	selStart, selEnd := -1, -1
	if focusInside {
		selStart, selEnd = selectionRange(active)
	}

	// 1. Which existing children stay.
	kept := map[string]bool{}
	var renames []spaRename
	for _, k := range p.Kids {
		if k.Keep == "" || kept[k.Keep] {
			continue
		}
		n, ok := byID[k.Keep]
		if !ok {
			// The node to keep is missing (the DOM drifted): the slot is
			// built fresh from the new tree below rather than left a hole.
			if c := js.Global().Get("console"); c.Truthy() {
				c.Call("warn", "[sky.spa] kept child not found, rebuilding:", k.Keep)
			}
			continue
		}
		kept[k.Keep] = true
		if k.ID != "" && k.ID != k.Keep {
			renames = append(renames, spaRename{n, k.Keep, k.ID})
		}
	}
	// 2. Remove (and release) everything else — BEFORE any new node binds
	// listeners, since a removed node may carry an id a new node reuses. A
	// widget island inside a removed child is pooled, so a new child with the
	// same island adopts it (island_core.go).
	islandFocus := spaSaveIslandFocus(el)
	var islands map[string]js.Value
	for c := el.Get("firstChild"); c.Truthy(); {
		next := c.Get("nextSibling")
		keep := false
		if c.Get("nodeType").Int() == 1 {
			if s := c.Call("getAttribute", "sky-id"); s.Type() == js.TypeString && kept[s.String()] {
				keep = true
			}
		}
		if !keep {
			for k, v := range spaIslandPool(c) {
				if islands == nil {
					islands = map[string]js.Value{}
				}
				islands[k] = v
			}
			releaseDOMSubtree(c)
			el.Call("removeChild", c)
		}
		c = next
	}
	// 3. Rename kept nodes — also before new nodes bind, since a kept node's
	// OLD id may be a new node's id (a shift).
	spaRenameKept(renames)
	// 4. Build the new nodes and put every slot in order. Kept nodes already
	// sit in relative order unless the list was reordered; only then is a
	// kept node moved.
	cursor := el.Get("firstChild")
	for i, k := range p.Kids {
		var n js.Value
		if k.Keep != "" && kept[k.Keep] {
			n = byID[k.Keep]
		} else if nv != nil && i < len(nv.Children) {
			n = spaAdoptIslands(islands, buildDOMUnder(el, nv.Children[i]), newRoot)
		} else {
			continue
		}
		if cursor.Truthy() && n.Equal(cursor) {
			cursor = cursor.Get("nextSibling")
			continue
		}
		if cursor.Truthy() {
			el.Call("insertBefore", n, cursor)
		} else {
			el.Call("appendChild", n)
		}
	}
	if nv != nil {
		spaSyncSelectValue(el, nv)
	}
	islandFocus.restore()
	// A moved node loses focus (removal blurs); put it back.
	if focusInside && active.Get("isConnected").Truthy() && !active.Equal(doc.Get("activeElement")) {
		active.Call("focus")
		if selStart >= 0 && hasFn(active, "setSelectionRange") {
			l := valueLen(active)
			active.Call("setSelectionRange", min(selStart, l), min(selEnd, l))
		}
	}
}

// spaRename is one kept child whose sky-id changed (KidOp.ID).
type spaRename struct {
	n        js.Value
	from, to string
}

// spaRenameKept rewrites the sky-ids of renamed kept subtrees (every id equal
// to `from` or under `from.` moves to `to`), and moves the listener
// bookkeeping with them. Two phases: every renamed id is taken out of the
// table before any is put back, so a shift (a→b while b→c) cannot clobber.
func spaRenameKept(renames []spaRename) {
	StackGuard()
	type moved struct {
		n      js.Value
		to     string
		hidTo  string
		hasHid bool
		fns    []spaListener
	}
	var all []moved
	for _, r := range renames {
		root, from, to := r.n, r.from, r.to
		visit := func(n js.Value) {
			s := n.Call("getAttribute", "sky-id")
			if s.Type() != js.TypeString {
				return
			}
			old := s.String()
			if old != from && !strings.HasPrefix(old, from+".") {
				return
			}
			m := moved{n: n, to: to + old[len(from):]}
			if h := n.Call("getAttribute", "data-sky-hid"); h.Type() == js.TypeString && strings.HasPrefix(h.String(), from+".") {
				m.hasHid = true
				m.hidTo = to + h.String()[len(from):]
			}
			m.fns = spaNodeFns[old]
			delete(spaNodeFns, old)
			spaNodeHandlers.drop(old)
			all = append(all, m)
		}
		visit(root)
		list := root.Call("querySelectorAll", "[sky-id]")
		for i := 0; i < list.Length(); i++ {
			visit(list.Index(i))
		}
	}
	for _, m := range all {
		m.n.Call("setAttribute", "sky-id", m.to)
		if m.hasHid {
			m.n.Call("setAttribute", "data-sky-hid", m.hidTo)
		}
		if len(m.fns) > 0 {
			spaNodeFns[m.to] = append(spaNodeFns[m.to], m.fns...)
		}
	}
}

// applyAttrs sets/removes attributes on el with caret/selection preservation.
//
// Input-authority note (why there is no blanket "drop value on a focused
// field"): a keystroke's Msg usually runs at once, before the re-render, so the
// model has the typed text when the view is drawn. diffTrees' clientState
// alignment skips a value patch when the model equals what the DOM shows (the
// person's own typing). The one time the model is BEHIND the box is while a
// hold RPC holds the keystroke Msgs (spa_rpcqueue.go): then the render drops
// the value write for every control whose input Msgs still wait
// (spaKeepTyped, spa_typing.go), before the patches reach here. So the value
// patches that reach a focused input here are PROGRAMMATIC changes (model !=
// DOM after the person's Msgs ran), which SHOULD apply. We snapshot and
// restore the caret/selection around any value write so even a programmatic
// change does not jump the cursor. Event-attribute
// changes trigger a listener re-bind from the new VNode (real js.Func listeners
// are the client's wiring; the sky-<event> attributes alone do nothing here).
func applyAttrs(el js.Value, attrs map[string]string, id string, newRoot *VNode) {
	tag := tagName(el)
	isInputLike := tag == "INPUT" || tag == "TEXTAREA"

	doc := js.Global().Get("document")
	active := doc.Get("activeElement")
	hadFocus := isInputLike && active.Truthy() && el.Equal(active)
	selStart, selEnd := -1, -1
	var savedScroll js.Value
	if hadFocus {
		selStart, selEnd = selectionRange(el)
		savedScroll = el.Get("scrollTop")
	}

	valueChanged := false
	eventChanged := false
	for k, v := range attrs {
		if strings.HasPrefix(k, "sky-") || strings.HasPrefix(k, "data-sky-ev-") || k == "data-sky-hid" {
			eventChanged = true
		}
		// Sync the ATTRIBUTE. Empty removes it; otherwise an idempotent
		// setAttribute — some elements re-fetch/re-navigate on ANY assignment
		// (iframe/img src, link href), even to an identical value.
		if v == "" {
			el.Call("removeAttribute", k)
		} else if cur := el.Call("getAttribute", k); cur.Type() != js.TypeString || cur.String() != v {
			el.Call("setAttribute", k, v)
		}
		// Sync the live DOM PROPERTY for property-backed attributes — REQUIRED
		// even when cleared to "". Removing the `value` attribute does NOT reset
		// an input's current `.value`, so a programmatic clear (a model field set
		// to "") must write the property to actually empty the box; likewise an
		// empty `checked`/`selected`/`disabled` must drive the property to false.
		switch k {
		case "value":
			// An open IME composition owns the field; writing .value under it
			// cancels the composition (UF-11). The committed text dispatches
			// on compositionend and the next render reconciles.
			if el.Get("__skyComposing").Truthy() {
				continue
			}
			// An identical value is not written: a write moves the caret
			// to the end on some engines, and the model often catches up
			// with what the control already shows (the person's typing,
			// or the value Native.insertAtCursor returned).
			if cur := el.Get("value"); cur.Type() == js.TypeString && cur.String() == v {
				continue
			}
			el.Set("value", v)
			valueChanged = true
		case "checked":
			el.Set("checked", boolAttr(v))
		case "selected":
			el.Set("selected", boolAttr(v))
		case "disabled":
			el.Set("disabled", boolAttr(v))
		}
	}

	if eventChanged {
		if nv := findVNode(newRoot, id); nv != nil {
			releaseNodeFns(id, el)
			bindNodeEvents(el, *nv)
		}
	}

	// Restore selection after a value write on the focused input. Clamp to the
	// new length so a shorter value cannot throw. Scroll restore matters for a
	// multi-line textarea the user has scrolled.
	if hadFocus && valueChanged && selStart >= 0 && hasFn(el, "setSelectionRange") {
		newLen := valueLen(el)
		s := min(selStart, newLen)
		e := min(selEnd, newLen)
		el.Call("setSelectionRange", s, e)
		if savedScroll.Type() == js.TypeNumber {
			el.Set("scrollTop", savedScroll)
		}
	}
}

// rebuildChildrenPreservingFocus replaces el's children from the new VNode
// subtree (real nodes + listeners), releasing the old children's listeners
// first, and preserves focus + caret of any input that was focused inside el by
// re-focusing the element with the same sky-id after the rebuild.
//
// NOTE: the focused input's DOM node identity is NOT preserved across this
// path (the subtree is rebuilt). It is reached only for children that cannot
// be reconciled one by one (raw HTML, <style>/<script>/<textarea> text) or
// when nothing matched; every other child change is a Kids patch, which keeps
// the nodes (spaApplyKids).
func rebuildChildrenPreservingFocus(el js.Value, id string, newRoot *VNode) {
	newSub := findVNode(newRoot, id)
	if newSub == nil {
		return
	}
	doc := js.Global().Get("document")
	active := doc.Get("activeElement")
	focSid, selStart, selEnd := "", -1, -1
	if active.Truthy() && el.Call("contains", active).Bool() {
		t := tagName(active)
		if t == "INPUT" || t == "TEXTAREA" || t == "SELECT" {
			if s := active.Call("getAttribute", "sky-id"); s.Type() == js.TypeString {
				focSid = s.String()
			}
			selStart, selEnd = selectionRange(active)
		}
	}

	// Widget islands under el keep their element across the rebuild
	// (island_core.go): pooled here, adopted into the new children below.
	var islands map[string]js.Value
	for c := el.Get("firstElementChild"); c.Truthy(); c = c.Get("nextElementSibling") {
		for k, v := range spaIslandPool(c) {
			if islands == nil {
				islands = map[string]js.Value{}
			}
			islands[k] = v
		}
	}
	islandFocus := spaSaveIslandFocus(el)
	releaseDOMChildren(el)
	el.Set("innerHTML", "")
	spaSetChildren(el, newSub.Children)
	for c := el.Get("firstElementChild"); c.Truthy() && len(islands) > 0; {
		next := c.Get("nextElementSibling")
		spaAdoptIslands(islands, c, newRoot)
		c = next
	}
	spaSyncSelectValue(el, newSub)
	islandFocus.restore()

	if focSid != "" {
		nf := doc.Call("querySelector", `[sky-id="`+escAttr(focSid)+`"]`)
		if nf.Truthy() {
			nf.Call("focus")
			if selStart >= 0 && hasFn(nf, "setSelectionRange") {
				newLen := valueLen(nf)
				nf.Call("setSelectionRange", min(selStart, newLen), min(selEnd, newLen))
			}
		}
	}
}

// ── helpers ─────────────────────────────────────────────────────────

func containsFocusedInput(el js.Value) bool {
	active := js.Global().Get("document").Get("activeElement")
	if !active.Truthy() {
		return false
	}
	switch tagName(active) {
	case "INPUT", "TEXTAREA", "SELECT":
	default:
		return false
	}
	return el.Equal(active) || el.Call("contains", active).Bool()
}

func tagName(el js.Value) string {
	t := el.Get("tagName")
	if t.Type() == js.TypeString {
		return t.String()
	}
	return ""
}

func selectionRange(el js.Value) (int, int) {
	s, e := -1, -1
	if ss := el.Get("selectionStart"); ss.Type() == js.TypeNumber {
		s = ss.Int()
	}
	if se := el.Get("selectionEnd"); se.Type() == js.TypeNumber {
		e = se.Int()
	}
	if e < 0 {
		e = s
	}
	return s, e
}

func valueLen(el js.Value) int {
	if v := el.Get("value"); v.Type() == js.TypeString {
		return len(v.String())
	}
	return 0
}

func hasFn(el js.Value, name string) bool {
	return el.Get(name).Type() == js.TypeFunction
}

func escAttr(s string) string {
	return strings.ReplaceAll(s, `"`, `\"`)
}

func findVNode(root *VNode, id string) *VNode {
	StackGuard()
	if root == nil {
		return nil
	}
	if root.SkyID == id {
		return root
	}
	for i := range root.Children {
		if r := findVNode(&root.Children[i], id); r != nil {
			return r
		}
	}
	return nil
}

// releaseNodeFns detaches and releases the listeners recorded under id. With
// a node, only that node's listeners go (another node may carry the same id
// while a patch set is half applied); with js.Value{} every listener under id
// goes (spaMount, which empties the whole mount).
func releaseNodeFns(id string, node js.Value) {
	all := node.Type() != js.TypeObject
	var keep []spaListener
	for _, l := range spaNodeFns[id] {
		if !all && !l.node.Equal(node) {
			keep = append(keep, l)
			continue
		}
		l.node.Call("removeEventListener", l.evt, l.fn)
		l.fn.Release()
	}
	if len(keep) > 0 {
		spaNodeFns[id] = keep
		return
	}
	delete(spaNodeFns, id)
	spaNodeHandlers.drop(id)
}

// releaseDOMSubtree releases the listeners bound on n and every element
// under it, by the sky-ids the DOM carries NOW (a kept node may have been
// renamed since it was built, so the VNode tree is not the authority).
func releaseDOMSubtree(n js.Value) {
	if n.Type() != js.TypeObject || n.Get("nodeType").Int() != 1 {
		return
	}
	if s := n.Call("getAttribute", "sky-id"); s.Type() == js.TypeString {
		releaseNodeFns(s.String(), n)
	}
	list := n.Call("querySelectorAll", "[sky-id]")
	for i := 0; i < list.Length(); i++ {
		c := list.Index(i)
		if s := c.Call("getAttribute", "sky-id"); s.Type() == js.TypeString {
			releaseNodeFns(s.String(), c)
		}
	}
}

// releaseDOMChildren releases the listeners of every element under el (not
// el's own).
func releaseDOMChildren(el js.Value) {
	for c := el.Get("firstElementChild"); c.Truthy(); c = c.Get("nextElementSibling") {
		releaseDOMSubtree(c)
	}
}
