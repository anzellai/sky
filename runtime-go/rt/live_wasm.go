//go:build js

package rt

import (
	"fmt"
	"strings"
	"syscall/js"
)

// live_wasm.go — the Sky.Spa client TEA driver (GOOS=js GOARCH=wasm).
//
// Single-threaded: the browser event loop is the only scheduler, so there are
// no goroutines, no locks, and no channels here. The driver holds the current
// Model, and every dispatched Msg runs the pure `update`, re-renders the view
// to the DOM, interprets the returned Cmd, and reconciles the active
// subscriptions. This is the wasm counterpart of live.go's server-side
// liveAppRun / dispatch / runCmd / setupSubscriptions (all //go:build !js),
// with the goroutine + SSE + lock machinery replaced by direct calls and
// browser timers / Promises.

// The live application state (single-threaded ⇒ plain package vars).
var (
	spaModel any
	// Typed adapter closures from the rt.SpaFns codegen emits for the
	// Spa.config record — the reflect-free client dispatch table. Each is
	// invoked directly (a plain Go call), NOT via reflect.Value.Call, so the
	// steady-state TEA loop carries no reflection. spaInit/spaUpdate repack
	// their ( model, Cmd ) tuple result into SkyTuple2 (V0=model, V1=cmd).
	spaInit                       func(any) SkyTuple2
	spaUpdate                     func(any, any) SkyTuple2
	spaView                       func(any) any
	spaViewMemoState              *spaViewMemoApp
	spaViewMemoLifecycleInstalled bool
	spaViewMemoPageHide           js.Func
	// spaSubs is the config's `subscriptions : model -> Sub msg` (nil when the
	// config omits it). Evaluated after every dispatch to reconcile timers.
	spaSubs func(any) any
	spaRoot js.Value
	// spaPrev is the previously-rendered VNode tree (sky-id-stamped). Kept
	// across dispatches so each render can diff against it and apply a minimal
	// patch set instead of rebuilding the whole DOM. nil before the first mount.
	spaPrev *VNode
	// spaTimers holds the active Sub.every intervals, keyed by interval in ms
	// (a Sub.every leaf's identity for reconciliation). Each carries its
	// browser setInterval handle, the js.Func callback (released on stop), and
	// the current msg/toMsg to dispatch each tick.
	spaTimers = map[int]*spaTimer{}
	// spaTopics holds the active Sub.subscribeTopic EventSource connections,
	// keyed by topic string (a subscribeTopic leaf's identity for
	// reconciliation). Each carries its browser EventSource handle, the
	// onmessage js.Func (released on close), and the current toMsg decoder. This
	// is the server→client PUSH channel of the Sky.Spa auto-split: the generated
	// backend mounts `GET /_sky/sub?topic=<topic>` and emits each broker publish
	// as an SSE `data: <json>` frame (docs/skyspa/auto-split.md §16).
	spaTopics = map[string]*spaTopicSub{}
	// spaFragmentToMsg is the `toMsg` of the app's Sub.onFragment leaf (nil when
	// it has none), refreshed by reconcileSubs. spaFragmentListener is the one
	// `hashchange` listener, installed the first time a fragment leaf appears.
	spaFragmentToMsg    any
	spaFragmentListener js.Func
	spaFragmentListens  bool
	// Sub.onBreakpoint / Sub.onQuery (sub_viewport.go), refreshed by
	// reconcileSubs. The breakpoint last delivered, and the raw query last
	// delivered, keep a resize inside one breakpoint, or a navigation that
	// keeps the query, from dispatching anything. The `resize` and
	// `popstate` listeners are installed once, the first time a leaf appears;
	// spaWindowCheck runs a delivery check outside the current step.
	spaBreakpointToMsg  any
	spaBreakpointWidths []int
	spaBreakpointLast   int
	spaBreakpointSent   bool
	// Sub.viewport: the width last delivered, and the 150 ms settle timer the
	// shared `resize` listener restarts on every resize event.
	spaViewportToMsg    any
	spaViewportLast     int
	spaViewportSent     bool
	spaViewportTimer    js.Value
	spaViewportSettle   js.Func
	spaViewportSettleOK bool
	spaQueryToMsg       any
	spaLastQuery        string
	spaResizeListens    bool
	spaQueryPopListens  bool
	spaWindowCheck      js.Func
	spaWindowCheckSet   bool
	spaBooted           bool
	// Routing (P4). spaRoutes is the registered client-side routes (empty ⇒ no
	// routing; a route-less app keeps native <a href> behaviour). spaNotFound is
	// the 404 page value (nil ⇒ leave the model's Page unchanged on a miss).
	// spaOnNavigate is the optional (page -> msg) hook fired after each nav.
	spaRoutes []spaRoute
	// spaServerRoutes are the server-only paths (App.api) in the same list: a link
	// to one is a full navigation (live_wasm_router.go).
	spaServerRoutes []spaServerRoute
	spaNotFound     any
	spaOnNavigate   any
	// spaLastSettledPath tracks the URL pathname as of the last settled render,
	// so a render that MOVED the path (a genuine navigation) scrolls the new page
	// to the top while an in-place update (a timer tick, a filter change that
	// keeps the path) leaves scroll alone. This is the wasm counterpart of
	// live.go's __skyLastPath / __skyDidNavigate. Empty until the first mount.
	spaLastSettledPath string
	// spaGuard is the optional `msg -> model -> Result Error ()` guard
	// (Spa.withGuard / App.withGuard), run before update for every Msg.
	spaGuard any
	// spaSch orders every Msg and server-branch RPC result through `update`
	// (spa_rpcqueue.go): each runs once, in arrival order.
	spaSch = newSpaSched("boot")
	// spaTicks gates Sub.every network work by the page lifecycle (spa_tick.go).
	spaTicks = newSpaTickGate()
)

type spaTimer struct {
	id  js.Value // setInterval handle
	fn  js.Func  // the interval callback — MUST be Released when the timer stops
	msg any      // Sub.every's second arg: a Msg value, or an (Int -> Msg) fn
}

type spaTopicSub struct {
	es    js.Value // the browser EventSource handle
	onMsg js.Func  // the onmessage callback — MUST be Released when the sub stops
	toMsg any      // subscribeTopic's decoder: `any -> Msg`, called per frame
}

