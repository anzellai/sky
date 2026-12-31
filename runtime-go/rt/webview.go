// Sky.Webview — desktop UI backend (v0.1 MVP).
//
// Webview.app drives a native system webview (WKWebView on macOS,
// WebView2 on Windows, WebKitGTK on Linux) via the `webview_go`
// library. Same TEA shape as Sky.Live + Sky.Tui:
//
//	main =
//	    Webview.app
//	        { init = init
//	        , update = update
//	        , view = view
//	        , subscriptions = subscriptions
//	        , window = { title = "Sky Stopwatch", size = ( 800, 600 ) }
//	        }
//	        |> Task.run
//
// What's reused from Sky.Live:
//
//   - HtmlToVNode + assignSkyIDs + renderVNode + diffTrees
//   - The XSS-hardening JS helpers (focus-preserving DOM replacer,
//     __skyReviveScripts for late-injected <script> tags). The
//     concrete JS is sourced from webviewSharedJS below, which is
//     shape-compatible with Sky.Live's patches but doesn't include
//     the SSE / POST / CSRF / session-store wire (webview has no
//     wire — the bridge is `Bind` + `Eval` in-process).
//
// Threading model:
//
//   - `webview_go.Run()` blocks the calling OS thread for the
//     lifetime of the window (Cocoa main-thread requirement on
//     macOS — runtime.LockOSThread is invoked under the hood).
//   - All `SetHtml` / `Eval` calls from background goroutines MUST
//     route through `w.Dispatch(func() { ... })` so the webview's
//     own message pump applies them on the main thread.
//   - User Msgs flow into a bounded `msgCh chan any` and the update
//     loop runs on a dedicated goroutine (NOT the main thread —
//     `Run` owns that). When update produces a new VNode tree the
//     loop diffs against the previous, JSON-encodes the patches,
//     and asks the webview to apply them via Dispatch + Eval.
//
// v0.1 explicitly OUT of scope (deferred to v0.2 / v0.3):
//
//   - alwaysOnTop, transparent, decorated window flags
//   - Tray icons, global hotkeys, native file dialogs
//   - Std.Voice intents
//   - Windows / Linux platform validation (compiles + links, but
//     only smoke-tested on macOS for this MVP)
//
// Build constraints:
//
//   - cgo required (webview_go is a cgo binding into system WebKit /
//     WebView2 / WebKitGTK).
//   - v0.1 ships macOS only. Linux + Windows fall through to
//     webview_stub.go so the symbol is present at link time and
//     callers get a clear `Err Error` remediation rather than a
//     missing-pkg-config build failure. v0.2 will widen the tag once
//     Linux (webkit2gtk-4.0 / 4.1) + Windows (WebView2 SDK) smoke
//     validation lands.

//go:build cgo && darwin

package rt

import (
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"

	webview "github.com/webview/webview_go"
)

// On macOS the native webview (WKWebView) MUST be created and driven on the
// process main thread. Go does not keep the main goroutine on the main OS thread
// by itself: after the first blocking call in `main` (embedded Postgres startup,
// a sleep, any I/O) the scheduler is free to migrate it to a worker thread, and
// then `webview.New` faults during cgo ("signal arrived during cgo execution").
// This `init` runs on the main goroutine before `main`, so locking here pins the
// main goroutine to thread 0 for the life of the process, and the webview always
// lands on the main thread. The file is built only under `cgo && darwin` (the
// stub carries the inverse tag), so no pure-Go build is affected.
func init() {
	runtime.LockOSThread()
}

// Webview_app is the Task-shaped entry point. Calling it returns a
// thunk; Task.run forces it and the loop blocks until the user closes
// the window OR a fatal init error occurs.
func Webview_app(cfg any) any {
	return func() any {
		return webviewAppRun(cfg, nil)
	}
}

// Webview_appWithDocument is Webview_app with the app's
// `model -> List Document.Attribute` (Webview.appWithDocument,
// document_attrs.go): the shell writes the attributes on <html>, and an
// update that changes them sets them on the open page.
func Webview_appWithDocument(doc any, cfg any) any {
	return func() any {
		return webviewAppRun(cfg, doc)
	}
}

// Webview_url implements:
//
//	Std.Webview.url : String -> WindowCfg -> Task Error ()
//
// A native-webview SHELL around an existing web app: it opens a system webview
// window and navigates to `url`, rather than running an in-process Sky TEA loop.
// This is how a Sky.Spa client (the TEA loop compiled to wasm, served over HTTP
// by its own stateless backend) becomes a DESKTOP app — and the same mechanism
// is what a mobile-embed webview does. The client + server stay SEPARATE; only
// the shell is native. Blocks until the window closes (like Webview.app).
func Webview_url(urlArg any, windowCfg any) any {
	return func() any {
		return webviewURLRun(urlArg, windowCfg)
	}
}

// webviewInspectorOn reports whether the window gets the web inspector
// (right-click → Inspect Element): only when SKY_WEBVIEW_DEBUG is exactly
// "1" and the process is not in production. Before v0.33.0 it was on unless
// the variable said "0" or "false", so a shipped app opened its page, its
// cookies and its storage to anyone at the keyboard.
func webviewInspectorOn() bool {
	return webviewInspectorOnFor(os.Getenv("SKY_WEBVIEW_DEBUG"), productionFromEnv())
}

func webviewInspectorOnFor(v string, production bool) bool {
	return v == "1" && !production
}

func webviewURLRun(urlArg any, windowCfg any) any {
	StackGuard()
	url := strings.TrimSpace(fmt.Sprintf("%v", stackShallow(urlArg)))
	if url == "" {
		return Err[any, any](ErrInvalidInput("Webview.url: url must be non-empty"))
	}
	if windowCfg == nil {
		return Err[any, any](ErrInvalidInput("Webview.url: window cfg required"))
	}
	return webviewOpen(url, windowCfg, false)
}

// Webview_bundled implements:
//
//	Std.Webview.bundled : String -> String -> WindowCfg -> Task Error ()
//
// The desktop shell of a client bundled inside the app (App.withBundledClient,
// webview_bundle.go): it serves the folder `dir` from a loopback listener on
// the port `appID` names, and opens the window on it. Blocks until the
// window closes.
func Webview_bundled(appIDArg any, dirArg any, windowCfg any) any {
	return func() any {
		StackGuard()
		appID := strings.TrimSpace(fmt.Sprintf("%v", stackShallow(appIDArg)))
		dir := strings.TrimSpace(fmt.Sprintf("%v", stackShallow(dirArg)))
		if appID == "" || dir == "" {
			return Err[any, any](ErrInvalidInput("Webview.bundled: the app id and the folder must be non-empty"))
		}
		if windowCfg == nil {
			return Err[any, any](ErrInvalidInput("Webview.bundled: window cfg required"))
		}
		root, err := webviewBundleDir(dir)
		if err != nil {
			return Err[any, any](ErrIo(err.Error()))
		}
		ln, err := webviewBundleListen(appID)
		if err != nil {
			return Err[any, any](ErrIo(err.Error()))
		}
		readHeaderTimeout, idleTimeout := liveListenerTimeouts()
		srv := &http.Server{
			Handler:           webviewLoopbackGuard(webviewBundleHandler(root)),
			ReadHeaderTimeout: readHeaderTimeout,
			IdleTimeout:       idleTimeout,
			MaxHeaderBytes:    1 << 20,
		}
		safeGo("Webview.bundled loopback server", func() {
			if err := srv.Serve(ln); err != nil && err != http.ErrServerClosed {
				fmt.Fprintf(os.Stderr, "[sky.webview] bundled client server: %v\n", err)
			}
		})
		defer srv.Close()
		url := fmt.Sprintf("http://127.0.0.1:%d/", ln.Addr().(*net.TCPAddr).Port)
		return webviewOpen(url, windowCfg, true)
	}
}

