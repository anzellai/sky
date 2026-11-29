//go:build !js

package rt

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"strings"
	"sync"
	"testing"
	"time"
)

// Direct-send allowlist (live_direct_send.go). A POST /_sky/event with a Msg
// name and no handler id builds the Msg from client-supplied JSON. Only the
// constructors the app declares (App.withDirectSend) are accepted.

const dsMsgAdt = "rt.dsTest_Msg"

type dsTest_Msg interface {
	SkyVariantTag() int
	SkyVariantName() string
}

// AuthChanged String: the kind of Msg a JavaScript integration sends.
type dsTest_Msg_AuthChanged_V struct{ V0 string }

func (dsTest_Msg_AuthChanged_V) SkyVariantTag() int     { return 0 }
func (dsTest_Msg_AuthChanged_V) SkyVariantName() string { return "AuthChanged" }

// Saved String: the kind of Msg only the server makes (a Task result).
type dsTest_Msg_Saved_V struct{ V0 string }

func (dsTest_Msg_Saved_V) SkyVariantTag() int     { return 1 }
func (dsTest_Msg_Saved_V) SkyVariantName() string { return "Saved" }

// Clicked: bound in the view with a handler id.
type dsTest_Msg_Clicked_V struct{}

func (dsTest_Msg_Clicked_V) SkyVariantTag() int     { return 2 }
func (dsTest_Msg_Clicked_V) SkyVariantName() string { return "Clicked" }

var dsRegisterOnce sync.Once

func dsRegister() {
	dsRegisterOnce.Do(func() {
		str := func(raw []json.RawMessage) string {
			var s string
			if len(raw) >= 1 {
				_ = json.Unmarshal(raw[0], &s)
			}
			return s
		}
		RegisterAdtVariant(dsMsgAdt, "AuthChanged", func(raw []json.RawMessage) any {
			return dsTest_Msg_AuthChanged_V{V0: str(raw)}
		})
		RegisterAdtTag(dsMsgAdt, "AuthChanged", 0)
		RegisterAdtVariant(dsMsgAdt, "Saved", func(raw []json.RawMessage) any {
			return dsTest_Msg_Saved_V{V0: str(raw)}
		})
		RegisterAdtTag(dsMsgAdt, "Saved", 1)
		RegisterAdtVariant(dsMsgAdt, "Clicked", func(raw []json.RawMessage) any {
			return dsTest_Msg_Clicked_V{}
		})
		RegisterAdtTag(dsMsgAdt, "Clicked", 2)
	})
}

// dsFixture is one app and one session. updates records every Msg that
// reached update, by constructor name.
type dsFixture struct {
	app     *liveApp
	mu      sync.Mutex
	updates []string
	hid     string // the handler id of the view's button click
}

func (f *dsFixture) seen() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.updates...)
}

func newDsFixture(t *testing.T, declared []any) *dsFixture {
	t.Helper()
	return newDsFixtureWith(t, declared, true)
}

// newDsFixtureWith builds the fixture. typed=false gives update the
// `any`-typed adapter shape that Std.App and Live.config hand the runtime,
// whose signature does not name the Msg type.
func newDsFixtureWith(t *testing.T, declared []any, typed bool) *dsFixture {
	t.Helper()
	dsRegister()
	f := &dsFixture{}
	viewFn := func(model any) any {
		return velement("div", nil, []any{
			velement("button",
				[]any{eventPair{name: "click", msg: dsTest_Msg_Clicked_V{}}},
				[]any{vtext("Go")}),
		})
	}
	typedUpdate := func(msg dsTest_Msg, model any) any {
		f.mu.Lock()
		f.updates = append(f.updates, msg.SkyVariantName())
		f.mu.Unlock()
		return SkyTuple2{V0: model, V1: cmdT{kind: "none"}}
	}
	var update any = typedUpdate
	if !typed {
		update = func(msg, model any) any { return typedUpdate(msg.(dsTest_Msg), model) }
	}
	cfg := map[string]any{}
	if declared != nil {
		cfg = Live_withDirectSendAllowed(declared, cfg).(map[string]any)
	}
	f.app = &liveApp{
		update:     update,
		view:       viewFn,
		store:      newMemoryStore(30 * time.Minute),
		locker:     newSessionLocker(),
		msgTags:    map[string]int{},
		directSend: directSendSet(fieldOrNil(cfg, "DirectSend")),
	}
	want := dsMsgAdt
	if !typed {
		want = ""
	}
	if got := f.app.expectedMsgAdt(); got != want {
		t.Fatalf("expectedMsgAdt = %q, want %q", got, want)
	}
	tree := sky_call(viewFn, "seed").(VNode)
	assignSkyIDs(&tree, "r")
	handlers := map[string]any{}
	_ = renderVNode(tree, handlers)
	for k := range handlers {
		if strings.HasSuffix(k, ".click") {
			f.hid = k
		}
	}
	if f.hid == "" {
		t.Fatalf("the view rendered no click handler: %v", handlers)
	}
	f.app.store.Set("sid-ds", &liveSession{
		model:     "seed",
		handlers:  handlers,
		prevTree:  &tree,
		sseCh:     make(chan sseFrame, 8),
		cancelSub: make(chan struct{}),
	})
	return f
}