// spaRun is the js/wasm implementation of the Spa_app task thunk (the host stub
// is in spa_notjs.go). It reads init/update/view/subscriptions from the config
// record, runs init, mounts the first render, interprets the initial Cmd, and
// starts any initial subscriptions, then parks the Go runtime so the browser
// can deliver events. It never returns.
func spaRun(cfg any) any {
	StackGuard()
	// The boot is one TEA entry: a Std.Nav command from init or the mount
	// navigation runs once the client is live (spa_after_idle.go).
	spaAfterIdle.enter()
	spaScrollCommands = spaScrollQueue{}
	spaProfileInit()
	// The Sky.Spa target always emits an rt.SpaFns (typed adapter closures);
	// asSpaFns unwraps it reflect-free. A missing/foreign config yields nil
	// closures — but codegen guarantees a SpaFns for every real client.
	fns := asSpaFns(fieldOrNil(cfg, "Fns"))
	spaInit = fns.Init
	spaUpdate = fns.Update
	spaView = fns.View
	spaResetViewMemo()
	spaViewMemoState = newSpaViewMemoApp(fns)
	spaInstallViewMemoLifecycle()
	// subscriptions is a required config field as of P3, but SpaFns.Subs is nil
	// when the config omits it so an older/partial config degrades to "no subs"
	// rather than trapping.
	spaSubs = fns.Subs
	// Routing config (P4). All optional — a route-less app leaves these empty
	// and behaves exactly as before P4.
	spaRoutes = asSpaRoutes(fieldOrNil(cfg, "Routes"))
	spaServerRoutes = asSpaServerRoutes(fieldOrNil(cfg, "Routes"))
	spaNotFound = fieldOrNil(cfg, "NotFound")
	spaOnNavigate = fieldOrNil(cfg, "OnNavigate")
	// The <html> attributes (Spa.withDocument, spa_document_wasm.go).
	spaResetDocument(cfg)
	// Client scratch-state persistence (P2). The encoder (`model -> String`) and
	// the protected (session) field-name list are wired by the auto-split beside
	// the SSR model decoder; both nil/empty on an app with no encoder, in which
	// case persistence is simply off. Read once here (spa_persist_wasm.go).
	spaGuard = fieldOrNil(cfg, "Guard")
	spaSch = newSpaSched(spaRpcNonce())
	spaSch.domEpoch = func() uint64 { return spaScrollCommands.epoch }
	spaSch.scrollAuthority = func() uint64 { return spaScrollCommands.authority }
	spaSch.awaitDOM = spaScrollCommands.afterRender
	spaSch.onTickNet = spaTicks.network
	// The input Msgs that may run during a given hold (the split's
	// commutation table, Spa.withHoldFree). Absent: every Msg waits.
	spaSch.setHoldFree(spaStringList(fieldOrNil(cfg, "HoldFree")))
	// App.withLatestRpc: the Msgs whose older answer is dropped.
	spaSch.setLatest(spaStringList(fieldOrNil(cfg, "LatestRpc")))
	spaModelEncoder = fieldOrNil(cfg, "ModelEncoder")
	spaGeneratedModelEncoder, _ = fieldOrNil(cfg, "GeneratedAutoModelEncoder").(bool)
	spaNextModelEncoding = spaModelEncoding{full: spaEncodeModel, generated: spaGeneratedModelEncoder && !spaStepReference}
	spaFieldPersistenceState = spaFieldPersistence{}
	spaGeneratedModelInputType = fieldOrNil(cfg, "GeneratedModelInputType")
	preparedEncoder, _ := fieldOrNil(cfg, "PreparedAutoModelEncoder").(SpaPreparedModelEncoder)
	spaMixedPersistenceState = spaMixedPersistence{encoder: preparedEncoder, generatedClosed: spaGeneratedModelEncoder}
	spaResetPersistBridge()
	spaPersistProt = spaStringList(fieldOrNil(cfg, "PersistProtectedFields"))
	spaPersistSeed = spaStringList(fieldOrNil(cfg, "PersistSeedFields"))
	spaPersistExclude = spaStringList(fieldOrNil(cfg, "PersistExcludeFields"))

	doc := js.Global().Get("document")
	spaRoot = doc.Call("getElementById", "app")
	if !spaRoot.Truthy() {
		spaRoot = doc.Get("body")
	}

	// Inject the SAME base reset the server splices into <head> (liveBaseCSS,
	// live_core.go) — box-sizing:border-box, the flex-fill `#app` root, form /
	// heading resets. The Sky.Spa index.html carries none of this, so without it
	// padding+width overflow (content-box) and a `Ui.height Ui.fill` root
	// collapses. Idempotent: skipped if a page already provides it.
	spaInjectBaseCSS(doc)

	// Wire the DOM renderer's event callbacks back into this loop before the
	// first render, so handlers built during render can dispatch. Every Msg
	// goes through the scheduler, which runs each one once, in arrival order,
	// and holds the queue while a hold RPC is in flight (spa_rpcqueue.go).
	// A Msg from a form control's input event carries the control, so the
	// render leaves its value alone while the Msg waits (spa_typing.go).
	//
	// spaDispatch is the Msg funnel of the client's one serializer
	// (spa_after_idle.go): a Msg that arrives while a TEA entry runs (a
	// goroutine at a guard's yield, an event the render fired) joins the
	// queue and runs once the entry ends, never inside it.
	spaDispatch = func(msg any) {
		spaDispatchThrough(spaAfterIdle, spaSch, msg, spaTakeEventSrc(), step)
	}

	// init : () -> ( model, Cmd msg ) — the flags arg is Sky Unit, which lowers
	// to Go `struct{}`; the reflect-free Init adapter asserts `a0.(struct{})`,
	// so pass the Unit VALUE `struct{}{}`, NOT nil (nil.(struct{}) panics
	// "interface conversion: interface {} is nil, not struct {}" at boot — the
	// client never renders). The adapter returns the ( model, Cmd ) tuple
	// repacked as SkyTuple2, read reflect-free.
	pair := spaInit(struct{}{})
	spaModel = pair.V0
	cmd0 := pair.V1

	// SSR client-leg (design §4.5): when the mount was server-rendered
	// (`data-sky-ssr`) AND an embedded `#sky-model` blob is present, DECODE it
	// into the typed model and boot from THAT — the server already resolved the
	// GET-safe first-paint read, so the client must NOT re-run `init`'s command
	// (which, for a DB-backed init, is not even present in the client tree — its
	// `db` CAF is backend-only). Priming from the blob uses the app's model
	// decoder (Spa_withModelDecoder) so the value has the exact Go shape the
	// reflect-free adapters assert. Absent the marker/blob/decoder (a pure CDN
	// deploy, or an app with no SSR), keep today's behaviour: run init's cmd0.
	//
	// The seed carries every command the server RAN for this page (init's read,
	// the route's onNavigate load). The page's `data-sky-settled` marker names
	// the ones it FINISHED (spa_ssr.go spaPlanBoot); only those are skipped
	// below, so a command the server could not finish still runs once here.
	seeded := false
	if ssrModel, ok := spaBootFromSSRModel(doc, spaRoot, fieldOrNil(cfg, "ModelDecoder")); ok {
		spaModel = ssrModel
		seeded = true
	}
	settled := ""
	if seeded {
		if v := spaRoot.Call("getAttribute", spaSettledMarker); v.Type() == js.TypeString {
			settled = v.String()
		}
	}

	// Client scratch-state restore (P2). AFTER the SSR seed decision so the
	// server-verified session (in the seed) is the base the merge protects, and
	// BEFORE the first render so the restored cart / banner / form inputs paint.
	// spaRestoreFromStorage reads localStorage, merges the stored model OVER the
	// SSR seed (session fields kept from the seed, never from localStorage —
	// spaMergeStoredOverSeed), decodes it, and sets spaModel. Any failure (no
	// storage, private mode, decode miss) keeps the seed/init model. On a restore
	// the init command is not re-fired (it was already Cmd.none on this SSR path).
	//
	// Capture the SSR SEED model BEFORE the restore may replace it. The server
	// rendered its HTML from the seed, so the seed render is what the DOM matches.
	// A restore that CHANGES the model must therefore paint in two steps (below):
	// hydrate the seed render onto the matching DOM, THEN diff-patch to the restored
	// model. A single hydrate of the restored tree would bind handlers to the
	// server's seed markup but never patch its text/attrs/children, so the restored
	// scratch state (a message list, a cart) would never appear on first paint.
	seedModel := spaModel
	// The restore does NOT cancel init's command: an SSR-finished init is skipped
	// by the boot plan below, and any other app's init command still runs — it is
	// what re-reads the server data the restored scratch state sits beside.
	restored := spaRestoreFromStorage(cfg, doc)
	restoredModel := spaModel

	// Deep-link (applied per render below): resolve the initial URL and set the
	// model's Page BEFORE the paint, so a load straight onto /about renders About.
	// Only when the app registered routes.
	applyURL := func() {
		if len(spaRoutes) > 0 {
			spaApplyURL(spaCurrentPath())
		}
	}

	// Initial-mount onNavigate BEFORE the first paint, when the client boots
	// from `init` (no SSR model seed). The server renders init -> route ->
	// onNavigate -> view (Sky.Live's first request, and the Spa SSR handler), so
	// a first client paint WITHOUT the navigation Msg differs from the server
	// DOM whenever onNavigate changes what the view shows: hydration was
	// skipped and the page rebuilt from scratch. The Msg's Cmd runs after the
	// mount, with init's. A two-step restore, and a seeded boot whose page does
	// not say the server finished onNavigate, fire it after the mount. A seeded
	// boot whose page says the server finished it does not fire it again:
	// Sky.Live runs onNavigate once per navigation (spaPlanBoot).
	var navCmd any
	twoStep := restored && spaFirstPaintNeedsTwoStep(seedModel, restoredModel)
	plan := spaPlanBoot(seeded, settled, len(spaRoutes) > 0 && spaOnNavigate != nil, twoStep)
	if !plan.runInitCmd {
		cmd0 = nil // the server finished init's command into the seed
	}
	navAtMount := plan.navAfterMount
	prePainted := false
	if plan.prePaintNav {
		prePainted = true
		applyURL()
		navCmd = spaPrePaintNavigate()
	}

	if twoStep {
		// Step 1: render the SEED and hydrate/adopt the matching server DOM
		// (spaPrev == nil → the hydrate path), so no server node is wiped.
		spaModel = seedModel
		applyURL()
		renderCurrent()
		// Step 2: patch to the restored model through the ordinary diff path
		// (spaPrev now set → diffTrees), which updates text, attributes and
		// children while preserving node identity, focus and caret. This runs
		// before spaClearHydratingMarker / interpretCmd / reconcileSubs, so the
		// first interactive paint is already the restored state.
		spaModel = restoredModel
		applyURL()
		renderCurrent()
	} else {
		if !prePainted { // the pre-paint navigation already routed (route -> onNavigate -> view)
			applyURL()
		}
		renderCurrent()
	}
	// A page with no SSR (the static dist/index.html shell: an app whose backend
	// has no per-request work, a CDN deploy) never got the app's head from the
	// server. Apply it here, once, from the first-paint model — the same rule
	// the SSR page and Sky.Live follow (head renders on the initial load only).
	spaApplyShellHead(doc, fieldOrNil(cfg, "Head"))
	// The client has now rendered/hydrated, so every handler is attached. The
	// first-paint hydration affordance (`<html data-sky-hydrating>`) stays until
	// spaReplayHeldInput below has given the app what the user typed before
	// now: the marker going away means the page is live AND up to date.
	if spaStepProfiling {
		// Harness readiness: SSR markup alone does not prove wasm handlers exist.
		spaProfileReady()
	}
	// Reconcile the address bar to the mounted view's [data-sky-path] marker
	// (push=false: the loaded URL is already correct — a mount must never mint a
	// history entry). Then seed the navigation tracker to the mounted path so the
	// FIRST later navigation scrolls to top while the mount itself does not move
	// the (deep-link-restored) scroll position.
	spaSyncURLFromDOM(false)
	spaLastSettledPath = spaCurrentPath()
	spaConsumeBootScrolls()
	interpretCmd(asCmdT(cmd0), spaDispatch)
	if navCmd != nil {
		interpretCmd(asCmdT(navCmd), spaDispatch)
	}
	// Recovery signals and the page lifecycle (spa_neterror_wasm.go, v0.27.3).
	spaInstallRecovery()
	reconcileSubs()
	// Sub.onFragment: the page loaded with a fragment the server never saw.
	spaDeliverFragment(true)
	// Sub.onBreakpoint / Sub.onQuery: the width and the query at load.
	spaDeliverBreakpoint()
	spaDeliverViewport()
	spaDeliverQuery()
	spaBooted = true

	// Install link interception + Back/Forward only when the app routes — a
	// route-less app (a counter) must keep native <a href> behaviour, so we
	// never preventDefault its links.
	if len(spaRoutes) > 0 {
		spaInstallRouter()
		if navAtMount {
			spaFireOnNavigate() // initial-mount navigation hook (mirrors Sky.Live)
		}
	}
	// The client is live: hand back what the boot loader held while it
	// hydrated (spa_boot.go), the typed field values and a submitted form.
	spaReplayHeldInput()
	spaAfterIdle.leave()

	select {} // keep the Go runtime alive to service events
}