// openInSystemBrowser hands an address the window does not load to the
// system (the default browser, the mail app). webview.go builds on macOS only.
func openInSystemBrowser(href string) {
	if err := exec.Command("open", "--", href).Start(); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.webview] open %s: %v\n", href, err)
	}
}

// webviewOpen opens the shell window on `url` with the native-shell protocol
// bound. A bundled client (`bundled`) also keeps the window on its own
// origin: a link to another one opens in the system browser.
func webviewOpen(url string, windowCfg any, bundled bool) any {
	StackGuard()
	title := webviewFieldString(windowCfg, "Title", "Sky.Webview")
	width, height := webviewWindowSize(windowCfg)

	debug := webviewInspectorOn()

	// Universal links (Bundle.AssociatedDomain "applinks:…"): hook the app
	// delegate before webview.New launches the app, so a link the app is
	// launched with is not lost (native_desktop_links_darwin.go).
	desktopLinksInstall(url)
	w := webview.New(debug)
	if w == nil {
		msg := "Webview.url: webview.New returned nil — system webview backend unavailable " +
			"(macOS: WKWebView ships with the OS; Windows: install Edge WebView2 runtime; " +
			"Linux: install libwebkit2gtk-4.0-37 or webkit2gtk4.0)"
		fmt.Fprintln(os.Stderr, msg)
		return Err[any, any](ErrIo(msg))
	}
	defer w.Destroy()
	// A desktop app's Live server closes this window when it stops
	// (std_app_desktop.go), so a signal ends the whole process. Terminate
	// must run on the UI thread, hence Dispatch.
	setDesktopWindowClose(func() { StackGuard(); w.Dispatch(w.Terminate) })
	defer setDesktopWindowClose(nil)

	w.SetTitle(title)
	w.SetSize(width, height, webview.HintNone)
	// The native-shell protocol (native_shell.go) for the hosted Sky.Spa
	// client: Native.secureSet/Get/Remove on the Keychain and
	// Native.authenticate on Touch ID. The op runs on its own goroutine and
	// the result is settled on the UI thread, so a prompt never blocks the
	// window's event loop.
	store := newKeychainStore()
	w.Init(desktopNativeInitJS)
	if bundled {
		w.Init(webviewBundleExternalJS)
		if err := w.Bind("__skyOpenExternal", func(href string) {
			StackGuard()
			if webviewBundleExternalOK(href) {
				openInSystemBrowser(href)
			}
		}); err != nil {
			fmt.Fprintf(os.Stderr, "[sky.webview] Bind __skyOpenExternal failed: %v\n", err)
		}
	}
	if err := w.Bind("__skyNativeStart", func(op, payload, id string) {
		StackGuard()
		go func() {
			defer recoverGoroutine("desktop native call")
			out, err := nativeShellDispatch(store, touchIDPrompt, op, payload)
			ok, data := err == nil, out
			if err != nil {
				data = err.Error()
			}
			idJSON, _ := json.Marshal(id)
			dataJSON, _ := json.Marshal(data)
			js := fmt.Sprintf("window.__skyNativeCb && window.__skyNativeCb[%s] && window.__skyNativeCb[%s](%t, %s)",
				idJSON, idJSON, ok, dataJSON)
			w.Dispatch(func() { StackGuard(); w.Eval(js) })
		}()
	}); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.webview] Bind __skyNativeStart failed: %v\n", err)
	}
	// The first page is the link the app was launched with, if any; a link
	// that arrives later opens in the running window.
	w.Navigate(desktopLinksStart(w.Window()))
	defer desktopLinksStop()
	if desktopLinkTestHook != nil {
		desktopLinkTestHook()
	}
	// Blocks on the native event loop until the window closes; the loaded page
	// (the Sky.Spa client) owns all rendering + interaction.
	w.Run()
	return Ok[any, any](struct{}{})
}

// webviewMsgChCap is the bounded msgCh capacity. Matches Sky.Tui's
// `make(chan any, 32)` — large enough to absorb a tight tick burst,
// small enough to surface a stuck update loop quickly.
const webviewMsgChCap = 32

// webviewInputMsg is a Msg from a control's input or change event, with the
// control's sky-id and the shim's number for that keystroke. The update loop
// acks the number with the Msg's patches; until then the shim writes no value
// to the control, because the patches of an earlier keystroke come from a
// model that is behind what the control shows (v0.29.0).
type webviewInputMsg struct {
	msg any
	sid string
	seq int
}

// webviewAckJSON is the `{sid: seq}` ack object the shim reads.
func webviewAckJSON(sid string, seq int) string {
	b, _ := json.Marshal(map[string]int{sid: seq})
	return string(b)
}

// webviewMsgDropped counts msgCh-full incidents over the program's
// lifetime. Surfaced via the debug log so a user can spot a stuck
// update loop or a runaway publisher. NOT a metric (no observability
// federation in webview v0.1) — just a counter incremented under
// `webviewState.mu`.
type webviewState struct {
	mu          sync.Mutex
	msgDropped  uint64
	currentTree *VNode         // last committed render; nil on first paint
	handlers    map[string]any // <sky-id>.<event> → Msg ctor (rebuilt per render)

	// Loopback mode (bug #370): when SKY_LIVE_STATIC_DIR is set, we
	// spawn a 127.0.0.1 loopback server so the webview can resolve
	// relative paths (`/static/foo.vrm`, `/voice.js`). The latest
	// rendered body is atomically published here so the loopback
	// server's `/` handler can serve the current HTML on
	// navigation / reload. Empty in SetHtml mode.
	currentBody atomic.Value // string
	// docAttrs is the attribute text of the <html> start tag
	// (Webview.appWithDocument, document_attrs.go), published for the page
	// wrap and the loopback server. Empty when the app sets none.
	docAttrs atomic.Value // string
}

// pageWrap is webviewPageWrapDoc with the current <html> attributes.
func (s *webviewState) pageWrap(body string) string {
	attrs, _ := s.docAttrs.Load().(string)
	return webviewPageWrapDoc(body, attrs)
}

