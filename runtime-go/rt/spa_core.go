package rt

import (
	"fmt"
	"strconv"
	"strings"
)

// Sky.Spa — client-side TEA entry kernels + config builders + routing (portable
// core; no build tag, so `sky check`'s host go-build and the wasm build both see
// them).
//
// A Sky.Spa app is written exactly like a Sky.Live app — Model / Msg / pure
// update / view over the renderer-agnostic Element/Html — but the TEA loop runs
// on the CLIENT (compiled to GOOS=js GOARCH=wasm) instead of the server.
//
//   main = Spa.app (Spa.config { init = .., update = .., view = .., subscriptions = .. }
//                     |> Spa.withRoutes [ Spa.route "/" Home ]
//                     |> Spa.withNotFound NotFound)
//
// lowers to:
//
//   rt.AnyTaskRun(rt.TaskCoerceT[Error, struct{}](
//       rt.Spa_app(rt.Spa_withNotFound(notFound,
//                   rt.Spa_withRoutes(routes, rt.Spa_config(cfg))))))
//
// mirroring Sky.Live's Live_config / Live_withX / Live_app shape (live_config.go
// / live.go), so the existing task-forcing codegen path drives it unchanged.

// SpaFns is the reflect-free client dispatch table (docs/skyspa/prod-web.md
// Path A). Codegen emits it for a Sky.Spa app in place of the all-`any` TEA
// config struct: each field is a typed adapter CLOSURE that calls the app's
// concrete update/view/init/subscriptions directly (type assertions, not
// `reflect.Value.Call`) and repacks the tuple result at concrete type. The
// wasm driver invokes these closures, so the client TEA loop dispatches with
// zero reflection — the prerequisite for a TinyGo-compiled web client. The
// server (Sky.Live/Tui/Webview) path never constructs a SpaFns; it keeps its
// reflect-based dispatch unchanged.
//
//   - Init  : flags        -> ( model, Cmd msg ) repacked as SkyTuple2
//   - Update: msg, model   -> ( model, Cmd msg ) repacked as SkyTuple2
//   - View  : model        -> Html msg  (as any)
//   - Subs  : model        -> Sub msg   (as any; nil when the config omits it)
type SpaFns struct {
	Init   func(any) SkyTuple2
	Update func(any, any) SkyTuple2
	View   func(any) any
	// Optional compiler-proven source-value regions. View remains the exact
	// reference entry; memo contexts are owned by one app render lifecycle.
	ViewMemo      func(any, any) any
	ViewMemoTypes []any
	Subs          func(any) any
}

// Spa_config materialises the config into a map[string]any that the withX
// builders (Routes / NotFound / OnNavigate) clone-and-set onto and spaRun reads
// via rt.Field. The Sky.Spa target passes a reflect-free `SpaFns` (typed
// adapter closures); it is stored whole under "Fns" and the driver invokes its
// closures directly. A non-SpaFns argument (host `sky build` go-build, or an
// older/foreign emit) falls back to the record-reflect form so the code still
// links — the wasm client always receives a SpaFns from codegen.
func Spa_config(req any) any {
	if fns, ok := req.(SpaFns); ok {
		return map[string]any{"Fns": fns}
	}
	return map[string]any{
		"Init":          fieldOrNil(req, "Init"),
		"Update":        fieldOrNil(req, "Update"),
		"View":          fieldOrNil(req, "View"),
		"Subscriptions": fieldOrNil(req, "Subscriptions"),
	}
}

// asSpaFns unwraps the SpaFns the driver reads from the config map ("Fns"
// key), reflect-free (a plain type assertion). A zero SpaFns (nil closures) is
// returned when the value is absent/foreign — codegen guarantees a SpaFns for
// every real Sky.Spa client, so this only guards the host-build no-op path.
func asSpaFns(v any) SpaFns {
	if f, ok := v.(SpaFns); ok {
		return f
	}
	return SpaFns{}
}