// spaBootFromSSRModel reads the SSR-embedded initial model and decodes it into
// the typed model (design §4.5, the client-leg boot path). It returns
// (model, true) only when ALL of: the mount carries the `data-sky-ssr` marker,
// a `#sky-model` script element with non-empty JSON text is present, a model
// decoder was wired (Spa_withModelDecoder), and the decode succeeds. The DOM
// reads live here (js-only); the JSON→typed-model decode is the portable
// spaDecodeModelBlob, so the round-trip is host-testable without a browser.
func spaBootFromSSRModel(doc, mount js.Value, decoder any) (any, bool) {
	if decoder == nil || !mount.Truthy() {
		return nil, false
	}
	// The mount must carry the SSR marker the backend stamps on `#app`.
	if !spaHasAttr(mount, spaSSRMarker) {
		return nil, false
	}
	el := doc.Call("getElementById", "sky-model")
	if !el.Truthy() {
		return nil, false
	}
	txt := el.Get("textContent")
	if txt.Type() != js.TypeString {
		return nil, false
	}
	blob := txt.String()
	if model, ok := spaDecodeModelBlob(blob, decoder); ok {
		return model, true
	}
	// A NON-EMPTY `#sky-model` blob that fails to decode is a silent SSR/client
	// divergence: the server embedded typed data the client decoder could not
	// reconstruct, so hydration drops it and falls back to `init` — with no error
	// and (for a DB-backed init stripped to `Cmd.none`) empty nested collections.
	// Surface it loudly so encoder/decoder drift can never hide as missing data
	// again. An empty blob is the legitimate no-SSR path and stays quiet.
	if strings.TrimSpace(blob) != "" {
		if console := js.Global().Get("console"); console.Truthy() {
			console.Call("error", "[sky.spa] #sky-model was present but failed to decode into the typed model; hydration fell back to init (nested-record collections will render empty). This is an SSR-embed / client-decoder model-codec divergence — see docs/skyspa/auto-split.md.")
		}
	}
	return nil, false
}

// spaCurrentPath reads location.pathname, defaulting to "/".
func spaCurrentPath() string {
	loc := js.Global().Get("location")
	if !loc.Truthy() {
		return "/"
	}
	if p := loc.Get("pathname"); p.Type() == js.TypeString && p.String() != "" {
		return p.String()
	}
	return "/"
}

// spaApplyURL resolves path against the registered routes and writes the matched
// page into the model's Page field (RecordUpdate — the same field-set Sky.Live's
// applyRoute uses, live.go). An unmatched path falls back to the notFound page
// when one is set; otherwise the model's Page is left unchanged.
func spaApplyURL(path string) {
	if len(spaRoutes) == 0 {
		return
	}
	// location.pathname is percent-encoded; the server side (Sky.Live, the
	// Spa SSR resolver) matches Go's decoded r.URL.Path. Decode the same way so
	// a route param reads identically on every side (SPA-5).
	page, ok := spaResolveRoutes(spaRoutes, spaRoutePath(path))
	if !ok {
		if spaNotFound == nil {
			return
		}
		page = spaNotFound
	}
	spaModel = writeRoutedPage(spaModel, page)
}

// spaPrePaintNavigate runs onNavigate(model.Page) through the guarded update
// WITHOUT rendering, for the first paint (see the boot sequence), and returns
// the Msg's Cmd for the caller to run after the mount. A panic in update keeps
// the model, is reported like any other update panic, and returns no Cmd.
func spaPrePaintNavigate() (cmd any) {
	page := fieldOrNil(spaModel, "Page")
	if page == nil {
		return nil
	}
	msg := sky_call(spaOnNavigate, page)
	if msg == nil {
		return nil
	}
	prev := spaModel
	defer func() {
		if r := recover(); r != nil {
			spaModel = prev
			cmd = nil
			spaReportPanic("update", r)
		}
	}()
	pair := spaGuardedStep(msg, spaModel)
	spaModel = pair.V0
	return pair.V1
}

// spaFireOnNavigate dispatches onNavigate(model.Page) through the TEA step —
// mirrors Sky.Live's dispatchOnNavigate (live.go). step runs update + render +
// effects + subs, so a navigation that triggers an effect (e.g. fetch the
// destination's data) is handled uniformly. No-op when the hook is unset.
func spaFireOnNavigate() {
	StackGuard()
	if spaOnNavigate == nil {
		return
	}
	page := fieldOrNil(spaModel, "Page")
	if page == nil {
		return
	}
	if msg := sky_call(spaOnNavigate, page); msg != nil {
		spaDispatch(msg)
	}
}

// spaNavigate applies a new URL to the model and repaints, then fires the
// navigation hook. Called by the click interceptor (after pushState updates the
// URL) and by popstate. When an onNavigate hook is set, its step does the
// render; otherwise we render + reconcile here.
func spaNavigate(path string) {
	StackGuard()
	spaAfterIdle.enter()
	defer spaAfterIdle.leave()
	// popstate/native navigation can run outside the Msg scheduler, including
	// while a scroll-capable request is in flight. Revoke its old scroll first.
	spaScrollCommands.supersede()
	spaApplyURL(path)
	// Sub.onQuery: a navigation may change the query (sub_viewport.go).
	defer spaDeliverQuery()
	if spaOnNavigate != nil {
		spaFireOnNavigate()
		return
	}
	// Panic net for the DEFAULT sky-nav / popstate render. This path runs no
	// `update` — it re-renders the current model after a pure URL change — so it
	// does NOT go through step()/spaTransition, and before this a view panic here
	// (a classified DivisionByZero, an rt.Coerce panic) killed the Go/wasm
	// instance and white-screened the app, the exact failure item 3 removes for
	// the click/keystroke path. The guard core lives in spa_step.go
	// (host-tested); this supplies the js render wiring.
	spaRenderGuard(
		spaModel,
		func() {
			renderCurrent()
			// A click-interceptor / popstate render: the URL is ALREADY correct
			// (the click handler pushed it, popstate is browser-driven), so
			// reconcile any [data-sky-path] marker with replaceState only
			// (push=false) — never a second entry. Scroll to top on a genuine
			// path change (matches live.go __skyPatch).
			spaSyncURLFromDOM(false)
			spaScrollOnNavigate()
			reconcileSubs()
		},
		func(prev any) { spaModel = prev },
		spaReportPanic,
	)
	// DOM cancellation may release a scroll hold. Drain only after navigation's
	// own URL/scroll/subscription post-work, never re-enter it from mid-paint.
	if spaSch != nil {
		spaSch.drain(step)
	}
}

// spaInstallRouter wires the History-API client router: a document-level click
// listener that intercepts internal-link clicks into pushState + in-app
// navigation, and a popstate listener for Back/Forward. Both js.Funcs live for
// the app's lifetime (global singletons), so they are intentionally not
// released. This is the wasm counterpart of Sky.Live's sky-nav JS blob
// (live.go), minus the fetch (the loop is already client-side).
func spaInstallRouter() {
	StackGuard()
	doc := js.Global().Get("document")

	clickFn := js.FuncOf(func(this js.Value, args []js.Value) any {
		StackGuard()
		if len(args) == 0 {
			return nil
		}
		ev := args[0]
		if ev.Get("defaultPrevented").Truthy() {
			return nil
		}
		// Only a plain left-click navigates in-app; a modified or middle click
		// is the user's explicit "open in a new tab/window".
		if b := ev.Get("button"); b.Type() == js.TypeNumber && b.Int() != 0 {
			return nil
		}
		if ev.Get("metaKey").Truthy() || ev.Get("ctrlKey").Truthy() ||
			ev.Get("shiftKey").Truthy() || ev.Get("altKey").Truthy() {
			return nil
		}
		a := spaClosestAnchor(ev.Get("target"))
		if !a.Truthy() {
			return nil
		}
		// Explicit escapes to a real browser navigation.
		if spaHasAttr(a, "sky-external") || spaHasAttr(a, "download") {
			return nil
		}
		if t := a.Call("getAttribute", "target"); t.Type() == js.TypeString && t.String() == "_blank" {
			return nil
		}
		href := a.Call("getAttribute", "href")
		if href.Type() != js.TypeString {
			return nil
		}
		h := href.String()
		// Empty, in-page fragment, or a non-navigation scheme (mailto:/tel:) —
		// leave it to the browser.
		if h == "" || strings.HasPrefix(h, "#") {
			return nil
		}
		// Same-origin only: compare the anchor's resolved origin to location's.
		// (A relative href resolves against the document base, so its .origin is
		// the app's origin.)
		loc := js.Global().Get("location")
		if ao := a.Get("origin"); ao.Type() == js.TypeString && loc.Truthy() {
			if lo := loc.Get("origin"); lo.Type() == js.TypeString && ao.String() != lo.String() {
				return nil
			}
		}
		path := "/"
		if p := a.Get("pathname"); p.Type() == js.TypeString && p.String() != "" {
			path = p.String()
		}
		// A path the client has no route for (a server route, a runtime path, a
		// static file) is the server's: let the browser load it (H-3).
		if spaLinkIsServerPath(spaRoutes, spaServerRoutes, path) {
			return nil
		}
		// The decision above reads only the event and the route tables (set
		// once at boot), so the browser's default is prevented now, inside
		// the callback. The navigation is a TEA entry (spa_after_idle.go).
		ev.Call("preventDefault")
		spaAfterIdle.entry(func() {
			if hist := js.Global().Get("history"); hist.Truthy() {
				hist.Call("pushState", js.Null(), "", h)
			}
			spaNavigate(path)
		})
		return nil
	})
	doc.Call("addEventListener", "click", clickFn)

	popFn := js.FuncOf(func(this js.Value, args []js.Value) any {
		StackGuard()
		path := spaCurrentPath()
		spaAfterIdle.entry(func() { spaNavigate(path) })
		return nil
	})
	// popstate is a window/global event; js.Global() is the browser window.
	js.Global().Call("addEventListener", "popstate", popFn)
}