func (s *webviewState) bumpDropped() {
	s.mu.Lock()
	s.msgDropped++
	s.mu.Unlock()
}

func (s *webviewState) swapTree(newTree *VNode, newHandlers map[string]any) *VNode {
	s.mu.Lock()
	prev := s.currentTree
	s.currentTree = newTree
	s.handlers = newHandlers
	s.mu.Unlock()
	return prev
}

// lookupHandler maps the wire payload to the actual Sky Msg ctor.
// The shim sends `(handlerId, args)` so the server can recover the
// typed Msg through the renderer-built handlers map. Returns nil
// if the id is unknown — happens when a patch from a stale render
// is replayed during the brief window between view recomputation
// and patch application.
func (s *webviewState) lookupHandler(hid string) any {
	s.mu.Lock()
	h := s.handlers
	s.mu.Unlock()
	if h == nil {
		return nil
	}
	return h[hid]
}

// webviewAppRun implements the v0.1 MVP loop. Returns Ok(()) when the
// user closes the window cleanly; Err(...) on init failure.
func webviewAppRun(cfg any, docFn any) any {
	StackGuard()
	initFn := fieldOrNil(cfg, "Init")
	updateFn := fieldOrNil(cfg, "Update")
	viewFn := fieldOrNil(cfg, "View")
	subsFn := fieldOrNil(cfg, "Subscriptions")
	windowCfg := fieldOrNil(cfg, "Window")
	if initFn == nil || updateFn == nil || viewFn == nil || windowCfg == nil {
		return Err[any, any](ErrInvalidInput(
			"Webview.app: cfg must define init / update / view / window"))
	}

	title := webviewFieldString(windowCfg, "Title", "Sky.Webview")
	width, height := webviewWindowSize(windowCfg)

	// `webview.New(true)` enables right-click → "Inspect Element"
	// on platforms that support it (macOS WKWebView ships DevTools
	// when the host binary is signed for dev). Off by default
	// (webviewInspectorOn).
	debug := webviewInspectorOn()

	w := webview.New(debug)
	if w == nil {
		msg := "Webview.app: webview.New returned nil — system webview backend unavailable " +
			"(macOS: WKWebView ships with the OS; Windows: install Edge WebView2 runtime; " +
			"Linux: install libwebkit2gtk-4.0-37 or webkit2gtk4.0)"
		fmt.Fprintln(os.Stderr, msg)
		return Err[any, any](ErrIo(msg))
	}
	defer w.Destroy()

	w.SetTitle(title)
	w.SetSize(width, height, webview.HintNone)

	state := &webviewState{}

	// msgCh: bounded TEA pipe. Bridge code (Bind callbacks) and
	// background sub goroutines push Msgs here; the update goroutine
	// drains. doneCh fires when webview.Run() returns.
	msgCh := make(chan any, webviewMsgChCap)
	doneCh := make(chan struct{})

	// `__skyDispatch` is the JS → Go bridge. The shim calls it with
	// (handlerId, args) on every typed DOM event. handlerId looks
	// up the actual Msg ctor (which renderVNode populated into the
	// handlers map at last render); applyMsgArgs decodes args.
	// send turns (handlerId, args) into the Msg and queues it. For an
	// input dispatch (__skyDispatchInput), sid/seq number the control's
	// keystroke: the loop acks the number with the patches of that Msg, and
	// the shim writes no value to the control while a later keystroke of it
	// is unacked (webviewInputMsg). A Msg that cannot be queued is acked at
	// once, so the control does not stay "typing" for good.
	send := func(handlerId string, args []any, sid string, seq int) error {
		StackGuard()
		ack := func() {
			StackGuard()
			if seq > 0 {
				js := fmt.Sprintf("__skyAckInputs(%s);", webviewAckJSON(sid, seq))
				w.Dispatch(func() { StackGuard(); w.Eval(js) })
			}
		}
		ctor := state.lookupHandler(handlerId)
		if ctor == nil {
			// Stale handler from a previous render — silently drop;
			// next event will dispatch against the fresh handlers map.
			ack()
			return nil
		}
		rawArgs := make([]json.RawMessage, len(args))
		for i, a := range args {
			b, err := json.Marshal(stackShallow(a))
			if err != nil {
				ack()
				return err
			}
			rawArgs[i] = json.RawMessage(b)
		}
		msg := applyMsgArgs(ctor, rawArgs, "")
		if msg == nil {
			ack()
			return nil
		}
		var queued any = msg
		if seq > 0 {
			queued = webviewInputMsg{msg: msg, sid: sid, seq: seq}
		}
		select {
		case msgCh <- queued:
		default:
			state.bumpDropped()
			fmt.Fprintf(os.Stderr,
				"[sky.webview] msgCh full (%d), dropped msg for handler %q (dropped total: %d)\n",
				webviewMsgChCap, handlerId, state.msgDropped+1)
			ack()
		}
		return nil
	}
	if err := w.Bind("__skyDispatchInput", func(handlerId string, args []any, sid string, seq float64) error {
		StackGuard()
		return send(handlerId, args, sid, int(seq))
	}); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.webview] Bind __skyDispatchInput failed: %v\n", err)
		return Err[any, any](ErrIo("Webview.app: bind __skyDispatchInput: " + err.Error()))
	}
	if err := w.Bind("__skyDispatch", func(handlerId string, args []any) error {
		StackGuard()
		return send(handlerId, args, "", 0)
	}); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.webview] Bind __skyDispatch failed: %v\n", err)
		return Err[any, any](ErrIo("Webview.app: bind __skyDispatch: " + err.Error()))
	}

	// Console-bridge: forward `console.log(...)` from the webview's
	// JS context to the host stderr. Useful for debugging the patch
	// shim in dev; silently no-op'd in prod by suppressing the JS
	// caller behind a guard if needed.
	if err := w.Bind("__skyLog", func(level string, message string) error {
		fmt.Fprintf(os.Stderr, "[sky.webview/%s] %s\n", level, message)
		return nil
	}); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.webview] Bind __skyLog failed: %v\n", err)
	}

	// `__skyResync` is called by the shim when a patch target is missing:
	// the page drifted from the tree this loop diffs against, so the next
	// diff would never repair it. Reload the current render (resyncPage is
	// set once the first page is shown).
	var resyncPage atomic.Value // func()
	if err := w.Bind("__skyResync", func() error {
		StackGuard()
		if f, ok := resyncPage.Load().(func()); ok {
			w.Dispatch(f)
		}
		return nil
	}); err != nil {
		fmt.Fprintf(os.Stderr, "[sky.webview] Bind __skyResync failed: %v\n", err)
	}

	// Install the patch-applier shim BEFORE the first render so the
	// initial SetHtml's onload handlers can call `__skyApplyPatches`
	// during late hydration.
	w.Init(webviewSharedJS)

	// Initial state: call init () to get (model, cmd).
	initRes := SkyCall(initFn, struct{}{})
	model := tupleFirst(initRes)
	// Shared TEA core: Cmd.perform / Cmd.publish + the reconciled
	// subscription manager (tea_loop.go / tea_subs.go).
	loop := newTeaLoop(msgCh, updateFn, nil, nil)
	// A Task-shaped PubSub.publish reaches this loop's subscribers (#555).
	defer loop.attach()()
	if cmd := tupleSecond(initRes); cmd != nil {
		loop.runCmd(cmd)
	}

	// First render: VNode tree → HTML body → SetHtml/Navigate.
	// renderVNode populates the handlers map with every (sky-id,
	// event) → Msg ctor binding so __skyDispatch can recover the
	// typed ctor from the wire's handlerId.
	// The <html> attributes of the first page (nil docFn: none).
	docLast := documentAttrs(docFn, model)
	state.docAttrs.Store(renderDocAttrs(docLast))
	htmlAny := SkyCall(viewFn, model)
	tree := webviewBuildTree(htmlAny)
	handlers := map[string]any{}
	body := renderVNode(*tree, handlers)
	state.swapTree(tree, handlers)
	state.currentBody.Store(body)

	// Bug #370: when sky.toml `[live].static` (or env
	// SKY_LIVE_STATIC_DIR) is set, the user's view references
	// relative paths (`/static/scene.js`, `/static/foo.vrm`). A
	// w.SetHtml("...") page has no origin so the browser can't
	// resolve them. Spawn a loopback http server on 127.0.0.1:<free>
	// that serves the rendered body at `/` and `/static/*` from the
	// configured directory; Navigate to it instead.
	//
	// When no static dir is configured, fall through to the original
	// SetHtml path — no behaviour change for Sky.Ui-only apps
	// (examples/31-webview-stopwatch-ui etc).
	resyncPage.Store(func() {
		StackGuard()
		b, _ := state.currentBody.Load().(string)
		w.SetHtml(state.pageWrap(b))
	})
	staticDir := webviewStaticDir()
	var loopbackSrv *http.Server
	if staticDir != "" {
		srv, port, err := startWebviewLoopback(staticDir, state)
		if err != nil {
			fmt.Fprintf(os.Stderr,
				"[sky.webview] loopback server failed (%v); falling back to SetHtml — relative-path assets WILL NOT load\n",
				err)
			w.SetHtml(state.pageWrap(body))
		} else {
			loopbackSrv = srv
			url := fmt.Sprintf("http://127.0.0.1:%d/", port)
			fmt.Fprintf(os.Stderr,
				"[sky.webview] loopback server on %s (static=%q)\n",
				url, staticDir)
			w.Navigate(url)
			resyncPage.Store(func() { StackGuard(); w.Navigate(url) })
		}
	} else {
		w.SetHtml(state.pageWrap(body))
	}

	// Subscription manager. Same shape as Sky.Tui / Sky.Cli — pushes
	// Sub.every ticks into msgCh.
	subMgr := loop.subs
	subMgr.update(subsFn, model)

	// Update loop on a background goroutine — `webview.Run()` owns
	// the calling OS thread until the window closes. The loop pulls
	// Msgs, runs update, diffs the new tree against the last one,
	// and Dispatches the resulting patch payload back to the main
	// thread for Eval. safeGo wraps panic recovery.
	safeGo("Webview.app update loop", func() {
		StackGuard()
		for {
			select {
			case msg, ok := <-msgCh:
				if !ok {
					return
				}
				// An input Msg carries its control's keystroke number,
				// acked with this Msg's patches (or alone).
				ack := ""
				if im, isInput := msg.(webviewInputMsg); isInput {
					msg = im.msg
					ack = webviewAckJSON(im.sid, im.seq)
				}
				ackOnly := func() {
					StackGuard()
					if ack != "" {
						js := fmt.Sprintf("__skyAckInputs(%s);", ack)
						w.Dispatch(func() { StackGuard(); w.Eval(js) })
					}
				}
				appMsg, ok := loop.resolve(msg)
				if !ok {
					ackOnly()
					continue
				}
				model = loop.apply(appMsg, model)
				subMgr.update(subsFn, model)
				// The <html> attributes: computed once per update and set on
				// the open page only when they changed.
				if docFn != nil {
					if next := documentAttrs(docFn, model); next != nil && !sameDocAttrs(next, docLast) {
						js := webviewDocJS(docLast, next)
						docLast = next
						state.docAttrs.Store(renderDocAttrs(next))
						w.Dispatch(func() { StackGuard(); w.Eval(js) })
					}
				}

				// Compute new tree + diff. Render once to populate
				// the new handlers map; the rendered HTML is only
				// used when we have to fall back to a full SetHtml
				// (first-render edge).
				newHTMLAny := SkyCall(viewFn, model)
				newTree := webviewBuildTree(newHTMLAny)
				newHandlers := map[string]any{}
				newBody := renderVNode(*newTree, newHandlers)
				prev := state.swapTree(newTree, newHandlers)
				// Publish for the loopback `/` handler so a manual
				// reload picks up the latest render. No-op in
				// SetHtml mode (the field is just never read).
				state.currentBody.Store(newBody)

				// First-render edge: prev guaranteed non-nil here
				// because the initial render swapped it in BEFORE
				// Run started. Belt-and-braces guard kept anyway.
				if prev == nil {
					html := state.pageWrap(newBody)
					w.Dispatch(func() { StackGuard(); w.SetHtml(html) })
					continue
				}

				patches := diffTrees(prev, newTree, nil)
				if len(patches) == 0 {
					ackOnly()
					continue
				}
				payload, err := json.Marshal(patches)
				if err != nil {
					fmt.Fprintf(os.Stderr,
						"[sky.webview] patch marshal failed: %v\n", err)
					ackOnly()
					continue
				}
				ackArg := "null"
				if ack != "" {
					ackArg = ack
				}
				js := fmt.Sprintf("__skyApplyPatches(%s, %s);", string(payload), ackArg)
				w.Dispatch(func() { StackGuard(); w.Eval(js) })
			case <-doneCh:
				return
			}
		}
	})

	// Block until the window closes. After Run returns we tear down
	// the sub goroutines + signal the update loop to exit.
	w.Run()
	subMgr.stopAll()
	close(doneCh)
	if loopbackSrv != nil {
		// Best-effort: closing the listener returns http.Serve and
		// drops the goroutine. We ignore the error; the process is
		// about to exit anyway.
		_ = loopbackSrv.Close()
	}

	return Ok[any, any](struct{}{})
}

