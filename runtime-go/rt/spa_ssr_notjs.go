//go:build !js

package rt

// Sky.Spa server-side render (SSR) — the BACKEND render kernels. Portable-core
// pieces (the structural parity check + the page assembler) live in the
// build-tag-free spa_ssr.go; these are the pieces that only make sense on the
// native backend that RENDERS (they wrap `renderAppHead` from live.go, //go:build
// !js, and read the built frontend dist), so they carry the `!js` tag and are
// absent from the wasm client. Design: docs/skyspa/ssr-design.md §4.1 / §4.3.
//
// The generated backend route (rust/crates/project/src/spa_split.rs::gen_backend)
// references these as `Ffi.kernel "Spa_ssr*"` aliases; that reference is also what
// keeps `renderAppHead` / `HtmlRenderWithHandlers` LIVE in the backend binary —
// link-time DCE drops them until an SSR route calls them (design §1). None of
// these touch liveSession / SSE / broker state — they are pure over their inputs
// plus one read-only dist directory scan.

import (
	"fmt"
	"os"
	"reflect"
	"strings"
)

// RenderSpaHead runs the app's optional `head : model -> List (Html msg)`
// builder for a route-resolved model and serialises the returned list to the
// per-route `<head>` HTML, reusing Sky.Live's `renderAppHead` VERBATIM (the same
// renderVNode pipeline, the same discarded-handlers contract — head nodes carry
// no wire events). Returns "" when there is no head builder or it yields no
// nodes, byte-identical to a Sky.Live page with no `withHead`.
func RenderSpaHead(head, model any) string {
	return renderAppHead(head, model)
}

// Spa_ssrRenderHead is the `Ffi.kernel "Spa_ssrRenderHead"` alias the generated
// backend calls: `spaSsrRenderHead spaHead_ model0`. Thin wrapper over
// RenderSpaHead so the render logic has one home.
func Spa_ssrRenderHead(head, model any) string {
	return RenderSpaHead(head, model)
}

// Spa_ssrWithDocument is the `Ffi.kernel "Spa_ssrWithDocument"` alias the
// generated SSR handler wraps its page in: `spaSsrWithDocument spaDocument_
// resolved page`. It runs the app's `model -> List Document.Attribute`
// (Spa.withDocument, document_attrs.go) on the route-resolved model and writes
// the checked, HTML-escaped attributes on the page's <html> start tag. A page
// with no lang keeps lang="en". With no attributes, or when the function
// fails, the page is unchanged (lang="en", as before).
func Spa_ssrWithDocument(doc, model, page any) string {
	p := AsString(page)
	if doc == nil {
		return p
	}
	attrs := documentAttrs(doc, model)
	if attrs == nil {
		return p
	}
	at := strings.Index(p, spaSSRHtmlOpen)
	if at < 0 {
		return p
	}
	return p[:at] + spaSSRHtmlOpenWith(attrs) + p[at+len(spaSSRHtmlOpen):]
}

// Spa_pageRoute is the `Ffi.kernel "Spa_pageRoute"` alias the generated backend
// mounts each SSR page with: `spaPageRoute_ "/form" ssrHandler`. It is a GET
// route, like `Server.get`, so the CSRF middleware sees the page request: it
// sets the CSRF cookie on a first visit and stashes the token on the request,
// and the response path (rt_server.go) puts the `__sky_csrf` field into every
// `method="post"` form of the page. (The split used to mount pages with
// `Server.api "GET …"`, which skips the CSRF middleware, so the page had no
// field and a native POST before hydration ended on a 403 JSON page.)
//
// The route is also marked SpaPage: serverRouteMux answers a native form POST
// to the page with 303 to the same URL (pagePostRedirect), unless another
// route on the path takes POST (an `App.api "POST /form"`), which then keeps it.
func Spa_pageRoute(pattern any, handler any) any {
	return SkyRoute{Method: "GET", Path: fmt.Sprintf("%v", stackShallow(pattern)), Handler: handler, SpaPage: true}
}