// Spa_app wraps the client TEA loop in a Task thunk. AnyTaskRun forces it at
// main; spaRun is build-split — the real single-threaded wasm driver lives in
// live_wasm.go (//go:build js); spa_notjs.go carries a no-op for the normal
// build so `sky build` (which go-builds the emitted app for the host) links.
func Spa_app(cfg any) any {
	return func() any { return spaRun(cfg) }
}

// spaRoute is the runtime representation of a Sky.Spa `Route` (Spa_route). Path
// is the pattern (`/thing/:id`); Page is the page value or a page constructor
// that captured params are applied to. Kept portable so the wasm driver and any
// host-side check see the same type.
type spaRoute struct {
	path string
	page any
	// intParam marks a route whose `:param` segments are Ints (Spa_routeInt):
	// each captured segment is parsed with strconv.Atoi before it is applied to
	// the page constructor, and a segment that is NOT a valid integer makes the
	// route fail to match (so `/todo/abc` falls through to the next route / the
	// 404 rather than constructing a bogus page).
	intParam bool
}

// Spa_route builds a route from a path pattern and a page value/constructor.
// Mirrors Live_route (live.go) but returns the portable spaRoute so the js
// driver can read it without depending on any //go:build !js type.
func Spa_route(path any, page any) any {
	return spaRoute{path: fmt.Sprintf("%v", stackShallow(path)), page: page}
}

// Spa_routeInt builds a route whose captured `:param` segments are Ints: the
// page is a constructor taking Int(s) (`TodoPage : Int -> Page`). The captured
// segment is parsed to an int before it reaches the constructor, and a
// non-integer segment makes the route not match. This is the typed-Int route
// param — the runtime cannot introspect the constructor's expected type under
// the erased ABI, so the Int-ness is declared at the route, not inferred.
func Spa_routeInt(path any, page any) any {
	return spaRoute{path: fmt.Sprintf("%v", stackShallow(path)), page: page, intParam: true}
}

// spaCfgSet returns a shallow clone of the AppConfig map with key=val set. It
// clones (Go maps are reference types) so sibling derivations in a builder chain
// never alias one base map — the same invariant liveCfgSet documents
// (live_config.go). Defensive: a non-map cfg starts a fresh map (the required
// fields were set by Spa_config in the normal chain).
func spaCfgSet(cfg any, key string, val any) any {
	src, ok := cfg.(map[string]any)
	if !ok {
		src = map[string]any{}
	}
	out := make(map[string]any, len(src)+1)
	for k, v := range src {
		out[k] = v
	}
	out[key] = val
	return out
}

// Spa_withRoutes stores the route list verbatim under "Routes"; spaRun reads it
// and resolves the URL against it. Order matters (literal before :param).
func Spa_withRoutes(routes, cfg any) any { return spaCfgSet(cfg, "Routes", routes) }

// Spa_withNotFound stores the 404 page value under "NotFound".
func Spa_withNotFound(page, cfg any) any { return spaCfgSet(cfg, "NotFound", page) }

// Spa_withOnNavigate stores the `page -> msg` callback under "OnNavigate".
func Spa_withOnNavigate(fn, cfg any) any { return spaCfgSet(cfg, "OnNavigate", fn) }

// Spa_withHead stores the `model -> List (Html msg)` head builder under "Head".
// The SSR backend route reads it and renders the per-route <head> for SEO
// (renderAppHead-shape, live.go). The wasm client applies it once, only on a
// page the server did not render (the static shell, spaApplyShellHead); on an
// SSR page head stays server-owned, exactly as Sky.Live does (head is honoured
// only on the initial GET). Stored on the config map so it survives the withX
// builder chain.
func Spa_withHead(fn, cfg any) any { return spaCfgSet(cfg, "Head", fn) }

// Spa_withDocument stores the `model -> List Document.Attribute` builder of
// the root <html> attributes under "Document" (document_attrs.go). The SSR
// backend writes them on the first paint; the wasm client applies them at boot
// and after each render whose set differs from the last one it applied.
func Spa_withDocument(fn, cfg any) any { return spaCfgSet(cfg, "Document", fn) }