// webviewBuildTree wraps HtmlToVNode + assignSkyIDs in one shot. The
// returned tree's children carry the same sky-id structural-path
// scheme as Sky.Live's, so the patch shim can address them by
// `[sky-id="…"]` selectors without divergence.
//
// `applyStyleInjections` runs after the sky-id pass so Std.Ui's
// `Ui.breakpoint` / pseudo-class markers (issues #376 + #377)
// produce sky-id-scoped `<style>` children with `@media` + pseudo-
// class rules — same behaviour as Sky.Live, so a single `view`
// function paints identically across both backends.
func webviewBuildTree(node any) *VNode {
	vn := HtmlToVNode(node)
	assignSkyIDs(&vn, "0")
	applyStyleInjections(&vn)
	return &vn
}

// webviewPageWrap builds the document shell around the user's body.
// Mirror of live.go's page wrap, minus dev-banner / CSRF meta / SSE
// reconnect machinery. The CSS reset is reused verbatim so a single
// view function paints identically under Sky.Live and Sky.Webview.
//
// No <script> tag for the shim — it's already injected via
// `w.Init(webviewSharedJS)` which runs on every navigation BEFORE
// the page's own scripts. webviewSharedJS has an IIFE re-entry
// guard so double-injection (during hot reload) is a no-op.
func webviewPageWrap(body string) string {
	return webviewPageWrapDoc(body, "")
}