// Spa_ssrRenderBody is the `Ffi.kernel "Spa_ssrRenderBody"` alias: it renders
// `view(model0)` (a Sky `Html` ADT) to the body HTML that fills `#app`, via the
// shared `HtmlRenderWithHandlers` façade at idPrefix "r" — the SAME id prefix +
// style-injection pipeline the wasm client's first render uses
// (live_wasm.go:328, assignSkyIDs "r"), so every `sky-id` the server stamps is
// the one the client recomputes and hydrates against. The returned handler
// table is discarded: the SERVER never dispatches, the client rebuilds it
// locally from the in-memory VNode (design §3).
func Spa_ssrRenderBody(node any) string {
	body, _ := HtmlRenderWithHandlers(node, "r")
	return body
}

// Spa_ssrPage is the `Ffi.kernel "Spa_ssrPage"` alias assembling the first-paint
// document via the portable SpaSSRPage (spa_ssr.go): per-route head + the
// server-rendered body inside a `data-sky-ssr`-marked `#app` + base CSS reset +
// the embedded resolved-model JSON (design §4.5 — the route-resolved, settled
// model the client can boot from) + the content-hashed wasm loader.
func Spa_ssrPage(head, body, wasmName, modelJSON any) string {
	return SpaSSRPage(AsString(head), AsString(body), AsString(wasmName), AsString(modelJSON))
}

// Spa_ssrWasmName resolves the content-hashed wasm filename the SSR page must
// load, by scanning the built frontend `dist` directory for its single
// `main.<hash>.wasm` (stage_web_bundle prunes every older one, so there is
// exactly one — rust/crates/sky/src/main.rs:2389-2402). The generated backend
// serves that same directory via `Server.static "/" "../frontend/dist"`, so it
// passes that path here. Falls back to the un-hashed `main.wasm` when the
// directory is unreadable or carries no hashed wasm (a bare `main.wasm` deploy),
// so the loader is never empty.
func Spa_ssrWasmName(dir any) string {
	entries, err := os.ReadDir(AsString(dir))
	if err != nil {
		return "main.wasm"
	}
	for _, e := range entries {
		n := e.Name()
		if strings.HasPrefix(n, "main.") && strings.HasSuffix(n, ".wasm") {
			return n
		}
	}
	return "main.wasm"
}

// Spa_ssrWasmNameBuilt is Spa_ssrWasmName with the name the build gave the
// backend, so the SSR page names the right wasm when the backend runs where
// `../frontend/dist` is not reachable (a slot directory behind a proxy that
// serves the wasm from the dist). In order: a name baked into the generated
// backend source (`built`), then the name the auto-split build linked into
// the backend's `skybuildinfo` package (SetSpaBuiltWasmName), then a scan of
// `dir` (a split generated without --build).
func Spa_ssrWasmNameBuilt(built, dir any) string {
	if b := strings.TrimSpace(AsString(built)); b != "" {
		return b
	}
	if spaLinkedWasmName != "" {
		return spaLinkedWasmName
	}
	return Spa_ssrWasmName(dir)
}

// Spa_ssrResolveModel resolves the requested URL path to the route's page and
// folds it into the model EXACTLY as the wasm client does at boot
// (spaResolveRoutes + RecordUpdate {"Page": page}, live_wasm.go:163-175), so the
// server renders the SAME per-route view the client would compute for that path.
// This is what makes SSR per-route (design §4.1): the P1 handler rendered only
// the root; this resolves `/`, `/items`, `/posts/:id`, … each to its own page.
//
//   - A path matching a route → that route's page (a page constructor gets the
//     captured `:param` segments applied, via spaFillPage).
//   - No match + a notFound page set → the notFound page.
//   - No match + no notFound → the model's Page is left unchanged (mirrors
//     spaApplyURL's fall-through).
//
// `routesV` is the same `List (Spa.Route msg)` value the client config carries;
// `asSpaRoutes` narrows it to the portable []spaRoute the matcher walks.
func Spa_ssrResolveModel(routesV, notFound, model, path any) any {
	routes := asSpaRoutes(routesV)
	if len(routes) == 0 {
		return model
	}
	page, ok := spaResolveRoutes(routes, AsString(path))
	if !ok {
		if notFound == nil {
			return model
		}
		page = notFound
	}
	return writeRoutedPage(model, page)
}