// spaNavApply moves the address bar for a Std.Nav command. A path or query
// change routes exactly like an in-app link click (spaNavigate: the route,
// then `onNavigate` or a render); a fragment-only change moves no page and is
// delivered to `Sub.onFragment`, as a `hashchange` would be (the History API
// fires none). A URL off this site is refused with a classified error.
func spaNavApply(nc navCmd) {
	StackGuard()
	refuse := func(why string) {
		if c := js.Global().Get("console"); c.Truthy() {
			c.Call("error", "[sky.spa] "+navRejectedMessage(nc, why)+" ("+navRejectedClass+")")
		}
	}
	if why := navTargetError(nc.URL); why != "" {
		refuse(why)
		return
	}
	loc := js.Global().Get("location")
	hist := js.Global().Get("history")
	if !loc.Truthy() || !hist.Truthy() {
		return
	}
	var u js.Value
	func() {
		defer func() {
			if recover() != nil {
				u = js.Undefined()
			}
		}()
		u = js.Global().Get("URL").New(nc.URL, loc.Get("href"))
	}()
	if !u.Truthy() || u.Get("origin").String() != loc.Get("origin").String() {
		refuse("it does not resolve to this site")
		return
	}
	path, search, hash := u.Get("pathname").String(), u.Get("search").String(), u.Get("hash").String()
	target := path + search
	if len(hash) > 1 {
		target += hash
	}
	oldPath, oldSearch, oldHash := loc.Get("pathname").String(), loc.Get("search").String(), loc.Get("hash").String()
	// A path the client does not route is the server's (H-3): load it, as the
	// same link would.
	if len(spaRoutes) > 0 && (path != oldPath || search != oldSearch) && spaLinkIsServerPath(spaRoutes, spaServerRoutes, path) {
		if nc.Replace {
			loc.Call("replace", target)
		} else {
			loc.Call("assign", target)
		}
		return
	}
	if nc.Replace {
		hist.Call("replaceState", hist.Get("state"), "", target)
	} else {
		hist.Call("pushState", js.Null(), "", target)
	}
	if path != oldPath || search != oldSearch {
		spaNavigate(path)
		return
	}
	if loc.Get("hash").String() != oldHash {
		spaDeliverFragment(false)
	}
}

// spaHasAttr reports whether el has attribute name (guarding hasAttribute's
// presence for non-element nodes).
func spaHasAttr(el js.Value, name string) bool {
	if el.Get("hasAttribute").Type() != js.TypeFunction {
		return false
	}
	return el.Call("hasAttribute", name).Truthy()
}

// spaClosestAnchor walks up from node to the nearest <a> ancestor (inclusive),
// or Undefined when there is none — so a click on a <span> inside a link still
// resolves to the link.
func spaClosestAnchor(node js.Value) js.Value {
	for node.Truthy() {
		if tn := node.Get("tagName"); tn.Type() == js.TypeString && tn.String() == "A" {
			return node
		}
		node = node.Get("parentNode")
	}
	return js.Undefined()
}

// step is the TEA transition: msg -> pure update -> re-render -> interpret Cmd
// -> reconcile subscriptions. Every event reaches it through the scheduler
// (spaDispatch -> spaSch.dispatch): DOM handlers, async Cmd.perform
// completions, Sub.every timer ticks, pushed topic frames and RPC results, so
// each Msg runs once, in arrival order, and the model mutation + render +
// effect + subscription reconciliation always happen together.
func step(msg any) {
	StackGuard()
	spaAfterIdle.enter()
	defer spaAfterIdle.leave()
	if spaStepProfiling {
		previous := spaActiveStepMetrics
		spaActiveStepMetrics = &spaStepMetrics{}
		defer func() {
			spaProfilePublish(spaActiveStepMetrics)
			spaActiveStepMetrics = previous
		}()
	}
	// The whole transition runs under the portable panic guard (spa_step.go):
	// Sky.Live's server dispatch recovers a panicking update/view to a 500 and
	// the session survives; this gives the wasm client the same net on its
	// PRIMARY (click/keystroke) path. A classified panic (DivisionByZero from
	// `10.0 / 0.0`, an rt.Coerce panic) from the user's update or view no longer
	// kills the Go/wasm instance and white-screens the app — the last good model
	// is kept, the panic is logged with a [sky.spa] prefix, and the next event
	// still dispatches. The perform / timer / topic paths already recover; this
	// closes the primary path.
	prevModel := spaModel
	spaModel = spaTransition(
		msg, spaModel,
		spaGuardedStep,
		func(model any) {
			spaModel = model
			renderCurrent()
		},
		func(cmd any) {
			started := spaProfileBeginPhase()
			defer spaProfileEndPhase(started, spaProfilePost)
			// A msg-driven render is the programmatic-Navigate case: the address
			// bar still shows the previous page, so a [data-sky-path] change here
			// is a real, Back-able navigation (push=true), mirroring Sky.Live's
			// SSE-patch __skyRunPaths(document, true). The path-match guard makes
			// it a no-op for a non-navigating msg (a timer tick, a form
			// keystroke). Scroll to top only when the path actually moved.
			spaSyncURLFromDOM(true)
			spaScrollOnNavigate()
			interpretCmd(asCmdT(cmd), spaDispatch)
			reconcileSubs()
		},
		spaReportPanic,
	)
	// Client scratch-state persistence (P2). AFTER the transition so the WHOLE
	// new model is written to localStorage for the next reload/relaunch; and when
	// a protected (session) field went set -> cleared this step, POST the P3
	// sign-out endpoint to clear the httpOnly cookie the client JS cannot clear.
	// Guarded (spa_persist_wasm.go): a codec panic or a storage throw never kills
	// the instance. Runs outside spaTransition's guard, so it has its own.
	spaPersistAfterStep(prevModel, spaModel)
}

// spaGuardedStep is update behind the client guard (Spa.withGuard): a rejected
// Msg keeps the model, runs no Cmd, and is reported on the console.
func spaGuardedStep(msg, model any) SkyTuple2 {
	StackGuard()
	started := spaProfileBeginPhase()
	defer spaProfileEndPhase(started, spaProfileUpdate)
	pair, rejected, reason := spaGuardedUpdate(spaGuard, spaUpdate, msg, model)
	if rejected {
		if c := js.Global().Get("console"); c.Truthy() {
			c.Call("warn", "[sky.spa] guard rejected a Msg; model kept:", fmt.Sprintf("%v", stackShallow(reason)))
		}
	}
	return pair
}

// spaRpcNonce is a per-page-load random prefix for RPC request ids, so ids from
// two tabs or two reloads never collide in the backend's dedupe cache.
func spaRpcNonce() string {
	if c := js.Global().Get("crypto"); c.Truthy() {
		if f := c.Get("randomUUID"); f.Type() == js.TypeFunction {
			if v := c.Call("randomUUID"); v.Type() == js.TypeString {
				return v.String()
			}
		}
	}
	m := js.Global().Get("Math")
	d := js.Global().Get("Date")
	return fmt.Sprintf("%x-%x", int64(m.Call("random").Float()*1e15), int64(d.Call("now").Float()))
}

// spaAsList reads a Sky List value as a Go slice (nil for anything else).
func spaAsList(v any) []any {
	if l, ok := v.([]any); ok {
		return l
	}
	return AsList(v)
}

// The browser side of the portable perform / RPC delivery (spa_perform.go):
// the console sink and the connection overlay. The hooks are called inside a
// TEA entry (spaPerform's and spaRpcSend's delivery), never from a bare
// goroutine.
func init() {
	spaConsoleError = func(args ...any) {
		if c := js.Global().Get("console"); c.Truthy() {
			c.Call("error", args...)
		}
	}
	spaRetryHook = spaShowRetryOverlay
	spaOkHook = spaHideRetryOverlayIfIdle
}

// spaRpcSend runs one RPC (on its own goroutine: the fetch blocks it, not the
// browser event loop) and delivers its result Msg to the scheduler
// (spaRpcDeliver, spa_perform.go). A network failure keeps the RPC in flight
// and arms the Retry overlay to re-send the SAME request (same request id, so
// the backend's dedupe cache answers a request it already ran); the failure is
// reported to the app at once.
func spaRpcSend(j *spaRpcJob) {
	StackGuard()
	spaFetchTick = 0 // an RPC is attributed by its job (spaSched.issue), not here
	// The request runs outside the TEA loop (the fetch blocks); the answer is
	// one entry of the loop, so an answer at a guard's yield inside a step
	// waits for it (spa_after_idle.go).
	result := spaRunRpcTask(j)
	spaAfterIdle.entry(func() {
		spaRpcDeliver(spaSch, j, result, step, func() { spaRpcSend(j) })
	})
}

// spaReportPanic is the js sink spaTransition (and dispatchEvent) report a
// recovered panic through: a loud, greppable console.error with a [sky.spa]
// prefix, mirroring the message the perform / timer / topic recovers already
// emit. Keeping the log here (not in spa_step.go) keeps the guard core
// build-tag-free and host-testable.
// spaReportFormDecodeError reports a dropped form submit (form_decode.go),
// the Sky.Spa counterpart of the Sky.Live FormDecode log line.
func spaReportFormDecodeError(e *FormDecodeError) {
	if c := js.Global().Get("console"); c.Truthy() {
		c.Call("error",
			"[sky.spa] form submit decode error (FormDecode); the submit is dropped:",
			e.Error())
	}
}

func spaReportPanic(stage string, r any) {
	if c := js.Global().Get("console"); c.Truthy() {
		c.Call("error",
			"[sky.spa] "+stage+" panicked; kept last good model, instance still alive:",
			fmt.Sprintf("%v", stackShallow(r)))
	}
}

// renderCurrent runs view(model) -> Html -> VNode and paints it to the DOM.
// The FIRST render is a full mount; every subsequent render diffs against the
// previous tree (diffTrees) and applies only the resulting patches, so DOM node
// identity — and therefore a focused input's focus/caret/uncommitted value — is
// preserved across updates.
// spaScrollCommands belongs to this browser app. Each completed normal paint
// supersedes older held-frame commands; select catch-up continues the latest.
var spaScrollCommands spaScrollQueue

func renderCurrent() { renderCurrentWithScroll(false) }