func (f *dsFixture) post(t *testing.T, body string) *httptest.ResponseRecorder {
	t.Helper()
	req := httptest.NewRequest(http.MethodPost, "/_sky/event", strings.NewReader(body))
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Cookie", "sky_sid=sid-ds")
	rr := httptest.NewRecorder()
	f.app.handleEvent(rr, req)
	return rr
}

// An undeclared constructor is refused with 403 before update runs. The log
// names the constructor once and never the arguments.
func TestDirectSend_UndeclaredConstructorIsRefused(t *testing.T) {
	f := newDsFixture(t, nil)
	var rr, rr2 *httptest.ResponseRecorder
	logged := captureStderr(t, func() {
		rr = f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"Saved","args":["secret-payload"]}`)
		rr2 = f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["secret-payload"]}`)
	})
	for _, r := range []*httptest.ResponseRecorder{rr, rr2} {
		if r.Code != http.StatusForbidden {
			t.Fatalf("status = %d, want 403: %s", r.Code, r.Body.String())
		}
		if got := r.Header().Get("X-Sky-Live"); got != "1" {
			t.Fatalf("X-Sky-Live = %q, want \"1\"", got)
		}
		if !strings.Contains(r.Body.String(), `App.withDirectSend [ "Saved" ]`) {
			t.Fatalf("the reply must name the fix, got %q", r.Body.String())
		}
	}
	if got := f.seen(); len(got) != 0 {
		t.Fatalf("update ran for a refused direct-send: %v", got)
	}
	if n := strings.Count(logged, `"Saved" refused`); n != 1 {
		t.Fatalf("the refusal must be logged once, got %d times:\n%s", n, logged)
	}
	if strings.Contains(logged, "secret-payload") {
		t.Fatalf("the log must not contain the arguments:\n%s", logged)
	}
}

// A declared constructor reaches update with its decoded argument.
func TestDirectSend_DeclaredConstructorDispatches(t *testing.T) {
	f := newDsFixture(t, []any{"AuthChanged"})
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"AuthChanged","args":["token"]}`)
	if rr.Code != http.StatusOK {
		t.Fatalf("status = %d, want 200: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 1 || got[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", got)
	}
	// Declaring one constructor does not open the others.
	rr = f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["x"]}`)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("an undeclared constructor beside a declared one: status = %d, want 403", rr.Code)
	}
	if got := f.seen(); len(got) != 1 {
		t.Fatalf("update ran for the undeclared constructor: %v", got)
	}
}

// Events the view binds carry a handler id and need no declaration.
func TestDirectSend_HandlerIdEventsAreUnaffected(t *testing.T) {
	f := newDsFixture(t, nil)
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"Clicked","args":[],"handlerId":"`+f.hid+`"}`)
	if rr.Code != http.StatusOK {
		t.Fatalf("status = %d, want 200: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 1 || got[0] != "Clicked" {
		t.Fatalf("update saw %v, want [Clicked]", got)
	}
}

// The runtime's own `__sky*` sentinels keep their behaviour with no
// declaration: a no-op 204, and update does not run.
func TestDirectSend_SkySentinelsAreUnaffected(t *testing.T) {
	f := newDsFixture(t, nil)
	for _, m := range []string{"__skySessionPing", "__skyFragment"} {
		rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"`+m+`","args":[]}`)
		if rr.Code != http.StatusNoContent {
			t.Fatalf("%s: status = %d, want 204: %s", m, rr.Code, rr.Body.String())
		}
	}
	rr := f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"__skyResync","args":[]}`)
	if rr.Code != http.StatusOK || !strings.Contains(rr.Body.String(), "<button") {
		t.Fatalf("__skyResync: status = %d, want 200 with the view: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 0 {
		t.Fatalf("a sentinel reached update: %v", got)
	}
}

// An unknown name keeps its 400, declared or not.
func TestDirectSend_UnknownConstructorStays400(t *testing.T) {
	f := newDsFixture(t, []any{"NoSuchMsg"})
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"NoSuchMsg","args":[]}`)
	if rr.Code != http.StatusBadRequest {
		t.Fatalf("status = %d, want 400: %s", rr.Code, rr.Body.String())
	}
	if !strings.Contains(rr.Body.String(), "unknown Msg constructor") {
		t.Fatalf("body = %q, want the unknown-constructor error", rr.Body.String())
	}
}