// Spa_ssrStatus is the `Ffi.kernel "Spa_ssrStatus"` alias the generated
// ssrHandler wraps its page in (`Server.withStatus`): 404 when the app has
// routes, none matches path and it has a notFound page (the page
// Spa_ssrResolveModel renders for path), else 200. The body is the full SSR
// page either way, so the wasm client boots and the user can navigate away.
// Before v0.27.9 the NotFound page was sent with 200 (a "soft 404").
func Spa_ssrStatus(routesV, notFound, path any) int {
	routes := asSpaRoutes(routesV)
	if len(routes) == 0 || notFound == nil {
		return 200
	}
	if _, ok := spaResolveRoutes(routes, AsString(path)); ok {
		return 200
	}
	return 404
}

// Spa_ssrSettle drives the data-resolved SSR step (design §4.2): it runs the
// initial command's GET-safe reads to a settled model server-side, so the first
// paint carries REAL per-route content (the blog post body, the item list) that
// a crawler sees — not the empty loading state P1 rendered.
//
// SOUNDNESS / the GET-safe boundary. This kernel is only EMITTED by the
// generated backend when the synthesis proved, statically over the app's `init`
// source, that `cmd0` is a curated GET-safe read (spa_split.rs gen_backend's
// allowlist scan — File.readFile / Http.get / Db.query / Db.findOneByField, the
// idempotent reads). That is where the fail-closed decision is made: an `init`
// whose `cmd0` is a write, a non-deterministic effect, or anything unrecognised
// gets the chrome-only handler instead and this kernel is never referenced. So
// this runner does NOT need to (and cannot, under the erased Task ABI) classify
// the task itself — the caller already proved it safe. It runs at most ONE round
// (design §10 q1: a single read-round covers "load the page's data once"); the
// update's returned follow-up Cmd is intentionally not chased, bounding the GET.
func Spa_ssrSettle(model, cmd, update any) any {
	// Mark this (request) goroutine as settling, so any DESTRUCTIVE kernel the
	// folded command runs self-suppresses (spa_ssr_safe.go) — a GET must not
	// mutate. The read leaves settle normally. Synchronous, so the mark reliably
	// bounds exactly the settle's effects.
	enterSsrSettle()
	defer exitSsrSettle()
	return spaSsrSettleRound(model, cmd, update)
}

// spaSsrSettleRound folds every perform leaf of `cmd` into `model` via `update`,
// once. A batch fans out over its members (each still one round). Mirrors the
// server's runPerformBody task→toMsg→update shape (live.go:3806-3811) but
// synchronous and lock-free — SSR renders on the request goroutine, no session.
func spaSsrSettleRound(model, cmd, update any) any {
	m, _ := spaSsrSettleRoundFull(model, cmd, update)
	return m
}

// spaSsrSettleRoundFull is spaSsrSettleRound that also reports whether the round
// FINISHED the command: every leaf was a perform (or none), and every update it
// folded returned no follow-up. A follow-up is not chased (one round), and a
// leaf the settle does not run (a publish, an unrecognised value) is left
// undone, so either makes the result false.
func spaSsrSettleRoundFull(model, cmd, update any) (any, bool) {
	StackGuard()
	c, ok := cmd.(cmdT)
	if !ok {
		return model, false
	}
	m := model
	full := true
	switch c.kind {
	case "none", "":
	case "scroll":
		// SSR has no DOM and emits no Msg. Leave this command unfinished
		// so the mounted browser still runs it after its first render.
		full = false
	case "batch":
		for _, sub := range c.batch {
			var subFull bool
			m, subFull = spaSsrSettleRoundFull(m, sub, update)
			full = full && subFull
		}
	case "perform":
		// Run the read (task : () -> Result), then map its Result to a Msg and
		// fold it — the same two sky_call steps runPerformBody uses (live.go:3809).
		result := sky_call(c.task, nil)
		msg := sky_call(c.toMsg, result)
		// `update : Msg -> Model -> ( Model, Cmd )` is emitted as a typed 2-arg Go
		// func; SkyCall dispatches it reflect-tolerantly whether it arrives curried
		// or 2-arg. Its result is a TYPED tuple `T2[Model, any]` (not the erased
		// T2[any,any]), so extract V0 by field, not by a T2[any,any] assertion.
		pair := SkyCall(update, msg, m)
		if next, ok := tupleFirstField(pair); ok {
			m = next
		}
		// The follow-up command is not chased by this one-round settle, so
		// anything but Cmd.none leaves the command unfinished.
		follow, ok := tupleSecondField(pair)
		if !ok || !spaCmdIsNone(follow) {
			full = false
		}
	default:
		// publish / publishNoEcho / any other leaf: the settle does not run it.
		full = false
	}
	return m, full
}

