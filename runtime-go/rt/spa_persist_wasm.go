//go:build js

package rt

// spa_persist_wasm.go — the js/wasm wiring for Sky.Spa client scratch-state
// persistence (P2). The DECISION functions are portable and host-tested in
// spa_persist.go; this file supplies the browser side: localStorage reads/writes
// (guarded so a private-mode throw is swallowed), reading the SSR `#sky-model`
// seed blob, and the sign-out POST the client JS cannot do itself (clearing the
// httpOnly `sky_sid` cookie). None of this is referenced by the native backend
// (build tag js), and every js access degrades gracefully — a missing/throwing
// localStorage falls back to the SSR seed and never breaks the app.

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"syscall/js"
	"unsafe"
)

// spaModelEncoder is the wired `model -> String` encoder (Spa_withModelEncoder),
// or nil when the app has no encoder (persistence then disabled). spaPersistProt
// is the protected (session) field-name list (Spa_withPersistProtectedFields):
// on boot these fields are kept from the SSR seed, never from localStorage.
var (
	spaModelEncoder            any
	spaNextModelEncoding       spaModelEncoding
	spaFieldPersistenceState   spaFieldPersistence
	spaGeneratedModelEncoder   bool
	spaGeneratedModelInputType any
	spaMixedPersistenceState   spaMixedPersistence
	spaPersistProt             []string
	// spaPersistSeed are the fields the `withRequest` hook writes: it runs on
	// every SSR request, so they come from the seed on a reload (R2).
	spaPersistSeed []string
	// spaPersistExclude are the fields the app never stores
	// (Spa_withPersistExcludeFields): left out of every write, taken from the
	// seed on a reload.
	spaPersistExclude []string
)

// spaEncodeModel applies the wired encoder to a model, returning the JSON string.
// Returns "" when no encoder is wired or the encode throws/panics (guarded so a
// codec panic never kills the instance).
func spaEncodeModel(model any) (out string) {
	if spaModelEncoder == nil || model == nil {
		return ""
	}
	defer func() {
		if recover() != nil {
			out = ""
		}
	}()
	return AsString(sky_call(spaModelEncoder, model))
}

// spaLocalStorage returns the window.localStorage handle, or a null js.Value when
// it is unavailable or accessing it throws (some sandboxed / privacy contexts
// throw on the property access itself).
func spaLocalStorage() (ls js.Value) {
	defer func() {
		if recover() != nil {
			ls = js.Null()
		}
	}()
	g := js.Global()
	if !g.Truthy() {
		return js.Null()
	}
	v := g.Get("localStorage")
	if !v.Truthy() {
		return js.Null()
	}
	return v
}

// spaLocalKV is window.localStorage as a spaKV. Every call is guarded: an
// unavailable or throwing storage (private mode, a quota error) reads as absent,
// and a refused write returns its error (see Set), so persistence degrades and
// the app keeps working.
type spaLocalKV struct{}

// One bounded browser string, with its actual immutable Go owner. Reusing this
// primitive avoids copying unchanged JSON across wasm/JS, but NEVER suppresses
// setItem: unchanged steps must still reassert state after another tab/removal.
var spaPersistBridge struct {
	owner string
	value js.Value
}
var spaPersistBridgeBytes int

// spaReferencePersistState holds the reference path's last parse of the
// stored JSON (spa_persist_index.go), so the next step's previous Model,
// which encodes to the same text, is not parsed again.
var spaReferencePersistState spaReferencePersist

func spaResetPersistBridge() { spaPersistBridge.owner = ""; spaPersistBridge.value = js.Undefined() }

func (spaLocalKV) Get(key string) (blob string, ok bool) {
	defer func() {
		if recover() != nil {
			blob, ok = "", false
		}
	}()
	ls := spaLocalStorage()
	if !ls.Truthy() {
		return "", false
	}
	v := ls.Call("getItem", key)
	if v.Type() != js.TypeString {
		return "", false
	}
	return v.String(), true
}