func renderCurrentWithScroll(continuation bool) {
	// The <html> attributes follow the model: computed once per render, and
	// applied only when they differ from the set applied last.
	defer spaApplyDocument()
	painted, held := false, false
	defer func() {
		if !painted {
			spaScrollCommands.cancel()
		}
	}()
	started := spaProfileBeginPhase()
	app := spaViewMemoState
	if app == nil {
		app = newSpaViewMemoApp(SpaFns{View: spaView})
	}
	app.render(spaModel, spaStepReference, func(html any) {
		spaProfileEndPhase(started, spaProfileView)
		started = spaProfileBeginPhase()
		vn := HtmlToVNode(html)
		spaProfileEndPhase(started, spaProfileVNode)
		started = spaProfileBeginPhase()
		assignSkyIDs(&vn, "r")
		// Parity with the server (HtmlRenderWithHandlers): hoist media-query /
		// pseudo-class (:hover/:focus) / transition / animation markers into scoped
		// <style> children. Without this pass `Ui.breakpoint` / `Ui.onPseudo` etc.
		// are INERT in the wasm client (their data-sky-mq/pc markers are never
		// consumed) — responsive + hover styling silently do nothing.
		applyStyleInjections(&vn)
		spaProfileEndPhase(started, spaProfileStyle)
		started = spaProfileBeginPhase()
		defer spaProfileEndPhase(started, spaProfilePatch)
		if spaPrev == nil {
			// SSR first paint (design §4.4): when the mount was server-rendered
			// (data-sky-ssr) AND the freshly-computed tree is provably hydratable,
			// ATTACH handlers to the existing server DOM in place instead of wiping +
			// rebuilding — preserving node identity so there is no flash. Otherwise
			// (no SSR, or a server DOM that spaCanHydrate refused) fall back
			// to today's full spaMount, which is always correct.
			// What the user typed before the client was live is read first:
			// the paint sets every control from the model (spa_pretyped.go).
			spaCapturePretyped(spaRoot)
			if spaShouldHydrate(spaRoot, vn) {
				spaHydrate(spaRoot, vn)
			} else {
				spaMount(spaRoot, vn)
			}
			spaRestorePretyped(spaRoot)
			// Every listener is bound: widget events held until now go out.
			spaIslandHostReady()
		} else {
			// clientState tells diffTrees what the focused input actually shows
			// right now, so it skips emitting a value patch that would only
			// re-assert (and caret-reset) the user's own in-flight typing. This is
			// what keeps the typing case a MINIMAL patch set.
			//
			// spaPlanRender also holds back the patches that would close an open
			// <select>'s picker, and returns the tree the DOM really holds after
			// the rest: the new tree, with each held region keeping its old
			// subtree. That tree is what spaPrev records, so the next render once
			// the select is closed re-sends what was held. Recording &vn here
			// lost those patches for good.
			spaInstallSelectTracker()
			NativeInstallCaretTracker()
			plan := spaPlanRender(spaPrev, &vn, snapshotFocusedInput(), spaCurrentSelect())
			// While a control's own input Msgs wait behind a hold RPC, the model
			// is behind what the control shows: leave its value alone until they
			// have run (spa_typing.go).
			plan.Apply = spaKeepTyped(plan.Apply, spaTypingIDs())
			missing := spaApplyPatches(plan.Apply, spaPrev, &vn)
			spaNoteHeld(plan)
			spaResyncMissing(missing, *plan.DOM)
			// The diff compares handlers by constructor name, so a payload-only
			// change emits no patch and no rebind. Refresh every element's handler
			// slot from the recorded tree so its listener dispatches the CURRENT
			// payload (a held region keeps the handlers its DOM was built with).
			spaNodeHandlers.refresh(plan.DOM)
			spaPrev = plan.DOM
			painted, held = true, plan.Held != 0
			return
		}
		spaInstallSelectTracker()
		NativeInstallCaretTracker()
		spaPrev = &vn
		painted = true
	})
	if painted {
		spaScrollCommands.committedBrowser(held, continuation, func(c cmdT) { interpretCmd(c, spaDispatch) })
	}
}

// spaReplayHeldInput runs once the client has hydrated and every handler is
// attached. It does three things, in this order:
//  1. It sends the controls the user changed before the client was live their
//     events (spa_pretyped.go), so the app's update sees that input.
//  2. It removes `<html data-sky-hydrating>`. The page is now live and its
//     model holds what the user typed, so a person or a test that waits for
//     the marker to go reads an up-to-date page. A failure in step 1 still
//     removes it: the page is never left locked.
//  3. It calls the boot loader's `__skyHydrated` (spa_boot.go), which submits
//     a form held during hydration through the app. That comes after step 2,
//     because the loader holds every submit while the marker is set.
//
// A page without the loader (no such function) skips step 3.
func spaReplayHeldInput() {
	defer func() {
		if r := recover(); r != nil {
			spaReportPanic("replay held input", r)
		}
	}()
	func() {
		defer func() {
			if r := recover(); r != nil {
				spaReportPanic("replay typed input", r)
			}
		}()
		spaReplayPretyped(spaRoot)
	}()
	spaClearHydratingMarker()
	fn := js.Global().Get("__skyHydrated")
	if fn.Type() != js.TypeFunction {
		return
	}
	fn.Invoke()
}

// spaClearHydratingMarker removes the `data-sky-hydrating` attribute the SSR page
// (and the static shell) sets on `<html>` for the first-paint loading affordance.
// Called once the client has rendered/hydrated and all handlers are attached, so
// the progress cursor + top bar disappear and interaction is live. Best-effort: a
// missing documentElement (never, in a browser) is a silent no-op.
func spaClearHydratingMarker() {
	doc := js.Global().Get("document")
	if !doc.Truthy() {
		return
	}
	root := doc.Get("documentElement")
	if root.Truthy() {
		root.Call("removeAttribute", "data-sky-hydrating")
	}
}

// spaSyncURLFromDOM scans the freshly-rendered view for `[data-sky-path]` /
// `[data-sky-query]` markers and syncs the browser address bar to them via the
// History API — the wasm counterpart of Sky.Live's injected __skyRunPaths
// (live.go). It is the missing half of client routing: the Spa route table maps
// URL→Page (deep-link / popstate / intercepted <a href> click), and this maps
// Page→URL for a MODEL-DRIVEN navigation (an `onClick (Navigate …)` Msg), which
// otherwise updated content but left the URL stale.
//
// `push` is the caller's history intent, identical to __skyRunPaths' second arg:
//   - true  — a msg-driven render (`step`): the address bar still shows the
//     previous page, so a path change is a real, Back-able navigation (pushState).
//   - false — mount / popstate / an intercepted click: the correct URL is already
//     in the bar, so reconcile with replaceState only, never minting a second
//     entry (which would make Back need two presses per page).
//
// The per-marker DECISION is the portable spaPathSyncOp / spaQuerySyncOp (see
// spa_urlsync.go); this function only reads the DOM + location and applies the
// resulting History op. location is re-read after each applied op so a following
// marker sees the updated bar — matching __skyRunPaths, which reads location.*
// live inside its loop. A route-less app (a counter) whose view has no markers
// simply gets an empty query set, so this is a safe no-op there.
func spaSyncURLFromDOM(push bool) {
	StackGuard()
	if !spaRoot.Truthy() {
		return
	}
	loc := js.Global().Get("location")
	hist := js.Global().Get("history")
	if !loc.Truthy() || !hist.Truthy() {
		return
	}
	readLoc := func() (string, string) {
		path := "/"
		if p := loc.Get("pathname"); p.Type() == js.TypeString && p.String() != "" {
			path = p.String()
		}
		search := ""
		if s := loc.Get("search"); s.Type() == js.TypeString {
			search = s.String()
		}
		return path, search
	}
	apply := func(op spaURLOp) {
		switch op.kind {
		case "push":
			hist.Call("pushState", js.Null(), "", op.url)
		case "replace":
			hist.Call("replaceState", js.Null(), "", op.url)
		}
	}

	pels := spaRoot.Call("querySelectorAll", "[data-sky-path]")
	for i := 0; i < pels.Length(); i++ {
		pv := pels.Index(i).Call("getAttribute", "data-sky-path")
		if pv.Type() != js.TypeString || pv.String() == "" {
			continue
		}
		curPath, curSearch := readLoc()
		apply(spaPathSyncOp(pv.String(), curPath, curSearch, push))
	}

	qels := spaRoot.Call("querySelectorAll", "[data-sky-query]")
	for j := 0; j < qels.Length(); j++ {
		q := ""
		if qv := qels.Index(j).Call("getAttribute", "data-sky-query"); qv.Type() == js.TypeString {
			q = qv.String()
		}
		curPath, curSearch := readLoc()
		apply(spaQuerySyncOp(q, curPath, curSearch))
	}
}

// spaScrollOnNavigate scrolls the new page to the top when the URL pathname
// changed since the last settled render, and leaves scroll untouched otherwise —
// the wasm counterpart of live.go's `if (__skyDidNavigate()) window.scrollTo(0,0)`.
// Call it AFTER spaSyncURLFromDOM so the pathname compared is the post-sync one
// (a model-driven Navigate has just pushed the new URL). A same-page update (a
// timer tick, a filter change that keeps the path) is a no-op.
func spaScrollOnNavigate() {
	loc := js.Global().Get("location")
	if !loc.Truthy() {
		return
	}
	cur := "/"
	if p := loc.Get("pathname"); p.Type() == js.TypeString && p.String() != "" {
		cur = p.String()
	}
	if cur != spaLastSettledPath {
		spaLastSettledPath = cur
		if w := js.Global(); w.Truthy() {
			w.Call("scrollTo", 0, 0)
		}
	}
}

// spaTypingIDs returns the sky-ids the DOM gives now to the controls whose
// input Msgs wait in the scheduler queue (nil when none wait).
func spaTypingIDs() map[string]bool {
	if spaSch == nil {
		return nil
	}
	var ids map[string]bool
	for _, src := range spaSch.typingSources() {
		el, ok := src.(js.Value)
		if !ok || el.Type() != js.TypeObject {
			continue
		}
		if s := el.Call("getAttribute", "sky-id"); s.Type() == js.TypeString && s.String() != "" {
			if ids == nil {
				ids = map[string]bool{}
			}
			ids[s.String()] = true
		}
	}
	return ids
}

// snapshotFocusedInput reports the currently-focused form field's live DOM
// value keyed by its sky-id (or nil when nothing input-like is focused). Fed to
// diffTrees as clientState for input-authority alignment.
func snapshotFocusedInput() map[string]string {
	active := js.Global().Get("document").Get("activeElement")
	if !active.Truthy() {
		return nil
	}
	if t := active.Get("tagName"); t.Type() != js.TypeString {
		return nil
	} else {
		switch t.String() {
		case "INPUT", "TEXTAREA", "SELECT":
		default:
			return nil
		}
	}
	sid := active.Call("getAttribute", "sky-id")
	if sid.Type() != js.TypeString || sid.String() == "" {
		return nil
	}
	val := ""
	if v := active.Get("value"); v.Type() == js.TypeString {
		val = v.String()
	}
	return map[string]string{sid.String(): val}
}