// spaCmdIsNone reports whether a command has nothing to run: Cmd.none, or a
// batch whose every member is none.
func spaCmdIsNone(cmd any) bool {
	StackGuard()
	c, ok := cmd.(cmdT)
	if !ok {
		return false
	}
	switch c.kind {
	case "none", "":
		return true
	case "batch":
		for _, sub := range c.batch {
			if !spaCmdIsNone(sub) {
				return false
			}
		}
		return true
	}
	return false
}

// Spa_ssrSettleFull is `Ffi.kernel "Spa_ssrSettleFull"`: the settle
// Spa_ssrSettle runs, returning `( model, Bool )` as a `T2[any, any]`. The Bool
// is True only when the settle FINISHED the command (spaSsrSettleRoundFull) and
// no destructive effect self-suppressed inside it (spa_ssr_safe.go). The SSR
// handler stamps that verdict on the page (`data-sky-settled`), and the client
// skips running the same command again only then (register M, SPA-10): a
// command the server did not finish still runs once on the client.
func Spa_ssrSettleFull(model, cmd, update any) any {
	st := enterSsrSettle()
	defer exitSsrSettle()
	m, full := spaSsrSettleRoundFull(model, cmd, update)
	return T2[any, any]{V0: m, V1: full && !st.suppressed}
}

// Spa_ssrCmdIsNone is `Ffi.kernel "Spa_ssrCmdIsNone"`: True when a command has
// nothing to run. The SSR handler uses it for an `init` command it does not
// settle: an empty command is trivially finished; any other is left to the
// client.
func Spa_ssrCmdIsNone(cmd any) bool { return spaCmdIsNone(cmd) }

// Spa_ssrPageSettled is `Ffi.kernel "Spa_ssrPageSettled"`: Spa_ssrPage plus the
// `data-sky-settled` marker naming what the server finished for this page
// ("init" for init's command, "nav" for the route's onNavigate command).
func Spa_ssrPageSettled(head, body, wasmName, modelJSON, initDone, navDone any) string {
	return SpaSSRPageSettled(AsString(head), AsString(body), AsString(wasmName), AsString(modelJSON),
		spaSettledAttr(AsBool(initDone), AsBool(navDone)))
}

// tupleFirstField extracts field V0 of any `T2[A, B]` tuple value regardless of
// its concrete instantiation — the settle folds an `update` whose result is a
// TYPED `T2[Model, any]`, which a `T2[any, any]` assertion would miss. Returns
// (value, true) for a struct carrying a V0 field, else (nil, false).
func tupleFirstField(pair any) (any, bool) {
	rv := reflect.ValueOf(pair)
	if rv.Kind() == reflect.Struct {
		if f := rv.FieldByName("V0"); f.IsValid() {
			return f.Interface(), true
		}
	}
	return nil, false
}

// Spa_ssrPageSeeded is Spa_ssrPageSettled plus the page's seed-wins field list
// (R2): the model fields the server SETTLED for this page — the write-sets of
// the init command chain and the route's onNavigate chain it finished. On a
// full load the client restores its stored model and takes only these fields
// (and the session / request fields) from the `#sky-model` seed.
func Spa_ssrPageSeeded(head, body, wasmName, modelJSON, initDone, navDone, seedFields any) string {
	return SpaSSRPageSeeded(AsString(head), AsString(body), AsString(wasmName), AsString(modelJSON),
		spaSettledAttr(AsBool(initDone), AsBool(navDone)), spaStringList(seedFields))
}