// Set writes one value. A refused setItem (a full quota, a storage the browser
// disabled) is returned as an error, a spaKVQuotaError for a quota failure,
// and resets the bridge, whose cached JS string no longer matches what the
// storage holds. It never panics.
func (spaLocalKV) Set(key, value string) (err error) {
	defer func() {
		if r := recover(); r != nil {
			spaResetPersistBridge()
			err = spaClassifyStorageError(r)
		}
	}()
	StackGuard()

	ls := spaLocalStorage()
	if !ls.Truthy() {
		return errors.New("localStorage unavailable")
	}
	useCache := (spaGeneratedModelEncoder || spaMixedPersistenceState.encoder.Prepare != nil) && !spaStepReference && key == spaPersistKey && len(value) <= spaPersistMaxBytes
	var argument js.Value
	if useCache && spaPersistBridge.owner != "" && len(value) == len(spaPersistBridge.owner) && unsafe.StringData(value) == unsafe.StringData(spaPersistBridge.owner) {
		argument = spaPersistBridge.value
	} else {
		spaResetPersistBridge()
		argument = js.ValueOf(value)
		spaPersistBridgeBytes += len(value)
		if useCache {
			spaPersistBridge.owner, spaPersistBridge.value = value, argument
		}
	}
	ls.Call("setItem", key, argument)
	return nil
}

// spaClassifyStorageError turns a recovered setItem exception into an error.
// A QuotaExceededError (name, or legacy code 22 / Firefox code 1014) is a
// spaKVQuotaError, anything else a plain error carrying its name.
func spaClassifyStorageError(r any) error {
	if jsErr, ok := r.(js.Error); ok {
		v := jsErr.Value
		name := ""
		if n := v.Get("name"); n.Type() == js.TypeString {
			name = n.String()
		}
		code := 0
		if c := v.Get("code"); c.Type() == js.TypeNumber {
			code = c.Int()
		}
		if name == "QuotaExceededError" || name == "NS_ERROR_DOM_QUOTA_REACHED" || code == 22 || code == 1014 {
			return spaKVQuotaError{Name: name}
		}
		if name != "" {
			return errors.New(name)
		}
	}
	return fmt.Errorf("localStorage.setItem failed: %v", stackShallow(r))
}

// spaPersistWarnDefault (wasm) is one console.warn.
func spaPersistWarnDefault(msg string) {
	defer func() { _ = recover() }()
	if c := js.Global().Get("console"); c.Truthy() {
		c.Call("warn", msg)
	}
}

func (spaLocalKV) Remove(key string) {
	if key == spaPersistKey {
		spaResetPersistBridge()
	}
	defer func() { _ = recover() }()
	if ls := spaLocalStorage(); ls.Truthy() {
		ls.Call("removeItem", key)
	}
}

// spaLife is this page's persistence identity (spaPersistLife): set by the boot
// restore, updated by every persisted step.
var spaLife spaPersistLife

// spaReadSeedBlob reads the SSR-embedded `#sky-model` JSON text, or "" when no
// blob is present (a pure CDN mount with no SSR). js reads guarded.
func spaReadSeedBlob(doc js.Value) (blob string) {
	defer func() {
		if recover() != nil {
			blob = ""
		}
	}()
	if !doc.Truthy() {
		return ""
	}
	el := doc.Call("getElementById", "sky-model")
	if !el.Truthy() {
		return ""
	}
	txt := el.Get("textContent")
	if txt.Type() != js.TypeString {
		return ""
	}
	return txt.String()
}

// spaRestoreFromStorage is the boot restore (called AFTER the SSR seed decision,
// BEFORE the first render). It reads the stored model, keeps it only when it
// was stored under the seed's identity (spaRestoreStored), merges it over the SSR
// seed (session fields kept from the seed — spaMergeStoredOverSeed), decodes the
// merged JSON with the app's model decoder, and sets spaModel from it. Returns
// true when it restored (so the caller can null init's cmd0). Any failure — no
// encoder, no storage, no stored blob, a merge/decode failure — leaves spaModel
// as the caller set it (the SSR seed or init) and returns false.
func spaRestoreFromStorage(cfg any, doc js.Value) bool {
	if spaModelEncoder == nil {
		return false
	}
	decoder := fieldOrNil(cfg, "PersistDecoder")
	if decoder == nil {
		decoder = fieldOrNil(cfg, "ModelDecoder")
	}
	if decoder == nil {
		return false
	}
	seed := spaReadSeedBlob(doc)
	wins := spaPersistWinsWithExclude(spaSeedWinsFields(spaPersistProt, spaPersistSeed, spaPageSeedFields(doc)), spaPersistExclude)
	// Restores only a model stored under the seed's identity (spa_persist.go
	// spaRestoreStored); another identity's copy is removed, never merged.
	// With no SSR seed the init model (spaModel here, set by the caller) is the
	// base: the stored blob lacks the withPersistExclude fields, and they come
	// from init (#335).
	initJSON := ""
	if seed == "" {
		initJSON = spaEncodeModel(spaModel)
	}
	merged, useIt, life := spaRestoreStoredWithInit(spaLocalKV{}, seed, initJSON, spaPersistProt, wins, spaPersistExclude, spaPersistMaxBytes)
	spaLife = life
	if !useIt {
		return false
	}
	merged = spaCarryRestored(doc, merged, seed, initJSON, wins)
	model, ok := spaDecodeModelBlob(merged, decoder)
	if !ok {
		return false
	}
	spaModel = model
	return true
}