// asCmdT narrows a Cmd value (tupleSecond of update's result) to cmdT. A
// well-typed Sky app always returns a Cmd here; anything else degrades to none.
func asCmdT(v any) cmdT {
	if c, ok := v.(cmdT); ok {
		return c
	}
	return cmdT{kind: "none"}
}

// asSubT narrows a Sub value to subT. A well-typed subscriptions function
// always returns a Sub; anything else degrades to none.
func asSubT(v any) subT {
	if s, ok := v.(subT); ok {
		return s
	}
	return subT{kind: "none"}
}

// interpretCmd is the wasm effect interpreter over the same cmdT value the
// server runs through runCmd. It replaces the server's goroutine + SSE + lock
// machinery with a per-perform goroutine that dispatches directly (no SSE, no
// lock) — cooperatively scheduled on wasm's single thread.
func interpretCmd(cmd cmdT, dispatch func(any)) {
	StackGuard()
	switch cmd.kind {
	case "", "none":
		return
	case "scrollRpcScope":
		// A source-bound mixed client residual/RPC batch captures authority
		// BEFORE its first effect; construction of the wrapper itself is pure.
		if spaSch != nil {
			spaSch.withScrollAuthority(func() { interpretCmd(asCmdT(cmd.payload), dispatch) })
		}
	case "batch":
		if spaIsReturnedScrolls(cmd) {
			if len(cmd.batch) == 0 {
				return
			}
			if spaSch != nil && !spaSch.allowReturnedScrolls() {
				return
			}
			origin := spaScrollCommands.authority
			// The private marker is consumed exactly once; defer ALL returned leaves
			// until their own render commits, then use the ordinary interpreter.
			cmd.payload = spaReturnedBrowserOrigin{authority: origin}
			spaScrollCommands.browserCommand(cmd, func(c cmdT) { interpretCmd(c, dispatch) })
			return
		}
		if origin, ok := cmd.payload.(spaReturnedBrowserOrigin); ok {
			if origin.authority != spaScrollCommands.authority {
				return
			}
			leaves := spaReturnedLeaves(cmd)
			if !spaReturnedHasNav(leaves) {
				// Scroll-only: the committed render runs them now, in order.
				for _, c := range leaves {
					interpretCmd(c, dispatch)
				}
				return
			}
			// A route change runs the TEA step again, so navigation runs once
			// the TEA loop is idle (spa_after_idle.go: a guard's yield on wasm
			// may run a goroutine inside this step). ONE piece of work runs
			// every leaf in batch order.
			spaAfterIdle.after(func() {
				StackGuard()
				spaRunReturnedInOrder(leaves, origin.authority, func() uint64 { return spaScrollCommands.authority }, func(c cmdT) {
					if nc, ok := navCmdOf(c); ok {
						spaNavApply(nc)
						return
					}
					interpretCmd(c, dispatch)
				})
			})
			return
		}
		for _, c := range cmd.batch {
			interpretCmd(asCmdT(c), dispatch)
		}
	case "perform":
		// Run each perform on its own cooperatively-scheduled goroutine (NOT
		// an OS thread — wasm is single-threaded). This is required, not
		// optional: typed codegen wraps the Task in rt.TaskCoerceT, which runs
		// the task and coerces its SYNCHRONOUS return to the declared result
		// type, so an async client effect (Http via fetch) must BLOCK inside
		// the task until the Promise settles and return a real Result (see
		// http_wasm.go). Blocking inline in the event handler would freeze the
		// browser event loop the fetch Promise needs; a goroutine's block
		// yields to that loop instead. A synchronous task (Time.now / Random)
		// simply returns immediately on its goroutine and dispatches. This
		// mirrors the server's `go runPerform` (live.go), minus the SSE/lock.
		// A perform started by a Sub.every tick carries the interval, so the
		// fetch it makes counts as tick-origin network work (spa_tick.go).
		//
		// The goroutine starts once the TEA loop is idle (spa_after_idle.go):
		// started at once, a guard's yield inside this step would run the
		// task in the middle of the step (a Native task reading a control
		// the render is patching). Its answer is an entry of its own.
		tick := spaSch.curTick
		task, toMsg := cmd.task, cmd.toMsg
		spaAfterIdle.after(func() {
			go func() {
				defer recoverGoroutine("Sky.Spa command task")
				spaFetchTick = tick
				performTask(task, toMsg, dispatch)
			}()
		})
	case "rpc":
		// An auto-split server-branch RPC (Spa.rpc / Spa.rpcHold): the request
		// was built from the model the Msg ran on, so it is sent now, and
		// several can be in flight. A hold RPC holds the Msg queue until it
		// answers (spa_rpcqueue.go).
		hold, dom := spaRpcHoldFlags(cmd.payload)
		// The job (and its hold) is registered now, inside the step; the send
		// starts once the TEA loop is idle, and the answer is an entry of its
		// own (spaRpcSend).
		j := spaSch.issueWithDOM(cmd.task, cmd.toMsg, hold, dom)
		spaAfterIdle.after(func() {
			go func() {
				defer recoverGoroutine("Sky.Spa RPC send")
				spaRpcSend(j)
			}()
		})
	case "followUps":
		// The Msgs a server branch's command produced on the backend (SPA-3):
		// the completions of its own Cmds. They run in order through the
		// client `update`, ahead of the Msgs that waited behind the branch.
		spaSch.dispatchFirst(spaAsList(cmd.payload), step)
	case "island":
		// Cmd.toIsland: straight to the island runtime (island_wasm.go).
		if ic, ok := islandCmdOf(cmd); ok {
			spaIslandCommand(ic)
		}
	case "scroll":
		// Rendering has completed synchronously. Only an actually held DOM
		// delays this frame's command; no goroutine or animation frame races it.
		if sc, ok := scrollCmdOf(cmd); ok {
			spaScrollCommands.command(sc, spaApplyScroll)
		}
	case "nav":
		// Std.Nav.pushUrl / replaceUrl (nav.go). Applied once the TEA loop
		// is idle, because a route change runs the TEA step again. Not a bare
		// goroutine: on wasm a guard's yield may run it inside this step
		// (spa_after_idle.go).
		if nc, ok := navCmdOf(cmd); ok {
			spaAfterIdle.after(func() { spaNavApply(nc) })
		}
	case "spaRpcFailed":
		// Spa.reportRpcFailure: the generated no-handler Applied<Msg> (Err e)
		// arm's loud report (spa_perform.go).
		spaReportRpcFailure(cmd.payload)
	case "spaError":
		if c := js.Global().Get("console"); c.Truthy() {
			c.Call("error", "[sky.spa] a server branch's follow-up could not be applied:",
				Basics_errorToStringT(cmd.payload))
		}
	case "publish", "publishNoEcho":
		// v1 DECISION: Cmd.publish / publishNoEcho are a documented no-op on
		// the Sky.Spa client. In-process pub/sub in Sky.Live fans a message
		// out across *sessions* (other users / tabs) via the server broker;
		// a Sky.Spa client is a single browser tab with no peer to deliver to
		// and no server session bus. Cross-tab / cross-user pub-sub is a
		// server concern (Std.Http.Server + a shared broker), not a client
		// one, so wiring an in-tab bus here would be surface with no consumer
		// in the single-tab TEA model. When the explicit server boundary
		// lands (P4), cross-client fan-out routes through it. See
		// docs/skyspa/v1-progress.md (P3 decisions).
	}
}

// performTask runs a Cmd.perform Task and dispatches toMsg(result). It runs on
// its own goroutine (see interpretCmd's "perform" arm) so an async task can
// BLOCK until it settles without freezing the browser event loop.
//
//   - A SYNCHRONOUS client task (pure code, Time.now, Random, Uuid — the
//     kernels compute a value immediately) returns a Sky Result at once.
//   - An ASYNCHRONOUS client task (Http via fetch, http_wasm.go) blocks the
//     goroutine on a channel the fetch Promise's .then/.catch fill, then
//     returns the settled Sky Result. Either way the task returns a real
//     `SkyResult` — which is what typed codegen's rt.TaskCoerceT requires.
//
// toMsg maps the Result to a Msg (its Ok/Err branch), and step dispatches it.
// A task that FAILS reports through the Result Err branch (the kernels return
// Err on failure; a fetch rejection maps to Err in fetchBlocking), never a
// silent drop. A panic escaping the task/toMsg is recovered and logged rather
// than killing the goroutine silently (mirrors the server's per-perform
// recover); it cannot be re-dispatched as a typed Msg, so it is reported.
func performTask(task, toMsg any, dispatch func(any)) {
	spaPerform(task, toMsg, dispatch) // spa_perform.go: delivery + panic recovery
}