// Spa_withModelDecoder stores the `String -> Result Error model` decoder under
// "ModelDecoder". The wasm client applies it to the SSR-embedded `#sky-model`
// JSON blob to reconstruct the TYPED initial model (design §4.5), booting from
// the server-resolved data instead of re-running the effectful `init`. The
// server IGNORES it (it embeds via Codec.toJson; the decode is a client concern),
// exactly as `Head` is a server concern the client ignores. Stored on the config
// map so it survives the withX builder chain.
func Spa_withModelDecoder(fn, cfg any) any { return spaCfgSet(cfg, "ModelDecoder", fn) }

// Spa_withModelEncoder stores the `model -> String` encoder under "ModelEncoder".
// The wasm client applies it to the WHOLE model after each update to write the
// JSON to browser localStorage (client scratch-state persistence, P2), and once
// at boot to compare prev/next for the sign-out check. It is byte-symmetric with
// ModelDecoder (both use the same `Codec.auto blank`). The server IGNORES it —
// persistence is a client concern, exactly like ModelDecoder. Stored on the
// config map so it survives the withX builder chain.
func Spa_withModelEncoder(fn, cfg any) any {
	// Builder order matters: a custom encoder always revokes generated-codec
	// eligibility, even if it happens to produce the same bytes in a test.
	cfg = spaCfgSet(cfg, "GeneratedAutoModelEncoder", false)
	cfg = spaCfgSet(cfg, "GeneratedModelInputType", nil)
	cfg = spaCfgSet(cfg, "PreparedAutoModelEncoder", nil)
	return spaCfgSet(cfg, "ModelEncoder", fn)
}

// Spa_withPersistProtectedFields stores the protected-field name list (a Sky
// `List String`) under "PersistProtectedFields". On boot the wasm client keeps
// these fields from the server-verified SSR seed and NEVER from localStorage, so
// a stale stored session cannot override the signed `sky_sid` cookie. An empty
// list means the whole stored model is restored as-is. The server IGNORES it.
func Spa_withPersistProtectedFields(fields, cfg any) any {
	return spaCfgSet(cfg, "PersistProtectedFields", fields)
}

// Spa_withPersistDecoder stores the `String -> Result Error model` decoder the
// client uses ONLY to restore its localStorage copy on a reload (SPA-8). Unlike
// ModelDecoder it does NOT make the client boot from the SSR `#sky-model` blob
// and skip init's command: an app whose init is not a GET-safe server read
// still runs its own init command. The server IGNORES it.
func Spa_withPersistDecoder(fn, cfg any) any { return spaCfgSet(cfg, "PersistDecoder", fn) }

// Spa_withPersistSeedFields stores the names of the model fields the SSR seed
// settles on EVERY page: the `withRequest` hook's write-set (R2). On a full
// load the client takes these, and the page's `data-sky-seed-fields`, from the
// seed and restores every other field from localStorage. Unlike PersistProtectedFields they play
// no part in the sign-out check. The server IGNORES it.
func Spa_withPersistSeedFields(fields, cfg any) any {
	return spaCfgSet(cfg, "PersistSeedFields", fields)
}

// Spa_withPersistExcludeFields stores the names of the model fields the
// client never writes to localStorage (App.withPersistExclude, v0.29.0): a
// field the server owns is left out of every stored copy and, on a full load,
// always comes from the SSR seed. A session (protected) field is never left
// out. The server IGNORES it.
func Spa_withPersistExcludeFields(fields, cfg any) any {
	return spaCfgSet(cfg, "PersistExcludeFields", fields)
}

// Spa_withHoldFree stores the auto-split's hold-free table under "HoldFree":
// entries "<Hold> … | <Input> …" (or one "<Hold> <Input>" pair) whose input
// Msgs may run while one of those hold RPCs is in flight, because they commute
// (spa_partition::hold_free_pairs, grouped by HoldFreeTable::entries).
// The client reads it once at boot (spaSched.setHoldFree). The server IGNORES
// it.
func Spa_withHoldFree(pairs, cfg any) any { return spaCfgSet(cfg, "HoldFree", pairs) }