// spaFirstPaintNeedsTwoStep reports whether the SSR first paint must be done in
// two steps (hydrate the seed render, then diff-patch to the restored model) —
// see spaFirstPaintPlan. It encodes both typed models with the app's model encoder
// and compares the JSON. No encoder, or any encode panic, returns false so the
// boot falls back to a single render (always correct — it is what a non-persisting
// app does today).
func spaFirstPaintNeedsTwoStep(seed, restored any) (twoStep bool) {
	if spaModelEncoder == nil {
		return false
	}
	defer func() { _ = recover() }()
	return spaFirstPaintPlan(spaEncodeModel(seed), spaEncodeModel(restored))
}

// spaPersistAfterStep runs after each TEA step (live_wasm.go step). It encodes
// the new model and writes it to localStorage under the identity rule
// (spaPersistWrite: a change of identity removes the old identity's copy, and a
// page that held a signed-in identity never writes a signed-out model), and —
// when a protected (session)
// field went from set to cleared this step — POSTs the P3 sign-out endpoint to
// clear the httpOnly `sky_sid` cookie. All js access is guarded; a codec panic or
// a storage throw never kills the instance.
func spaPersistAfterStep(prevModel, nextModel any) {
	StackGuard()
	spaPersistBridgeBytes = 0
	if spaModelEncoder == nil {
		return
	}
	defer func() { _ = recover() }()
	var observe func(spaPersistMetrics)
	if spaActiveStepMetrics != nil {
		observe = func(m spaPersistMetrics) { m.BridgeBytes = spaPersistBridgeBytes; spaActiveStepMetrics.Persist = m }
	}
	var cleared bool
	closed := !spaStepReference && spaClosedEncoderModelsEligible(spaGeneratedModelEncoder, spaGeneratedModelInputType, prevModel, nextModel)
	if !spaStepReference && spaMixedPersistenceState.encoder.Prepare != nil {
		spaFieldPersistenceState.reset()
		spaNextModelEncoding.reset()
		spaReferencePersistState.memo = nil
		spaMixedPersistenceState.profiling = spaActiveStepMetrics != nil
		var metrics spaPersistMetrics
		cleared, metrics = spaMixedPersistenceState.step(prevModel, nextModel, spaEncodeModel, spaLocalKV{}, &spaLife, spaPersistExclude, spaPersistProt, spaPersistMaxBytes)
		if observe != nil {
			observe(metrics)
		}
	} else if closed {
		spaMixedPersistenceState.reset()
		spaReferencePersistState.memo = nil
		spaFieldPersistenceState.profiling = spaActiveStepMetrics != nil
		var metrics spaFieldPersistenceMetrics
		cleared, metrics = spaFieldPersistenceState.step(prevModel, nextModel, spaEncodeModel, spaLocalKV{}, &spaLife, spaPersistExclude, spaPersistProt, spaPersistMaxBytes, true)
		if observe != nil {
			observe(metrics.Profile)
		}
	} else {
		spaFieldPersistenceState.reset()
		spaMixedPersistenceState.reset()
		spaNextModelEncoding.reset()
		ref := &spaReferencePersistState
		ref.st, ref.life, ref.exclude, ref.protected, ref.capBytes = spaLocalKV{}, &spaLife, spaPersistExclude, spaPersistProt, spaPersistMaxBytes
		cleared = spaPersistStepReference(prevModel, nextModel, spaEncodeModel, ref, observe)
	}
	if cleared {
		spaResetViewMemo()
		spaResetPersistBridge()
		spaFieldPersistenceState.reset()
		spaMixedPersistenceState.reset()
		spaNextModelEncoding.reset()
		spaPostSignOut()
	}
}