// The unload beacon's batch takes the same allowlist: an undeclared entry is
// dropped, a declared entry dispatches.
func TestDirectSend_BatchUsesTheAllowlist(t *testing.T) {
	f := newDsFixture(t, []any{"AuthChanged"})
	logged := captureStderr(t, func() {
		rr := f.post(t, `{"sessionId":"sid-ds","batch":[`+
			`{"seq":1,"msg":"Saved","args":["forged"]},`+
			`{"seq":2,"msg":"AuthChanged","args":["token"]}]}`)
		if rr.Code != http.StatusNoContent {
			t.Fatalf("batch status = %d, want 204", rr.Code)
		}
	})
	if got := f.seen(); len(got) != 1 || got[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", got)
	}
	if !strings.Contains(logged, `"Saved" refused (batched)`) || strings.Contains(logged, "forged") {
		t.Fatalf("want one refusal line without the arguments, got:\n%s", logged)
	}
}

// A declared name that is not a constructor of the Msg type is reported at
// boot (a typo would otherwise fail in silence).
func TestDirectSend_BootWarnsAboutAnUnknownName(t *testing.T) {
	f := newDsFixture(t, []any{"AuthChanged", "AuthChnged"})
	var unknown []string
	logged := captureStderr(t, func() { unknown = f.app.checkDirectSendNames() })
	if len(unknown) != 1 || unknown[0] != "AuthChnged" {
		t.Fatalf("unknown = %v, want [AuthChnged]", unknown)
	}
	if !strings.Contains(logged, `App.withDirectSend names "AuthChnged"`) {
		t.Fatalf("boot warning missing:\n%s", logged)
	}
}

// Live.withDirectSendAllowed sets the config field that buildLiveServer reads.
func TestDirectSend_BuilderSetsTheConfigField(t *testing.T) {
	cfg := Live_withDirectSendAllowed([]any{"A", "B"}, map[string]any{})
	set := directSendSet(fieldOrNil(cfg, "DirectSend"))
	if len(set) != 2 {
		t.Fatalf("directSendSet = %v, want {A, B}", set)
	}
	if directSendSet(fieldOrNil(map[string]any{}, "DirectSend")) != nil {
		t.Fatalf("no declaration must accept no constructor")
	}
}