// webviewPageWrapDoc is webviewPageWrap with the <html> attribute text
// (renderDocAttrs: checked names, HTML-escaped values). "" gives the page
// before the feature, byte for byte.
func webviewPageWrapDoc(body, docAttrs string) string {
	return fmt.Sprintf(
		`<!DOCTYPE html><html%s><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">%s</head><body><div id="sky-root">%s</div></body></html>`,
		docAttrs, liveBaseStyleTag, body)
}

// webviewDocJS is the script an update evaluates on the open page when the
// <html> attributes changed: it removes the names the old set had and the
// new set has not, then sets the new set. Names and values are JSON string
// literals (json.Marshal escapes quotes, <, >, &, U+2028 and U+2029), so a
// value is data, never code.
func webviewDocJS(prev, next []docAttr) string {
	keep := make(map[string]bool, len(next))
	for _, a := range next {
		keep[a.Name] = true
	}
	var b strings.Builder
	b.WriteString("(function(){var e=document.documentElement;")
	for _, a := range prev {
		if !keep[a.Name] {
			n, _ := json.Marshal(a.Name)
			b.WriteString("e.removeAttribute(" + string(n) + ");")
		}
	}
	for _, a := range next {
		n, _ := json.Marshal(a.Name)
		v, _ := json.Marshal(a.Value)
		b.WriteString("e.setAttribute(" + string(n) + "," + string(v) + ");")
	}
	b.WriteString("})();")
	return b.String()
}

// webviewStaticDir reads the configured static-asset directory for
// the webview's loopback server (bug #370). It mirrors the lookup
// chain Sky.Live uses (rt.live.go:2356-2368) so a single sky.toml
// `[live].static = "public"` works identically for both backends.
// Returns "" when no source has set it — caller falls through to
// the SetHtml path.
func webviewStaticDir() string {
	// sky.toml `[live].static = "public"` is emitted as a
	// SetSkyDefault("LIVE_STATIC_DIR", "public") call in the
	// generated init() (src/Sky/Build/Compile.hs:3501), so by the
	// time runtime code runs the env var is the canonical source.
	// Process-level overrides win automatically — SetSkyDefault is
	// a no-op when the env is already set.
	if v := skyGetenv("LIVE_STATIC_DIR"); v != "" {
		return v
	}
	if v := skyGetenv("STATIC_DIR"); v != "" {
		return v
	}
	return ""
}

// startWebviewLoopback spawns a 127.0.0.1-bound http.Server that
// serves the current rendered body at `/` (and any unknown path)
// and the static-asset directory at `/static/*`. Returns the live
// *http.Server (close()-able on shutdown) and the chosen port.
//
// Security: bound to 127.0.0.1 explicitly — NEVER 0.0.0.0. A
// desktop app's loopback server must not be reachable from the
// LAN; no authentication is wired because the only client is the
// embedded webview in this process.
func startWebviewLoopback(staticDir string, state *webviewState) (*http.Server, int, error) {
	StackGuard()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, 0, err
	}
	port := ln.Addr().(*net.TCPAddr).Port

	mux := http.NewServeMux()
	// /static/* — files from the configured directory. Matches the
	// Sky.Live convention (rt.live.go:2458-2465) so the same view
	// source paints identically under both backends.
	mux.Handle("/static/", staticMount("/static/", staticDir, ""))
	// `/` (and any unknown path) — serves the current rendered
	// body. The body is wrapped with webviewPageWrap to add the
	// CSS reset + <div id="sky-root"> shell, matching what
	// SetHtml would have shipped in non-loopback mode.
	//
	// A manual reload (Cmd-R) re-fetches `/` and gets the
	// most-recent render. TEA-tick re-renders continue to flow
	// through w.Eval(__skyApplyPatches) — they don't trigger
	// navigation.
	mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		// Reject non-GET to avoid surprising behaviour with curl
		// poking at the loopback server (e.g. form POSTs that we
		// don't handle — Sky.Webview's bridge isn't HTTP).
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		body, _ := state.currentBody.Load().(string)
		page := state.pageWrap(body)
		// The same defaults as every other Sky response (v0.33.0): the
		// strict CSP, nosniff and the framing rule. The page has no
		// <script> of its own (the shim arrives through w.Init and
		// w.Eval, which a page policy does not govern), so the strict
		// policy changes nothing it runs.
		securityHeaders(w.Header())
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-store")
		_, _ = w.Write([]byte(page))
	})

	// The Host guard (host_guard.go) refuses a DNS-rebinding page: the
	// loopback bind keeps other machines out, not other websites. It stays
	// on in production too (webviewLoopbackGuard).
	// The Sky.Live listener's header and idle timeouts (liveListenerTimeouts:
	// App.withServerTimeouts, else 10 s and 120 s; the env may only shorten
	// them). No read or write timeout: the page's event stream is long-lived.
	readHeaderTimeout, idleTimeout := liveListenerTimeouts()
	srv := &http.Server{
		Handler:           webviewLoopbackGuard(mux),
		ReadHeaderTimeout: readHeaderTimeout,
		IdleTimeout:       idleTimeout,
		MaxHeaderBytes:    1 << 20,
	}
	safeGo("Webview.app loopback server", func() {
		// http.Serve returns ErrServerClosed on graceful Close —
		// suppress that one. Any other error gets logged.
		if err := srv.Serve(ln); err != nil && err != http.ErrServerClosed {
			fmt.Fprintf(os.Stderr,
				"[sky.webview] loopback server: %v\n", err)
		}
	})
	return srv, port, nil
}

// webviewFieldString reads a string-typed field from a record, falling
// back to the supplied default when absent or non-string.
func webviewFieldString(rec any, name, def string) string {
	v := fieldOrNil(rec, name)
	if v == nil {
		return def
	}
	if s, ok := v.(string); ok && s != "" {
		return s
	}
	return def
}