// reconcileSubs evaluates subscriptions(model) and reconciles the active
// Sub.every timers against the desired set: it starts intervals that are newly
// desired, stops intervals that are no longer desired (clearInterval + release
// the callback), and leaves unchanged intervals running (updating only the msg
// they dispatch). Called after every dispatch and once at startup — mirrors the
// server's setupSubscriptions, minus the goroutine/SSE machinery.
//
// Reconciliation identity is the interval in ms: two Sub.every with the same
// interval are the same timer. Unlike the server (which honours ONE Sub.every
// per dispatch), the client honours any number of distinct intervals.
//
// "subscribeTopic" leaves are ALSO reconciled here (identity = the topic
// string): each opens an EventSource to the auto-split backend's
// `/_sky/sub?topic=<topic>` push endpoint (openTopic). "subscribeWebSocket"
// leaves attach to the client's own browser sockets (websocket_wasm.go). The
// Sub kind "stream" is not wired on the client.
func reconcileSubs() {
	StackGuard()
	desired := map[int]any{}          // interval ms -> msg (last-write-wins per interval)
	desiredTopics := map[string]any{} // topic -> toMsg (last-write-wins per topic)
	root := subT{kind: "none"}
	spaFragmentToMsg = nil
	spaConnToMsg = nil
	if spaSubs != nil {
		root = asSubT(spaSubs(spaModel))
		collectEvery(root, desired)
		collectTopics(root, desiredTopics)
		spaFragmentToMsg = fragmentToMsg(root)
		spaConnToMsg = connectionToMsg(root)
	}
	spaReconcileWindowSubs(root)
	if spaFragmentToMsg != nil && !spaFragmentListens {
		spaFragmentListens = true
		spaFragmentListener = js.FuncOf(func(this js.Value, args []js.Value) any {
			StackGuard()
			spaAfterIdle.entry(func() { spaDeliverFragment(false) })
			return nil
		})
		js.Global().Call("addEventListener", "hashchange", spaFragmentListener)
	}
	// WebSocket Subs (WebSocket.onOpen / onMessage / onClose / onError) on the
	// client's own sockets (websocket_wasm.go).
	wsReconcileSubs(root)

	// Stop intervals no longer desired.
	for ms, t := range spaTimers {
		if _, keep := desired[ms]; !keep {
			stopTimer(ms, t)
		}
	}
	// Start new intervals; refresh the msg on ones already running.
	for ms, msg := range desired {
		if t, ok := spaTimers[ms]; ok {
			t.msg = msg
			continue
		}
		startTimer(ms, msg)
	}

	// Close topic subscriptions no longer desired.
	for topic, sub := range spaTopics {
		if _, keep := desiredTopics[topic]; !keep {
			closeTopic(topic, sub)
		}
	}
	// Open new topic subscriptions; refresh the decoder on ones already open.
	for topic, toMsg := range desiredTopics {
		if sub, ok := spaTopics[topic]; ok {
			sub.toMsg = toMsg
			continue
		}
		openTopic(topic, toMsg)
	}
}

// spaReconcileWindowSubs records the app's Sub.onBreakpoint, Sub.viewport
// and Sub.onQuery leaves (sub_viewport.go) and installs the `resize` /
// `popstate` listener the first time a leaf appears. One `resize` listener
// serves both window leaves: the breakpoint is checked at once, the width
// after the resize settles. A leaf that appears, or whose widths change,
// after load gets its first value from a check run after the current step.
func spaReconcileWindowSubs(root subT) {
	StackGuard()
	prevWidths := breakpointsHeader(spaBreakpointWidths)
	hadQuery := spaQueryToMsg != nil
	hadViewport := spaViewportToMsg != nil
	toMsg, widths, _ := breakpointLeaf(root)
	spaBreakpointToMsg, spaBreakpointWidths = toMsg, widths
	spaViewportToMsg = viewportToMsg(root)
	spaQueryToMsg = queryToMsg(root)
	if (spaBreakpointToMsg != nil || spaViewportToMsg != nil) && !spaResizeListens {
		spaResizeListens = true
		js.Global().Call("addEventListener", "resize", js.FuncOf(func(this js.Value, args []js.Value) any {
			StackGuard()
			spaAfterIdle.entry(func() {
				spaDeliverBreakpoint()
				spaScheduleViewport()
			})
			return nil
		}))
	}
	if spaQueryToMsg != nil && !spaQueryPopListens {
		spaQueryPopListens = true
		js.Global().Call("addEventListener", "popstate", js.FuncOf(func(this js.Value, args []js.Value) any {
			StackGuard()
			spaAfterIdle.entry(spaDeliverQuery)
			return nil
		}))
	}
	widthsChanged := spaBreakpointToMsg != nil && breakpointsHeader(widths) != prevWidths
	queryAppeared := spaQueryToMsg != nil && !hadQuery
	viewportAppeared := spaViewportToMsg != nil && !hadViewport
	if (widthsChanged || queryAppeared || viewportAppeared) && spaBooted {
		if widthsChanged {
			spaBreakpointSent = false
		}
		if viewportAppeared {
			spaViewportSent = false
		}
		if !spaWindowCheckSet {
			spaWindowCheckSet = true
			spaWindowCheck = js.FuncOf(func(this js.Value, args []js.Value) any {
				StackGuard()
				spaAfterIdle.entry(func() {
					spaDeliverBreakpoint()
					spaDeliverViewport()
					spaDeliverQuery()
				})
				return nil
			})
		}
		js.Global().Call("setTimeout", spaWindowCheck, 0)
	}
}

// spaDeliverBreakpoint dispatches the viewport's breakpoint to the app's
// Sub.onBreakpoint leaf when it differs from the one last delivered.
func spaDeliverBreakpoint() {
	StackGuard()
	toMsg := spaBreakpointToMsg
	if toMsg == nil {
		return
	}
	w := 0
	if v := js.Global().Get("innerWidth"); v.Type() == js.TypeNumber {
		w = v.Int()
	}
	b := breakpointOf(w, spaBreakpointWidths)
	if spaBreakpointSent && b == spaBreakpointLast {
		return
	}
	spaBreakpointSent, spaBreakpointLast = true, b
	spaDispatch(sky_call(toMsg, b))
}

// spaScheduleViewport restarts the 150 ms settle timer of the Sub.viewport
// leaf: a burst of resize events delivers one width, after the last event.
func spaScheduleViewport() {
	StackGuard()
	if spaViewportToMsg == nil {
		return
	}
	if !spaViewportSettleOK {
		spaViewportSettleOK = true
		spaViewportSettle = js.FuncOf(func(this js.Value, args []js.Value) any {
			StackGuard()
			spaAfterIdle.entry(func() {
				spaViewportTimer = js.Undefined()
				spaDeliverViewport()
			})
			return nil
		})
	}
	if spaViewportTimer.Type() == js.TypeNumber {
		js.Global().Call("clearTimeout", spaViewportTimer)
	}
	spaViewportTimer = js.Global().Call("setTimeout", spaViewportSettle, 150)
}

// spaDeliverViewport dispatches the viewport width (CSS pixels) to the app's
// Sub.viewport leaf when it differs from the width last delivered.
func spaDeliverViewport() {
	StackGuard()
	toMsg := spaViewportToMsg
	if toMsg == nil {
		return
	}
	w := 0
	if v := js.Global().Get("innerWidth"); v.Type() == js.TypeNumber {
		w = viewportWidthOf(v.Float())
	}
	if spaViewportSent && w == spaViewportLast {
		return
	}
	spaViewportSent, spaViewportLast = true, w
	spaDispatch(sky_call(toMsg, w))
}

// spaDeliverQuery dispatches the parsed query string to the app's Sub.onQuery
// leaf when it differs from the one last delivered (at load: when it is not
// empty).
func spaDeliverQuery() {
	StackGuard()
	toMsg := spaQueryToMsg
	if toMsg == nil {
		return
	}
	q := strings.TrimPrefix(js.Global().Get("location").Get("search").String(), "?")
	if q == spaLastQuery {
		return
	}
	spaLastQuery = q
	spaDispatch(sky_call(toMsg, queryDict(q)))
}

// spaDeliverFragment dispatches the URL fragment to the app's Sub.onFragment
// leaf (sub_fragment.go). At boot (`atLoad`) only a non-empty fragment is
// delivered, as Sky.Live's client does; on a `hashchange` every value is,
// including "" when the fragment was removed.
func spaDeliverFragment(atLoad bool) {
	StackGuard()
	toMsg := spaFragmentToMsg
	if toMsg == nil {
		return
	}
	frag := fragmentOf(js.Global().Get("location").Get("hash").String())
	if atLoad && frag == "" {
		return
	}
	// Through the Msg queue like every other Sub (it once stepped directly,
	// past the queue and its holds).
	spaDispatch(sky_call(toMsg, frag))
}

// collectTopics flattens a Sub tree into the topic->toMsg map, recursing through
// Sub.batch. Mirrors collectEvery for the "subscribeTopic" leaf. An empty topic
// is ignored (nothing to connect to).
func collectTopics(s subT, out map[string]any) {
	StackGuard()
	switch s.kind {
	case "subscribeTopic":
		if s.topic != "" {
			// last-write-wins for a repeated topic; the decoder keeps its
			// payload-kind tag (topic_decode.go).
			out[s.topic] = TypedTopicDecoder(s.payloadKind, s.toMsg)
		}
	case "batch":
		for _, c := range s.batch {
			collectTopics(asSubT(c), out)
		}
	}
}

// openTopic opens an EventSource to the auto-split backend's SSE push endpoint
// for `topic` and wires each `data:` frame back into the TEA loop. The frame
// body is JSON (the server marshals the published payload); it is decoded to the
// Sky `any` value the user's `toMsg` decoder expects — `sky_call(toMsg, payload)`
// yields the Msg, and `step` runs update + render + effects + re-reconcile.
//
// Same-origin: the client only ever talks to its own backend, so the endpoint
// is a bare absolute path (no CORS). Reconciliation identity is the topic
// string (see reconcileSubs).
func openTopic(topic string, toMsg any) {
	StackGuard()
	esCtor := js.Global().Get("EventSource")
	if esCtor.Type() != js.TypeFunction {
		logEmit(logLevelError, "error",
			"Sky.Spa Sub.subscribeTopic: EventSource is unavailable in this runtime", map[string]any{
				"topic": topic,
			})
		return
	}
	sub := &spaTopicSub{toMsg: toMsg}
	sub.es = esCtor.New("/_sky/sub?topic=" + jsEncodeURIComponent(topic))
	sub.onMsg = js.FuncOf(func(this js.Value, args []js.Value) any {
		StackGuard()
		// The frame is captured now; decoding it with the Sub's current
		// decoder and dispatching it is a TEA entry (spa_after_idle.go).
		var data js.Value
		tags := ""
		if len(args) > 0 {
			data = args[0].Get("data")
			// v0.33.0 P3: the frame's `id:` line carries the tags of the
			// signed values the client's arms store from this push
			// (spa_push.go, Spa_streamTopicSigned).
			if id := args[0].Get("lastEventId"); id.Type() == js.TypeString {
				tags = id.String()
			}
		}
		spaAfterIdle.entry(func() { spaTopicFrame(topic, sub, data, tags) })
		return nil
	})
	sub.es.Call("addEventListener", "message", sub.onMsg)
	spaTopics[topic] = sub
}