// The browser client keeps the page when the server refuses an event with a
// 4xx (a refused direct-send, an unknown constructor). It used to patch the
// error text in as the view, which blanked the page. A 200 reply still
// patches. Driven in node against the real client.
func TestLiveJS_RefusedEventKeepsThePage(t *testing.T) {
	node := requireNode(t)
	harness := `
const vm = require("vm");
const fs = require("fs");
const src = fs.readFileSync(process.argv[2], "utf8");
const warns = [];
let reply = null;
function Headers(h) { this.h = h || {}; }
Headers.prototype.get = function (k) { return this.h[k] === undefined ? null : this.h[k]; };
const sandbox = {
  console: { warn(m) { warns.push(String(m)); }, log() {}, error() {} },
  setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {},
  sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  location: { pathname: "/", href: "http://x/", reload() {} },
  navigator: {},
  document: {
    readyState: "loading",
    getElementById: (id) => id === "sky-live-cfg" ? { textContent: JSON.stringify({ sid: "S", tab: "tab-A", csrf: "tok" }) } : null,
    addEventListener() {}, querySelector: () => null, querySelectorAll: () => [],
    body: null, activeElement: null, visibilityState: "visible",
  },
  EventSource: function () { this.addEventListener = () => {}; this.close = () => {}; },
  fetch: () => Promise.resolve(reply),
  Uint8Array, JSON, Math, Date, Promise, Object, Array, String, Number, parseInt, encodeURIComponent,
};
sandbox.window = sandbox;
sandbox.window.addEventListener = () => {};
sandbox.window.crypto = { getRandomValues: (b) => { for (let i = 0; i < b.length; i++) b[i] = i; return b; } };
vm.createContext(sandbox);
vm.runInContext(src, sandbox);
const g = (n) => vm.runInContext(n, sandbox);
g('var __dsPatched = []; __skyPatch = function (t) { __dsPatched.push(t); }; __skyHandleResponse = function (s, a, apply) { apply(); };');
const settle = async () => { for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r)); };
(async () => {
  const out = {};
  reply = { ok: false, status: 403, headers: new Headers({ "X-Sky-Live": "1", "Content-Type": "text/plain; charset=utf-8" }), text: async () => "Msg constructor \"Saved\" is not accepted by direct-send." };
  g('__skyPostEventNow({sessionId: "S", seq: 1, msg: "Saved", args: [], handlerId: ""})');
  await settle();
  out.refusedPatches = g('__dsPatched.length');
  out.warned = warns.some((w) => w.indexOf("event refused (403)") >= 0);
  reply = { ok: true, status: 200, headers: new Headers({ "X-Sky-Live": "1", "Content-Type": "text/html" }), text: async () => "<p>view</p>" };
  g('__skyPostEventNow({sessionId: "S", seq: 2, msg: "AuthChanged", args: [], handlerId: ""})');
  await settle();
  out.okPatches = g('__dsPatched.length');
  process.stdout.write(JSON.stringify(out));
})().catch((e) => { process.stdout.write("HARNESS-ERROR " + e.stack); process.exit(1); });
`
	dir := t.TempDir()
	jsPath := dir + "/client.js"
	harnessPath := dir + "/harness.js"
	if err := os.WriteFile(jsPath, []byte(liveClientJS), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(harnessPath, []byte(harness), 0o600); err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command(node, harnessPath, jsPath).CombinedOutput()
	if err != nil {
		t.Fatalf("node harness failed: %v\n%s", err, out)
	}
	got := string(out)
	for _, want := range []string{`"refusedPatches":0`, `"warned":true`, `"okPatches":1`} {
		if !strings.Contains(got, want) {
			t.Errorf("refused event: missing %s in %s", want, got)
		}
	}
}

// Std.App hands the runtime an `any`-typed adapter of update, so update's
// signature does not name the Msg type. A declared direct-send still resolves
// before any event has run: the Msg type is read from the server's own render
// (the session's handler map). Before, every such direct-send was "unknown
// Msg constructor" unless a view event had dispatched that constructor first.
func TestDirectSend_UntypedUpdateLearnsTheMsgTypeFromTheView(t *testing.T) {
	f := newDsFixtureWith(t, []any{"AuthChanged"}, false)
	rr := f.post(t, `{"sessionId":"sid-ds","seq":1,"msg":"AuthChanged","args":["token"]}`)
	if rr.Code != http.StatusOK {
		t.Fatalf("declared direct-send with an untyped update: status = %d, want 200: %s", rr.Code, rr.Body.String())
	}
	if got := f.seen(); len(got) != 1 || got[0] != "AuthChanged" {
		t.Fatalf("update saw %v, want [AuthChanged]", got)
	}
	if got, _ := f.app.learnedMsgAdt.Load().(string); got != dsMsgAdt {
		t.Fatalf("learned Msg ADT = %q, want %q", got, dsMsgAdt)
	}
	rr = f.post(t, `{"sessionId":"sid-ds","seq":2,"msg":"Saved","args":["x"]}`)
	if rr.Code != http.StatusForbidden {
		t.Fatalf("undeclared direct-send with an untyped update: status = %d, want 403", rr.Code)
	}
	if got := f.seen(); len(got) != 1 {
		t.Fatalf("update ran for the undeclared constructor: %v", got)
	}
}

// adtOfVariant matches the variant's exact Go type, so a constructor name
// another ADT shares does not decide the answer.
func TestDirectSend_AdtOfVariantMatchesTheGoType(t *testing.T) {
	dsRegister()
	registerNsFixtures()
	if got := adtOfVariant(dsTest_Msg_Saved_V{}); got != dsMsgAdt {
		t.Fatalf("adtOfVariant(Saved) = %q, want %q", got, dsMsgAdt)
	}
	// "Submit" is a constructor of two ADTs; each variant type finds its own.
	if got := adtOfVariant(nsTest_AppMsg_Submit_V{}); got != nsAppMsgAdt {
		t.Fatalf("adtOfVariant(AppMsg.Submit) = %q, want %q", got, nsAppMsgAdt)
	}
	if got := adtOfVariant(nsTest_Widget_Submit_V{}); got != nsWidgetAdt {
		t.Fatalf("adtOfVariant(Widget.Submit) = %q, want %q", got, nsWidgetAdt)
	}
	if got := adtOfVariant("not a variant"); got != "" {
		t.Fatalf("adtOfVariant(string) = %q, want \"\"", got)
	}
}