// webviewWindowSize extracts (width, height) from cfg.window.size.
// The Sky-side type is `( Int, Int )`. Defaults to 1024×720.
func webviewWindowSize(windowCfg any) (int, int) {
	const (
		defaultW = 1024
		defaultH = 720
	)
	size := fieldOrNil(windowCfg, "Size")
	if size == nil {
		return defaultW, defaultH
	}
	w := AsInt(tupleFirst(size))
	h := AsInt(tupleSecond(size))
	if w <= 0 {
		w = defaultW
	}
	if h <= 0 {
		h = defaultH
	}
	return w, h
}

// webviewSharedJS is the JS shim injected into every Sky.Webview
// page. It re-implements the patch-applier subset of Sky.Live's
// inline JS using the same patch shape (`[{id, text, html, attrs,
// remove}]`) so the same diffTrees output drives both. The wire
// half — POST / SSE / CSRF — is replaced by the in-process
// `__skyDispatch` Bind callback.
//
// Hardening parity with Sky.Live:
//
//   - `__skyReviveScripts` re-injects late <script> tags so JS
//     bundles bootstrap when their host element first appears via
//     a patch (not the initial SSR).
//   - Focus / cursor / scroll preservation on input + textarea
//     value updates so a server-driven re-render doesn't yank
//     the user's caret.
//   - Open <select> defence: skip any patch that would mutate an
//     ancestor of the focused select (closing the dropdown
//     mid-pick).
//
// Differences vs Sky.Live:
//
//   - No POST / SSE / __skySend — the dispatch path is `window.
//     __skyDispatch(msgName, args)` directly into the bound Go
//     callback.
//   - No reconnect banner / queue / heartbeat — the bridge is
//     in-process; there's no network failure mode.
//   - No CSRF — same reason.
//   - No URL-from-Page / sky-nav — desktop apps don't have an
//     address bar.
//
// The two surfaces converge in v0.2 via the planned shared-JS
// extraction (a single `liveJSShared` const used by both shims).
const webviewSharedJS = `
(function () {
  if (window.__skyApplyPatches) { return; } // hot-reload safety
` + selectHoldJS + `
  function logTo(level) {
    return function (msg) {
      try { window.__skyLog && window.__skyLog(level, String(msg)); }
      catch (_) {}
    };
  }
  var __skyWarn = logTo("warn");

  // __skyCssStr — a value placed inside a quoted CSS attribute selector
  // ([sky-id="…"]). CSS.escape where the browser has it; otherwise escape the
  // backslash and the quote (a trailing \ must not escape the closing quote)
  // and write line breaks as hex escapes.
  function __skyCssStr(v) {
    v = String(v);
    if (typeof CSS !== "undefined" && CSS && typeof CSS.escape === "function") return CSS.escape(v);
    return v.replace(/["\\]/g, "\\$&").replace(/[\n\r\f]/g, function (c) { return "\\" + c.charCodeAt(0).toString(16) + " "; });
  }

  function __skyEscapeHTML(s) {
    var d = document.createElement("div");
    d.textContent = s == null ? "" : String(s);
    return d.innerHTML;
  }

  function __skyContainsFocusedInput(el) {
    var a = document.activeElement;
    if (!a || a === document.body) return false;
    var tag = a.tagName;
    if (tag !== "INPUT" && tag !== "TEXTAREA" && tag !== "SELECT") return false;
    return el === a || el.contains(a);
  }

  // __skyReviveScripts: browsers DO NOT execute <script> tags
  // inserted via innerHTML / outerHTML / SetHtml. After every patch
  // that may have introduced new <script>s, walk the patched
  // subtree, clone each into a fresh <script> element, and replace
  // the inert original. This is the same logic used by Sky.Live so
  // late-hydration JS bundles (e.g. analytics, editors) bootstrap.
  function __skyReviveScripts(root) {
    if (!root || !root.querySelectorAll) return;
    var scripts = root.querySelectorAll("script");
    for (var i = 0; i < scripts.length; i++) {
      var old = scripts[i];
      if (old.__skyRevived) continue;
      var fresh = document.createElement("script");
      for (var j = 0; j < old.attributes.length; j++) {
        var a = old.attributes[j];
        fresh.setAttribute(a.name, a.value);
      }
      fresh.text = old.text;
      fresh.__skyRevived = true;
      old.parentNode.replaceChild(fresh, old);
    }
  }

  // __skyReplaceHTMLPreservingFocus: when we have to replace a
  // container's innerHTML, snapshot the currently focused INPUT /
  // TEXTAREA / SELECT before the swap and restore it after. Same
  // pattern as Sky.Live's preservation logic — copied verbatim
  // (modulo SSE-specific dirty-input bookkeeping) so the password-
  // manager re-prompt class of bug stays closed under webview.
  function __skyReplaceHTMLPreservingFocus(container, newHTML) {
    var active = document.activeElement;
    var saved = null;
    if (active && (active.tagName === "INPUT" || active.tagName === "TEXTAREA"
                   || active.tagName === "SELECT")
        && container.contains(active)) {
      saved = {
        tag: active.tagName,
        name: active.getAttribute("name"),
        skyId: active.getAttribute("sky-id"),
        selStart: null, selEnd: null, scrollTop: 0
      };
      try { saved.selStart = active.selectionStart; saved.selEnd = active.selectionEnd; }
      catch (_) {}
      saved.scrollTop = active.scrollTop;
    }
    container.innerHTML = newHTML;
    if (saved && saved.skyId) {
      var sel = '[sky-id="' + __skyCssStr(saved.skyId) + '"]';
      var fresh = container.querySelector(sel);
      if (fresh && fresh.tagName === saved.tag) {
        try { fresh.focus(); } catch (_) {}
        if (saved.selStart !== null && typeof fresh.setSelectionRange === "function") {
          var len = (fresh.value || "").length;
          try {
            fresh.setSelectionRange(
              Math.min(saved.selStart, len),
              Math.min(saved.selEnd === null ? saved.selStart : saved.selEnd, len)
            );
          } catch (_) {}
        }
        if (saved.scrollTop) fresh.scrollTop = saved.scrollTop;
      }
    }
  }

  // Children reconcile (Patch.kids) and root replace (Patch.replace) —
  // the same semantics as Sky.Live's __skyApplyKids / __skyReplaceElement
  // (live.go; the diff side is live_core.go diffChildren / KidOp).
  function __skyParseInto(container, html) {
    if (container.namespaceURI && container.namespaceURI !== "http://www.w3.org/1999/xhtml") {
      // A detached element of the container's own kind parses the markup in
      // its namespace (an <svg>'s children stay SVG). Not a Range: WebKit
      // keeps every Range live until it is collected and updates each one on
      // every later DOM change, so a Range per new child made a patch that
      // adds 5,000 shapes to a scene take 93 s in WebKit
      // (docs/perf/runs/canvas-20260930/README.md).
      var ctxEl = document.createElementNS(container.namespaceURI, container.localName);
      ctxEl.innerHTML = html;
      var frag = document.createDocumentFragment();
      while (ctxEl.firstChild) frag.appendChild(ctxEl.firstChild);
      return frag;
    }
    var t = document.createElement("template");
    t.innerHTML = html;
    return t.content;
  }

  function __skyRenameKept(renames) {
    var moves = [], r, i;
    for (r = 0; r < renames.length; r++) {
      var root = renames[r][0], from = renames[r][1], to = renames[r][2];
      var all = [root].concat(Array.prototype.slice.call(root.querySelectorAll("[sky-id]")));
      for (i = 0; i < all.length; i++) {
        var e = all[i], sid = e.getAttribute("sky-id");
        if (!sid || (sid !== from && sid.indexOf(from + ".") !== 0)) continue;
        var m = {el: e, to: to + sid.slice(from.length), hid: null};
        var hid = e.getAttribute("data-sky-hid");
        if (hid && hid.indexOf(from + ".") === 0) m.hid = to + hid.slice(from.length);
        moves.push(m);
      }
    }
    for (i = 0; i < moves.length; i++) {
      moves[i].el.setAttribute("sky-id", moves[i].to);
      if (moves[i].hid) moves[i].el.setAttribute("data-sky-hid", moves[i].hid);
    }
  }

  function __skyApplyKids(el, kids) {
    var byId = {}, kept = {}, renames = [], c, i, k;
    var missed = 0; // kept children the DOM no longer has (a desync)
    for (c = el.firstElementChild; c; c = c.nextElementSibling) {
      var sid = c.getAttribute("sky-id");
      if (sid) byId[sid] = c;
    }
    var focused = document.activeElement;
    var focusInside = !!(focused && focused !== el && el.contains(focused));
    for (i = 0; i < kids.length; i++) {
      k = kids[i];
      if (k.keep && byId[k.keep] && !kept[k.keep]) {
        kept[k.keep] = byId[k.keep];
        if (k.id && k.id !== k.keep) renames.push([byId[k.keep], k.keep, k.id]);
      } else if (k.keep && !byId[k.keep]) {
        missed++;
      }
    }
    for (c = el.firstChild; c; ) {
      var next = c.nextSibling;
      if (!(c.nodeType === 1 && kept[c.getAttribute("sky-id")] === c)) el.removeChild(c);
      c = next;
    }
    __skyRenameKept(renames);
    var cursor = el.firstChild;
    for (i = 0; i < kids.length; i++) {
      k = kids[i];
      var nodes;
      if (k.keep && kept[k.keep]) nodes = [kept[k.keep]];
      else if (k.html !== undefined && k.html !== null) nodes = Array.prototype.slice.call(__skyParseInto(el, k.html).childNodes);
      else continue;
      for (var j = 0; j < nodes.length; j++) {
        if (nodes[j] === cursor) { cursor = cursor.nextSibling; continue; }
        el.insertBefore(nodes[j], cursor);
      }
    }
    if (focusInside && focused.isConnected && document.activeElement !== focused) {
      try { focused.focus(); } catch (_) {}
    }
    return missed;
  }

  // __skyApplyPatches: identical wire shape to Sky.Live's. Walks
  // patches in order, applies via querySelector('[sky-id=…]'),
  // HOLDS any whose target is the open <select>, inside it or an
  // ancestor of it, and applies them when it closes (selectHoldJS:
  // the Go side diffs against the tree it sent, so a skipped patch was
  // lost). Revives scripts at the end so newly-mounted JS bundles
  // bootstrap.
  // Keystroke numbering (v0.29.0). Every input or change dispatch of a control
  // gets the next number (el.__skySentSeq); the Go loop acks the number with
  // the patches of that Msg (el.__skyAckedSeq). While a control has a later
  // keystroke than the loop has acked, a patch's value / checked / selected
  // for it comes from a model behind what it shows, and is not written (it
  // would rewind the text and clamp the caret). Sky.Live's client keeps the
  // same rule with its lastSentSeq / lastAckedSeq.
  var __skyInputSeq = 0;
  function __skyTyping(el) {
    return !!el.__skySentSeq && el.__skySentSeq > (el.__skyAckedSeq || 0);
  }
  window.__skyAckInputs = function (acks) {
    if (!acks) return;
    for (var sid in acks) {
      if (!Object.prototype.hasOwnProperty.call(acks, sid)) continue;
      var el = document.querySelector('[sky-id="' + __skyCssStr(String(sid)) + '"]');
      if (el && acks[sid] > (el.__skyAckedSeq || 0)) el.__skyAckedSeq = acks[sid];
    }
  };
  // __skySendInput dispatches an input / change Msg of control t, numbered.
  function __skySendInput(t, hid, args) {
    var seq = ++__skyInputSeq;
    t.__skySentSeq = seq;
    if (typeof window.__skyDispatchInput === "function") {
      return window.__skyDispatchInput(hid, args, t.getAttribute("sky-id") || "", seq);
    }
    t.__skyAckedSeq = seq; // no numbered bridge: nothing to wait for
    return window.__skyDispatch(hid, args);
  }

  window.__skyApplyPatches = function (patches, acks) {
    window.__skyAckInputs(acks);
    if (!patches || patches.length === 0) return;
    var missed = 0;
    var openSel = __skyOpenSelect();
    for (var i = 0; i < patches.length; i++) {
      var p = patches[i];
      if (__skyHeld && __skyHeldTakes(p)) continue;
      var el = document.querySelector('[sky-id="' + __skyCssStr(p.id) + '"]');
      if (el && openSel && (el === openSel.el || el.contains(openSel.el) || openSel.el.contains(el))) {
        __skyHold(p, openSel.el);
        continue;
      }
      if (!el) {
        // The DOM drifted from the tree the Go side diffs against: a
        // skipped patch would be lost for good. Resync below.
        missed++;
        __skyWarn("patch target not found, resyncing: " + p.id);
        continue;
      }
      if (p.text !== undefined && p.text !== null) {
        if (__skyContainsFocusedInput(el)) {
          __skyReplaceHTMLPreservingFocus(el, __skyEscapeHTML(p.text));
        } else {
          el.textContent = p.text;
        }
      }
      if (p.replace !== undefined && p.replace !== null) {
        if (el.parentNode) el.parentNode.replaceChild(__skyParseInto(el.parentNode, p.replace), el);
        continue;
      }
      if (p.html !== undefined && p.html !== null) {
        __skyReplaceHTMLPreservingFocus(el, p.html);
      }
      if (p.kids) {
        missed += __skyApplyKids(el, p.kids);
      }
      if (p.attrs) {
        var keys = Object.keys(p.attrs);
        var isInputLike = el.tagName === "INPUT" || el.tagName === "TEXTAREA";
        var hadFocus = isInputLike && el === document.activeElement;
        var savedSelStart = null, savedSelEnd = null, savedScrollTop = 0;
        if (hadFocus) {
          try { savedSelStart = el.selectionStart; savedSelEnd = el.selectionEnd; }
          catch (_) {}
          savedScrollTop = el.scrollTop;
        }
        var valueChanged = false;
        var typing = __skyTyping(el);
        for (var j = 0; j < keys.length; j++) {
          var k = keys[j], v = p.attrs[k];
          if (typing && (k === "value" || k === "checked" || k === "selected")) continue;
          if (v === "") {
            el.removeAttribute(k);
            // Removing the attribute does not reset the DOM property the
            // user may have changed (same rule as Sky.Live's applier): a
            // model reset to "" must clear the field, a radio the model
            // no longer picks must uncheck.
            if (k === "value" && ("value" in el) && el.tagName !== "SELECT") {
              if (el.value !== "") { el.value = ""; valueChanged = true; }
            }
            if (k === "checked") el.checked = false;
            if (k === "selected") el.selected = false;
            if (k === "disabled") el.disabled = false;
          }
          else {
            el.setAttribute(k, v);
            if (k === "value" && ("value" in el)) {
              el.value = v;
              valueChanged = true;
            }
            if (k === "checked") el.checked = v !== "" && v !== "false";
            if (k === "selected") el.selected = v !== "" && v !== "false";
            if (k === "disabled") el.disabled = v !== "" && v !== "false";
          }
        }
        if (hadFocus && valueChanged && savedSelStart !== null &&
            typeof el.setSelectionRange === "function") {
          var newLen = (el.value || "").length;
          var s = Math.min(savedSelStart, newLen);
          var e = Math.min(savedSelEnd === null ? s : savedSelEnd, newLen);
          try { el.setSelectionRange(s, e); } catch (_) {}
          if (savedScrollTop) el.scrollTop = savedScrollTop;
        }
      }
      if (p.remove) el.remove();
    }
    // Rebuild the page from the current render (Go side, __skyResync).
    if (missed > 0 && window.__skyResync) {
      try { window.__skyResync(); } catch (_) {}
      return;
    }
    __skyBindEvents(document);
    var skyRoot = document.getElementById("sky-root");
    if (skyRoot) __skyReviveScripts(skyRoot);
  };

  // __skyBindEvents: walks the DOM for sky-<event> attributes and
  // wires native listeners. Each binding dispatches through
  // window.__skyDispatch(msgName, args), the Go-side Bind callback.
  // Re-run after every patch because new sky-* attrs may have
  // appeared.
  var __skyBoundSentinel = "__skySkyBound";
  // Every event the view declares is bound: the set is read from the
  // sky-<event> attributes in the DOM, not from a fixed list (dblclick,
  // mousedown, mouseup, contextmenu, scroll, custom events all work).
  var __skyNonEventAttrs = {"sky-id": 1, "sky-nav": 1, "sky-key": 1, "sky-enter": 1};
  function __skyBindEvents(root) {
    root = root || document;
    var all = root.querySelectorAll ? root.querySelectorAll("*") : [];
    for (var i = 0; i < all.length; i++) {
      var n = all[i];
      var attrs = n.attributes;
      for (var j = 0; j < attrs.length; j++) {
        var name = attrs[j].name;
        if (name.length > 4 && name.lastIndexOf("sky-", 0) === 0 && !__skyNonEventAttrs[name]) {
          var ev = name.slice(4);
          var key = __skyBoundSentinel + "_" + ev;
          if (n[key]) continue;
          n[key] = true;
          n.addEventListener(ev, makeHandler(ev));
        }
      }
    }
    // Synthetic "enter" event (Ui.onEnter): the DOM has no "enter" event, so
    // bind keydown on [sky-enter] and fire the bound Msg only on a plain Enter
    // (no Shift), calling preventDefault so a <textarea> does not also insert a
    // newline for the sending keystroke. Shift-Enter is left alone for a newline.
    var enterNodes = root.querySelectorAll("[sky-enter]");
    for (var qi = 0; qi < enterNodes.length; qi++) {
      var en = enterNodes[qi];
      var ekey = __skyBoundSentinel + "_enter";
      if (en[ekey]) continue;
      en[ekey] = true;
      en.addEventListener("keydown", function (e) {
        if (e.key !== "Enter" || e.shiftKey || e.isComposing) return;
        if (!e.currentTarget.hasAttribute("sky-enter")) return;
        e.preventDefault();
        try { window.__skyDispatch(__skyHid(e.currentTarget, "enter"), []); }
        catch (err) { __skyWarn("__skyDispatch failed: " + err); }
      });
    }
  }

  // __skyHid: the handler id the Go side registered for this element's
  // handler of ev (<sky-id>.<event>). Derived per event: an element with
  // several handlers dispatches each event to its own handler (the old
  // single data-sky-hid attribute sent every event to the first one).
  function __skyHid(el, ev) {
    return (el.getAttribute("sky-id") || "") + "." + ev;
  }

  function makeHandler(ev) {
    return function (e) {
      var t = e.currentTarget;
      if (!t.hasAttribute("sky-" + ev)) return; // handler removed by a patch
      var hid = __skyHid(t, ev);
      var args = [];
      switch (ev) {
        case "submit":
          e.preventDefault();
          var fd = new FormData(t);
          var obj = {};
          fd.forEach(function (v, k) { obj[k] = v; });
          args = [obj];
          break;
        case "input":
        case "change":
          if (ev === "input" && (e.isComposing || t.__skyComposing)) return;
          if (t.type === "checkbox" || t.type === "radio") {
            args = [t.checked];
          } else {
            // number / range send the field text: a cleared number field
            // is "" (it used to be NaN, dispatched as a number).
            args = [t.value == null ? "" : String(t.value)];
          }
          break;
        case "keydown":
        case "keyup":
        case "keypress":
          args = [e.key];
          break;
      }
      try {
        if (ev === "input" || ev === "change") __skySendInput(t, hid, args);
        else window.__skyDispatch(hid, args);
      }
      catch (err) { __skyWarn("__skyDispatch failed: " + err); }
    };
  }

  // IME composition: no Msg for a pre-edit; one on compositionend.
  document.addEventListener("compositionstart", function (e) {
    if (e.target) e.target.__skyComposing = true;
  }, true);
  document.addEventListener("compositionend", function (e) {
    var t = e.target;
    if (!t || !t.getAttribute) return;
    t.__skyComposing = false;
    if (t.hasAttribute("sky-input")) {
      try { __skySendInput(t, __skyHid(t, "input"), [t.value == null ? "" : String(t.value)]); }
      catch (err) { __skyWarn("__skyDispatch failed: " + err); }
    }
  }, true);

  // Initial bind after the document is ready. SetHtml's body lands
  // synchronously so DOMContentLoaded has already fired by the time
  // Init's script runs — we bind immediately. The patch path
  // re-binds inside __skyApplyPatches.
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", function () { __skyBindEvents(document); });
  } else {
    __skyBindEvents(document);
  }
})();
`