// Spa_withLatestRpcNames stores the App.withLatestRpc list under "LatestRpc"
// (v0.35.8, #561). The client reads it once at boot (spaSched.setLatest) and
// drops the answer of an RPC a newer one of the same Msg replaced. The server
// reads its own copy from App.applySecurity.
func Spa_withLatestRpcNames(names, cfg any) any { return spaCfgSet(cfg, "LatestRpc", names) }

// Spa_withGuard stores the `msg -> model -> Result Error ()` guard under
// "Guard". The wasm client runs it before `update` for every Msg the app
// dispatches (clicks, keystrokes, timer ticks, follow-ups), exactly as Sky.Live
// runs `Live.withGuard` before every update: a rejected Msg keeps the model and
// runs no Cmd. The generated backend re-checks every server branch (the TRUSTED
// check — the client is untrusted); this gives the client-local branches the
// same behaviour. An RPC result (Applied<Msg>) is runtime-internal and is not
// guarded.
func Spa_withGuard(fn, cfg any) any { return spaCfgSet(cfg, "Guard", fn) }

// Spa_rpc is the auto-split's server-branch RPC Cmd (`Spa.rpc`). `mk` is
// `String -> Task Error a`: given the request id, it builds the request task
// (the read-set + Msg args, already encoded with the shared codec from the model
// the server Msg ran on, POSTed to `/_rpc/<Msg>?rid=<id>`). The wasm client
// sends it at once and delivers `to result` as a Msg when it answers
// (spa_rpcqueue.go); several can be in flight. `payload` carries the hold flag.
func Spa_rpc(mk, to any) SkyCmd { return cmdT{kind: "rpc", task: mk, toMsg: to, payload: false} }

// Spa_rpcHold is Spa_rpc for a server branch whose own model write needs server
// data (`Spa.rpcHold`): while it is in flight, later Msgs wait, as they wait on
// a Sky.Live session during a synchronous update.
func Spa_rpcHold(mk, to any) SkyCmd { return cmdT{kind: "rpc", task: mk, toMsg: to, payload: true} }

// Spa_followUps dispatches a list of Msgs, in order, through the client
// `update` — the follow-up Msgs a server branch's command produced on the
// backend (Spa_collectFollowUps) and returned with its RPC response (SPA-3).
func Spa_followUps(msgs any) SkyCmd { return cmdT{kind: "followUps", payload: msgs} }

// Spa_reportError reports an Error loudly on the client console (the wasm
// client has no Std.Log) without dispatching anything — used when a server
// branch's follow-up Msgs cannot be decoded and the app declared no
// `App.withRpcError` handler. Never a silent drop.
func Spa_reportError(err any) SkyCmd { return cmdT{kind: "spaError", payload: err} }

// Spa_reportRpcFailure reports a failed server-branch RPC loudly on the client
// console (spaReportRpcFailure) without dispatching anything. The auto-split
// returns it from the generated `Applied<Msg> (Err e)` arm only when the app
// declared no `App.withRpcError`, so a failure nothing handles is never silent,
// and a failure the app handles is never reported as unhandled.
func Spa_reportRpcFailure(err any) SkyCmd { return cmdT{kind: "spaRpcFailed", payload: err} }

// ── Route matching (portable pure helpers) ──────────────────────────
//
// Reimplements Sky.Live's matchRoute / splitPath algorithm (live.go:1600-1624)
// client-side, verbatim in behaviour, so the server file is NOT touched and the
// Sky.Live path stays byte-identical. Kept here (portable) rather than in the
// js-only driver so a host-side test can exercise it directly.

// spaSplitPath trims leading/trailing '/' so `/a/b/` and `/a/b` match the same,
// then splits on '/'. Mirrors live.go splitPath.
func spaSplitPath(p string) []string {
	p = strings.Trim(p, "/")
	if p == "" {
		return nil
	}
	return strings.Split(p, "/")
}