// spaTopicFrame decodes one EventSource frame of topic and dispatches its Msg.
func spaTopicFrame(topic string, sub *spaTopicSub, data js.Value, tags string) {
	defer func() {
		if r := recover(); r != nil {
			logEmit(logLevelError, "error",
				"Sky.Spa Sub.subscribeTopic: frame handling panicked", map[string]any{
					"panic": fmt.Sprintf("%v", stackShallow(r)),
					"topic": topic,
				})
		}
	}()
	StackGuard()
	// A frame that waited for the loop while the Sub was closed is dropped.
	if spaTopics[topic] != sub || data.Type() != js.TypeString {
		return
	}
	payload := spaDecodeSSEData(data.String())
	msg, derr := decodeTopicPayload(topic, sub.toMsg, payload)
	if derr != nil {
		logEmit(logLevelError, "error",
			"Sky.Spa Sub.subscribeTopic: pub/sub decode error (TopicDecode); the event is dropped", map[string]any{
				"topic":  topic,
				"reason": derr.Reason,
			})
		return
	}
	if tags != "" {
		spaTrustClient.answer("", tags)
	}
	spaDispatch(msg)
}

// closeTopic tears down a topic EventSource and releases its callback.
func closeTopic(topic string, sub *spaTopicSub) {
	if sub.es.Truthy() {
		sub.es.Call("close")
	}
	sub.onMsg.Release()
	delete(spaTopics, topic)
}

// spaDecodeSSEData turns an SSE `data:` frame body (JSON text) into the Sky `any`
// value a subscribeTopic `toMsg` decoder consumes — the client counterpart of
// the raw in-process payload Sky.Live hands `toMsg`. Decoding via the browser's
// JSON.parse (not encoding/json) keeps this reflect-free and matches the wire
// exactly; a JSON number that is integral becomes a Go `int` (so an `Int` Msg
// arg is not handed a float). This is structural JSON→Sky decoding, NOT a `.(T)`
// assertion: the value's Sky shape is reconstructed, not coerced.
func spaDecodeSSEData(raw string) any {
	jsonObj := js.Global().Get("JSON")
	if jsonObj.Type() != js.TypeObject {
		return raw
	}
	// JSON.parse can throw on malformed input; guard so a bad frame is dropped
	// rather than killing the message callback.
	defer func() { _ = recover() }()
	return jsValueToSky(jsonObj.Call("parse", raw))
}

// jsValueToSky converts a parsed JS value into the Sky `any` representation the
// runtime uses (int/float64/string/bool, []any for arrays, map[string]any for
// objects, nil for null/undefined). Integral numbers map to int.
func jsValueToSky(v js.Value) any {
	StackGuard()
	switch v.Type() {
	case js.TypeNumber:
		f := v.Float()
		if f == float64(int(f)) {
			return int(f)
		}
		return f
	case js.TypeString:
		return v.String()
	case js.TypeBoolean:
		return v.Bool()
	case js.TypeObject:
		if v.InstanceOf(js.Global().Get("Array")) {
			n := v.Length()
			out := make([]any, 0, n)
			for i := 0; i < n; i++ {
				out = append(out, jsValueToSky(v.Index(i)))
			}
			return out
		}
		keys := js.Global().Get("Object").Call("keys", v)
		n := keys.Length()
		out := make(map[string]any, n)
		for i := 0; i < n; i++ {
			k := keys.Index(i).String()
			out[k] = jsValueToSky(v.Get(k))
		}
		return out
	default:
		return nil
	}
}

// jsEncodeURIComponent percent-encodes a topic for the `?topic=` query via the
// browser's encodeURIComponent, so a topic with spaces / reserved chars forms a
// valid URL. Falls back to the raw string if the global is unavailable.
func jsEncodeURIComponent(s string) string {
	enc := js.Global().Get("encodeURIComponent")
	if enc.Type() != js.TypeFunction {
		return s
	}
	return enc.Invoke(s).String()
}

// collectEvery flattens a Sub tree into the interval->msg map, recursing through
// Sub.batch. A non-positive interval is ignored (a 0ms timer is a busy loop).
func collectEvery(s subT, out map[int]any) {
	StackGuard()
	switch s.kind {
	case "every":
		if s.ms > 0 {
			out[s.ms] = s.toMsg // last-write-wins for a repeated interval
		}
	case "batch":
		for _, c := range s.batch {
			collectEvery(asSubT(c), out)
		}
	}
}

// startTimer registers a browser setInterval for a Sub.every leaf. Each tick
// dispatches the sub's msg through step (so update + render + effects +
// re-reconciliation all run). If the msg is an (Int -> Msg) function, it is
// called with the current epoch-millis first — matching the server's
// timeEveryDispatch (live.go), which supports both a bare Msg and a
// time-taking function.
func startTimer(ms int, msg any) {
	StackGuard()
	if ms <= 0 {
		return
	}
	t := &spaTimer{msg: msg}
	t.fn = js.FuncOf(func(this js.Value, args []js.Value) any {
		StackGuard()
		// The tick is a TEA entry (spa_after_idle.go); its time is read now.
		now := nowMillis()
		spaAfterIdle.entry(func() {
			defer func() {
				if r := recover(); r != nil {
					logEmit(logLevelError, "error",
						"Sky.Spa Sub.every: tick panicked", map[string]any{
							"panic":      fmt.Sprintf("%v", stackShallow(r)),
							"intervalMs": ms,
						})
				}
			}()
			// A stopped interval whose tick waited for the loop is dropped.
			if spaTimers[ms] != t {
				return
			}
			// A client-only tick always runs (Elm semantics). A network-bearing
			// interval is coalesced while its last call is unsettled and gated
			// while the page is hidden (spa_tick.go).
			if !spaTicks.tick(ms, spaSch.tickBusy(ms)) {
				return
			}
			spaSch.dispatchTick(spaTickMsg(t.msg, now), ms, step)
		})
		return nil
	})
	t.id = js.Global().Call("setInterval", t.fn, ms)
	spaTimers[ms] = t
}

// stopTimer clears a browser interval and releases its callback.
func stopTimer(ms int, t *spaTimer) {
	js.Global().Call("clearInterval", t.id)
	t.fn.Release()
	delete(spaTimers, ms)
	spaTicks.forget(ms)
}

// nowMillis returns the current epoch time in milliseconds via Date.now(),
// used to feed a Sub.every (Int -> Msg) tick. Kept a syscall/js call (not
// time.Now) so it reads the browser clock directly.
func nowMillis() int {
	return js.Global().Get("Date").Call("now").Int()
}

// spaApplyShellHead renders `head model` (App.withHead / Spa.withHead) into
// document.head when the page was not server-rendered. On an SSR page the
// server already wrote the same nodes (RenderSpaHead), so nothing is added.
// Before this the head builder was dropped silently on the static shell: a
// <script defer> for a widget island, a <link rel=stylesheet>, a <meta> never
// reached the page. Nodes are built with the DOM API, so a <script src> runs
// (a script parsed from markup does not); a <title> sets document.title.
func spaApplyShellHead(doc js.Value, head any) {
	if head == nil || !isFunc(head) {
		return
	}
	if m := spaRoot.Call("getAttribute", spaSSRMarker); m.Type() == js.TypeString {
		return
	}
	defer func() {
		if r := recover(); r != nil {
			spaReportPanic("head", r)
		}
	}()
	h := doc.Get("head")
	if !h.Truthy() {
		return
	}
	for _, node := range spaAsList(sky_call(head, spaModel)) {
		vn := HtmlToVNode(node)
		if vn.Kind != "element" {
			continue
		}
		if vn.Tag == "title" {
			var sb strings.Builder
			for _, c := range vn.Children {
				sb.WriteString(c.Text)
			}
			doc.Set("title", sb.String())
			continue
		}
		el := buildDOM(vn)
		el.Call("setAttribute", "data-sky-head", "")
		h.Call("appendChild", el)
	}
}

// spaFreshTick runs ONE fresh tick of interval ms on return to a visible page
// (the interval owed a tick while hidden): its Msg is rebuilt with the current
// time, never the stale one, and it is skipped while the interval's last call
// is still unsettled.
func spaFreshTick(ms int) {
	t, ok := spaTimers[ms]
	if !ok || spaSch.tickBusy(ms) {
		return
	}
	spaSch.dispatchTick(spaTickMsg(t.msg, nowMillis()), ms, step)
}

// Reboot, sign-out and page teardown invalidate active epochs and owners.
// The event listener is page-owned and reads the current app, retaining no old
// model, frame or source callback from a prior boot.
func spaResetViewMemo() {
	if spaViewMemoState != nil {
		spaViewMemoState.reset()
	}
}
func spaInstallViewMemoLifecycle() {
	StackGuard()
	if spaViewMemoLifecycleInstalled {
		return
	}
	spaViewMemoPageHide = js.FuncOf(func(js.Value, []js.Value) any { StackGuard(); spaAfterIdle.entry(spaResetViewMemo); return nil })
	js.Global().Call("addEventListener", "pagehide", spaViewMemoPageHide)
	spaViewMemoLifecycleInstalled = true
}

// spaApplyScroll calls the shared, same-origin boot helper without dispatching
// a Msg or changing model/focus. Missing helpers/targets are harmless.
func spaApplyScroll(command scrollCmd) {
	defer func() {
		if r := recover(); r != nil {
			spaReportPanic("scroll", r)
		}
	}()
	fn := js.Global().Get("__skyScrollApply")
	if fn.Type() != js.TypeFunction {
		return
	}
	fn.Invoke(js.ValueOf(map[string]any{"target": command.Target, "top": command.Top, "ifNeeded": command.IfNeeded}))
}

// spaConsumeBootScrolls consumes only the framework SSR delivery on #app.
// Removing before parsing gives exact-once behavior even for a malformed wire
// (the decoder emits the existing loud spaError command without losing model).
func spaConsumeBootScrolls() {
	if !spaRoot.Truthy() {
		return
	}
	raw := spaRoot.Call("getAttribute", "data-sky-scrolls")
	if raw.Type() != js.TypeString {
		return
	}
	spaRoot.Call("removeAttribute", "data-sky-scrolls")
	interpretCmd(asCmdT(Spa_scrollCommands(raw.String())), spaDispatch)
}