// spaPostSignOut fires POST /_rpc/__spaSignOut (the framework sign-out endpoint
// emitted by the auto-split when a session projection is present) to clear the
// httpOnly cookie. Fire-and-forget in a goroutine because fetchBlocking must run
// off the main event loop (it blocks on the Promise); the result is ignored — a
// failed clear is harmless (the cookie's own Max-Age still bounds it and the next
// verified request settles identity). Same-origin, so the cookie is sent.
func spaPostSignOut() {
	go func() {
		defer func() { _ = recover() }()
		fetchBlocking("POST", "/_rpc/__spaSignOut", "{}")
	}()
}

// spaPageSeedFields reads the SSR page's `data-sky-seed-fields` marker: the
// model fields the server settled for THIS page (R2). Empty when the page
// carries no marker (no SSR, or a page that settled nothing).
func spaPageSeedFields(doc js.Value) (fields []string) {
	defer func() {
		if recover() != nil {
			fields = nil
		}
	}()
	if !doc.Truthy() {
		return nil
	}
	el := doc.Call("getElementById", "app")
	if !el.Truthy() {
		return nil
	}
	v := el.Call("getAttribute", spaSeedFieldsMarker)
	if v.Type() != js.TypeString {
		return nil
	}
	return strings.Fields(v.String())
}

// spaCarryPageKey holds the token of the page that last saved its state
// (localStorage): a full load offers the stored signed values under it
// (spa_trust_carry.go). The token is integrity, not a secret beyond what the
// stored model already is.
const spaCarryPageKey = "sky:spa-page"

// spaSaveCarryToken records the page token a page now holds.
func spaSaveCarryToken(tok string) {
	if tok != "" {
		spaStorageSet("localStorage", spaCarryPageKey, tok)
	}
}

// spaCarryRestored offers the stored values of the signed fields to the
// server (POST /_rpc/__spaCarry, once, at boot) and takes those it carries:
// the server re-tagged them for this page after it checked them against the
// version record of the page that stored them. Any other signed field keeps
// the seed's value. A page with no signed field, no stored token, or no
// stored value that differs from the seed sends nothing. Blocks the boot for
// one request (the boot runs on the main goroutine, which yields to the
// browser while the fetch runs).
func spaCarryRestored(doc js.Value, merged, seed, initJSON string, wins []string) (out string) {
	StackGuard()
	out = merged
	defer func() {
		if recover() != nil {
			out = merged
		}
	}()
	signed := strings.Fields(spaMetaContent(doc, "sky-signed"))
	cands := spaCarryCandidates(signed, spaPersistProt, spaPageSeedFields(doc))
	oldTok := spaStorageGet("localStorage", spaCarryPageKey)
	if len(cands) == 0 || oldTok == "" {
		return merged
	}
	skip := map[string]bool{}
	for _, f := range cands {
		skip[f] = true
	}
	var keep []string
	for _, f := range wins {
		if !skip[f] {
			keep = append(keep, f)
		}
	}
	stored, ok, _ := spaRestoreStoredWithInit(spaLocalKV{}, seed, initJSON, spaPersistProt, keep, spaPersistExclude, spaPersistMaxBytes)
	if !ok {
		return merged
	}
	values, carry := spaCarryRequest(merged, stored, signed, cands)
	if len(carry) == 0 {
		return merged
	}
	body, err := json.Marshal(spaCarryOffer{Page: oldTok, Values: values, Carry: carry})
	if err != nil {
		return merged
	}
	res := fetchBlocking("POST", "/_rpc/"+spaCarryRoute, string(body))
	if res.Tag != 0 {
		return merged
	}
	resp, ok := res.OkValue.(HttpResponse)
	if !ok || resp.Status != 200 {
		return merged
	}
	var ans struct {
		Carried []string `json:"carried"`
	}
	if json.Unmarshal([]byte(resp.Body), &ans) != nil || len(ans.Carried) == 0 {
		return merged
	}
	return spaCarryApply(merged, values, ans.Carried)
}

// spaCarryOffer is the body of POST /_rpc/__spaCarry (spa_trust_carry.go).
type spaCarryOffer struct {
	Page   string                     `json:"page"`
	Values map[string]json.RawMessage `json:"values"`
	Carry  []string                   `json:"carry"`
}

// spaMetaContent reads `<meta name="…" content="…">`, "" when absent.
func spaMetaContent(doc js.Value, name string) (v string) {
	defer func() {
		if recover() != nil {
			v = ""
		}
	}()
	if !doc.Truthy() {
		return ""
	}
	m := doc.Call("querySelector", `meta[name="`+name+`"]`)
	if !m.Truthy() {
		return ""
	}
	c := m.Call("getAttribute", "content")
	if c.Type() != js.TypeString {
		return ""
	}
	return c.String()
}