// spaMatchRoute compares a pattern like `/thing/:id` against a path, returning
// the ordered captured segment values on success. Mirrors live.go matchRoute.
func spaMatchRoute(pattern, path string) ([]string, bool) {
	patSegs := spaSplitPath(pattern)
	pathSegs := spaSplitPath(path)
	if len(patSegs) != len(pathSegs) {
		return nil, false
	}
	var params []string
	for i, ps := range patSegs {
		if strings.HasPrefix(ps, ":") {
			params = append(params, pathSegs[i])
		} else if ps != pathSegs[i] {
			return nil, false
		}
	}
	return params, true
}

// spaResolveRoutes walks the routes in order and returns the first match's page
// (with any captured string params applied to a page constructor), or false
// when nothing matches. A page that is a constructor gets each captured segment
// passed as a String argument (v1 supports String params; a typed-Int param
// constructor is a documented parity follow-up — the server's reflect-based
// coerceRouteParam is //go:build !js and is not carried onto the client).
func spaResolveRoutes(routes []spaRoute, path string) (any, bool) {
	for _, r := range routes {
		if params, ok := spaMatchRoute(r.path, path); ok {
			if r.intParam {
				// A non-integer segment means this Int route does not match;
				// keep looking (fall through to the next route / the 404).
				if page, filled := spaFillPageInt(r.page, params); filled {
					return page, true
				}
				continue
			}
			return spaFillPage(r.page, params), true
		}
	}
	return nil, false
}

// spaFillPage applies captured string params to a page constructor. A plain
// (non-function) page value is returned as-is.
func spaFillPage(page any, params []string) any {
	if len(params) == 0 || !isFunc(page) {
		return page
	}
	curr := page
	for _, p := range params {
		if !isFunc(curr) {
			break
		}
		curr = sky_call(curr, p)
	}
	return curr
}

// spaFillPageInt is spaFillPage for an Int route: each captured segment is
// parsed with strconv.Atoi and applied to the constructor as a Go int (Sky Int
// == Go int, per rt.AsInt). Returns (_, false) when a segment is not a valid
// integer, so the route does not match. A plain (non-function) page value has
// nothing to parse and is returned as-is.
func spaFillPageInt(page any, params []string) (any, bool) {
	if len(params) == 0 || !isFunc(page) {
		return page, true
	}
	curr := page
	for _, p := range params {
		if !isFunc(curr) {
			break
		}
		n, err := strconv.Atoi(p)
		if err != nil {
			return nil, false
		}
		curr = sky_call(curr, n)
	}
	return curr, true
}

// asSpaRoutes narrows the "Routes" config value (a Sky list of Route) to a
// []spaRoute. A non-route element is skipped rather than trapping.
func asSpaRoutes(v any) []spaRoute {
	if v == nil {
		return nil
	}
	var out []spaRoute
	for _, e := range asList(v) {
		if r, ok := e.(spaRoute); ok {
			out = append(out, r)
		}
	}
	return out
}

// Spa_modelToJson : model -> String. The first-paint and saved model of a
// `withClientCrypto` app, written by the split's generated code only (an
// `Ffi.kernel` a generated project may bind; `Spa_*` prefix). The bytes are
// exactly `Codec.toJson (Codec.auto m) m`.
//
// Why not `Codec.auto`: the model type holds a device key (`Maybe
// Noise.Handshake`), which the `Encodable` bound refuses anywhere in the type.
// The split writes those fields as `Nothing` before it calls this, and after
// the decode below, so no key is ever encoded or planted; every other field is
// checked with the same `Encodable` rule by the split at build time
// (project/src/spa_split.rs, `codec_auto_unencodable`).
func Spa_modelToJson(model any) any {
	// A generated codec writes the same text in one pass (codec_auto_gen.go).
	if s := Codec_autoJsonT(true, model); s.Tag == 0 {
		return s.JustValue
	}
	return JsonEnc_encode(0, Codec_autoEnc(true, model))
}

// Spa_modelFromJson : model -> String -> Result Error model. The decoder
// twin of Spa_modelToJson: `Codec.fromJson (Codec.auto blank) s`.
func Spa_modelFromJson(blank, s any) any {
	return JsonDec_decodeString(Codec_autoDecoder(true, blank), s)
}
