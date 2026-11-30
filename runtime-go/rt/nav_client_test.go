//go:build !js

package rt

import (
	"os"
	"os/exec"
	"strings"
	"testing"
)

// The browser half of Std.Nav on Sky.Live (live_client_asset.go
// __skyNavApply and the SSE "nav" listener), in node against the Sky.Live
// client with a stub location, History API and fetch:
//
//  1. pushUrl to another path fetches the page like a sky-nav link (the
//     X-Sky-Nav header), then pushes the URL and patches;
//  2. replaceUrl to another path fetches the page and replaces the entry
//     (no new history entry);
//  3. replaceUrl "#" clears the fragment: no fetch, no new entry, and the
//     change is reported to Sub.onFragment;
//  4. pushUrl "#sec" moves only the fragment: no fetch, one new entry,
//     reported to Sub.onFragment;
//  5. a URL off this site is refused: no fetch, no history change, an error
//     in the console;
//  6. a page fetch the server refuses falls back to a real navigation, but
//     the app's NotFound page (404 with X-Sky-View) is patched in;
//  7. the SSE "nav" frame waits for the events this tab already sent: it
//     runs after the event POST chain.
func TestNavJS_LiveClientAppliesNavigation(t *testing.T) {
	node := requireNode(t)
	harness := `
const vm = require("vm");
const fs = require("fs");
const src = fs.readFileSync(process.argv[2], "utf8");
let cur = new URL("http://x.test/a?q=1");
const pushes = [], replaces = [], fetches = [], errors = [], assigned = [], frags = [];
const location = {
  get href() { return cur.href; }, get origin() { return cur.origin; },
  get pathname() { return cur.pathname; }, get search() { return cur.search; },
  get hash() { return cur.hash; },
  reload() {}, assign(u) { assigned.push(["assign", u]); }, replace(u) { assigned.push(["replace", u]); },
};
const history = {
  state: null,
  pushState(s, _t, u) { pushes.push(u); cur = new URL(u, cur.href); },
  replaceState(s, _t, u) { replaces.push(u); cur = new URL(u, cur.href); },
};
let fetchStatus = 200, fetchView = null;
const sse = {};
const sandbox = {
  console: { warn() {}, log() {}, error(m) { errors.push(String(m)); } },
  setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {},
  sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  location, history, URL,
  navigator: {},
  document: {
    readyState: "loading",
    getElementById: (id) => id === "sky-live-cfg" ? { textContent: JSON.stringify({ sid: "S", tab: "T", csrf: "c" }) } : null,
    addEventListener() {}, querySelector: () => null, querySelectorAll: () => [],
    body: null, activeElement: null, visibilityState: "visible",
  },
  EventSource: function () { this.addEventListener = (ev, fn) => { sse[ev] = fn; }; this.close = () => {}; },
  fetch: (u, opts) => {
    fetches.push([String(u), opts && opts.headers ? opts.headers["X-Sky-Nav"] || "" : ""]);
    return Promise.resolve({ ok: fetchStatus === 200, status: fetchStatus, headers: { get: (k) => (k === "X-Sky-View" ? fetchView : null) },
      text: async () => "<p>page</p>", json: async () => ({}) });
  },
  Uint8Array, JSON, Math, Date, Promise, Object, Array, String, Number, parseInt, encodeURIComponent,
};
sandbox.window = sandbox;
sandbox.window.addEventListener = () => {};
sandbox.window.crypto = { getRandomValues: (b) => b };
vm.createContext(sandbox);
vm.runInContext(src, sandbox);
const g = (n) => vm.runInContext(n, sandbox);
sandbox.__navFrag = (h) => frags.push(h);
g("__skySendFragment = function () { __navFrag(String(window.location.hash || '')); }");
const fails = []; let ran = 0;
function T(name, got, want) { ran++; const a = JSON.stringify(got), b = JSON.stringify(want); if (a !== b) fails.push(name + ": got " + a + ", want " + b); }
const reset = () => { for (const a of [pushes, replaces, fetches, errors, assigned, frags]) a.length = 0; };
const tick = () => new Promise((r) => setImmediate(r));
(async () => {
  // 1
  await g("__skyNavApply")("/b?x=1", false);
  T("pushUrl to another path fetches the page like a sky-nav link", fetches, [["/b?x=1", "1"]]);
  T("then pushes the URL", [pushes, replaces, location.pathname + location.search], [["/b?x=1"], [], "/b?x=1"]);
  // 2
  reset();
  await g("__skyNavApply")("/c", true);
  T("replaceUrl to another path fetches the page and replaces the entry", [fetches, pushes, replaces], [[["/c", "1"]], [], ["/c"]]);
  // 3
  history.pushState(null, "", "/c#frag"); reset();
  await g("__skyNavApply")("#", true);
  T("replaceUrl \"#\" clears the fragment without a fetch or an entry", [fetches, pushes, replaces, location.href], [[], [], ["/c"], "http://x.test/c"]);
  T("the cleared fragment is reported", frags, [""]);
  // 4
  reset();
  await g("__skyNavApply")("#sec", false);
  T("pushUrl #sec moves only the fragment", [fetches, pushes, location.hash, frags], [[], ["/c#sec"], "#sec", ["#sec"]]);
  // 5
  reset();
  await g("__skyNavApply")("https://evil.test/x", false);
  await g("__skyNavApply")("//evil.test/x", false);
  T("a URL off this site is refused", [fetches, pushes, replaces, location.href], [[], [], [], "http://x.test/c#sec"]);
  T("with an error each", errors.filter((e) => e.indexOf("NavRejectedUrl") >= 0).length, 2);
  // 6
  reset(); fetchStatus = 404;
  await g("__skyNavApply")("/gone", false);
  T("a refused page fetch falls back to a real navigation", [assigned, pushes], [[["assign", "/gone"]], []]);
  // 6b: the app's NotFound page comes with 404 and its render id; it is a
  // page, patched in like any other.
  reset(); fetchView = "v9";
  await g("__skyNavApply")("/nowhere", false);
  T("the NotFound page (404 + X-Sky-View) is patched in", [assigned, pushes, g("__skyView")], [[], ["/nowhere"], "v9"]);
  fetchStatus = 200; fetchView = null;
  // 7
  reset();
  let release;
  g("__skyPostChain = new Promise(function (r) { __navRelease = r; })".replace("__navRelease", "globalThis.__navRelease"));
  release = sandbox.__navRelease;
  g("__skyInit()");
  g("__skyOpenSSE()");
  sse["nav"]({ data: JSON.stringify({ url: "/d", replace: false }) });
  await tick();
  T("the nav frame waits for the in-flight event POSTs", fetches, []);
  release(); await tick(); await tick(); await tick();
  T("then routes", [fetches, pushes], [[["/d", "1"]], ["/d"]]);
  process.stdout.write(JSON.stringify({ ran, fails }));
})().catch((e) => { process.stdout.write(JSON.stringify({ ran, fails: fails.concat(["threw: " + e.stack]) })); });
`
	dir := t.TempDir()
	if err := os.WriteFile(dir+"/client.js", []byte(liveClientJS), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(dir+"/harness.js", []byte(harness), 0o600); err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command(node, dir+"/harness.js", dir+"/client.js").CombinedOutput()
	if err != nil {
		t.Fatalf("node harness failed: %v\n%s", err, out)
	}
	got := string(out)
	if !strings.Contains(got, `"fails":[]`) || strings.Contains(got, `"ran":0`) {
		t.Fatalf("Std.Nav client contract: %s", got)
	}
}

// A page that is leaving keeps the navigation the user started (#350 flake
// work, v0.32.4). WebKit cancels a fetch in flight when the page starts to
// unload. The client used to answer that failure with a full page load of the
// URL it was fetching, which replaced the navigation the user had started (a
// plain link, a typed address, a form). In node, with a stub window whose
// listeners and timers the harness drives:
//
//  1. Std.Nav (__skyNavApply): the page fetch fails after beforeunload, and
//     the client does not navigate;
//  2. the same for a refused (non-page) answer while leaving;
//  3. the leaving window ends with the page still here (a download, a 204):
//     the held fallback navigation then runs, as before;
//  4. the page was hidden (it unloaded or went to the back/forward cache):
//     the held fallback never runs;
//  5. a sky-nav link click whose fetch fails while leaving does not navigate;
//  6. a fetch failure while the page is not leaving still falls back to a
//     real navigation (unchanged);
//  7. that fallback navigation is the client's own location change, and may
//     be a download, which leaves the page in place: the beforeunload it
//     causes does not open the leaving window, so the next failed page fetch
//     still falls back at once instead of 5 s later;
//  8. a beforeunload the client did not cause (the user's own navigation)
//     still opens the window.
func TestNavJS_LeavingPageKeepsTheUsersNavigation(t *testing.T) {
	node := requireNode(t)
	harness := `
const vm = require("vm");
const fs = require("fs");
const src = fs.readFileSync(process.argv[2], "utf8");
let cur = new URL("http://x.test/a");
const assigned = [];
const location = {
  // A browser fires beforeunload when a script sets the location (and then
  // downloads, or loads the page); unloadOnAssign makes the stub do so too.
  get href() { return cur.href; }, set href(u) { assigned.push(["href", String(u)]); if (unloadOnAssign) fire("beforeunload"); },
  get origin() { return cur.origin; },
  get pathname() { return cur.pathname; }, get search() { return cur.search; },
  get hash() { return cur.hash; },
  reload() { assigned.push(["reload"]); }, assign(u) { assigned.push(["assign", u]); }, replace(u) { assigned.push(["replace", u]); },
};
const history = { state: null, pushState(s, _t, u) { cur = new URL(u, cur.href); }, replaceState(s, _t, u) { cur = new URL(u, cur.href); } };
let mode = "reject", unloadOnAssign = false;
const winL = {}, docL = {};
let timers = [];
const sandbox = {
  console: { warn() {}, log() {}, error() {} },
  setTimeout: (fn, ms) => { timers.push({ fn, ms }); return timers.length; }, clearTimeout() {},
  setInterval: () => 0, clearInterval() {},
  sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  location, history, URL, navigator: {},
  document: {
    readyState: "loading",
    getElementById: (id) => id === "sky-live-cfg" ? { textContent: JSON.stringify({ sid: "S", tab: "T", csrf: "c" }) } : null,
    addEventListener(ev, fn) { (docL[ev] = docL[ev] || []).push(fn); }, querySelector: () => null, querySelectorAll: () => [],
    body: null, activeElement: null, visibilityState: "visible",
  },
  EventSource: function () { this.addEventListener = () => {}; this.close = () => {}; },
  fetch: () => mode === "reject" ? Promise.reject(new TypeError("Load failed"))
    : Promise.resolve({ ok: false, status: 503, headers: { get: () => null }, text: async () => "", json: async () => ({}) }),
  Uint8Array, JSON, Math, Date, Promise, Object, Array, String, Number, parseInt, encodeURIComponent,
};
sandbox.window = sandbox;
sandbox.window.addEventListener = (ev, fn) => { (winL[ev] = winL[ev] || []).push(fn); };
sandbox.window.crypto = { getRandomValues: (b) => b };
vm.createContext(sandbox);
vm.runInContext(src, sandbox);
const g = (n) => vm.runInContext(n, sandbox);
const fire = (ev, e) => (winL[ev] || []).forEach((f) => f(e || {}));
const fails = []; let ran = 0;
function T(name, got, want) { ran++; const a = JSON.stringify(got), b = JSON.stringify(want); if (a !== b) fails.push(name + ": got " + a + ", want " + b); }
const tick = async () => { for (let i = 0; i < 6; i++) await new Promise((r) => setImmediate(r)); };
const reset = () => { assigned.length = 0; timers = []; g("__skyLeavingUntil = 0"); g("__skySelfNavAt = -Infinity"); };
// Run the held timers as if their delay had passed.
const runTimers = () => { const ts = timers; timers = []; g("__skyLeavingUntil = 0"); ts.forEach((t) => t.fn()); };
const click = (href) => {
  const a = { tagName: "A", hasAttribute: (n) => n === "sky-nav", getAttribute: () => href, parentElement: null };
  (docL["click"] || []).forEach((f) => f({ defaultPrevented: false, button: 0, target: a, preventDefault() {} }));
};
(async () => {
  // 1
  reset(); mode = "reject";
  fire("beforeunload");
  g("__skyNavApply")("/b", false); await tick();
  T("a cancelled Std.Nav fetch while leaving does not navigate", assigned, []);
  // 2
  reset(); mode = "refused";
  fire("beforeunload");
  g("__skyNavApply")("/b", false); await tick();
  T("a refused Std.Nav answer while leaving does not navigate", assigned, []);
  // 3
  reset(); mode = "reject";
  fire("beforeunload");
  g("__skyNavApply")("/b", true); await tick();
  runTimers();
  T("the page stayed (a download): the held fallback runs", assigned, [["replace", "/b"]]);
  // 4
  reset(); mode = "reject";
  fire("beforeunload");
  g("__skyNavApply")("/b", false); await tick();
  fire("pagehide", { persisted: true });
  runTimers();
  T("the page was hidden: the held fallback never runs", assigned, []);
  // 5
  reset(); mode = "reject";
  fire("beforeunload");
  click("/c"); await tick();
  T("a cancelled sky-nav fetch while leaving does not navigate", assigned, []);
  // 6
  reset(); mode = "reject";
  g("__skyNavApply")("/b", false); await tick();
  click("/c"); await tick();
  T("a failed fetch on a page that stays still navigates", assigned, [["assign", "/b"], ["href", "/c"]]);
  // 7
  reset(); mode = "reject"; unloadOnAssign = true;
  click("/report.csv"); await tick();
  T("the client's own location change does not open the leaving window", g("__skyLeavingUntil"), 0);
  g("__skyNavApply")("/b", false); await tick();
  T("after a download, a failed fetch falls back at once", assigned, [["href", "/report.csv"], ["assign", "/b"]]);
  unloadOnAssign = false;
  // 8
  reset();
  g("__skySelfNavigate")(() => {});
  fire("beforeunload"); // the client's own: the mark is used up
  fire("beforeunload"); // the user's
  T("the user's own navigation opens the leaving window", g("__skyLeavingUntil") > Date.now(), true);
  process.stdout.write(JSON.stringify({ ran, fails }));
})().catch((e) => { process.stdout.write(JSON.stringify({ ran, fails: fails.concat(["threw: " + e.stack]) })); });
`
	dir := t.TempDir()
	if err := os.WriteFile(dir+"/client.js", []byte(liveClientJS), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(dir+"/harness.js", []byte(harness), 0o600); err != nil {
		t.Fatal(err)
	}
	out, err := exec.Command(node, dir+"/harness.js", dir+"/client.js").CombinedOutput()
	if err != nil {
		t.Fatalf("node harness failed: %v\n%s", err, out)
	}
	got := string(out)
	if !strings.Contains(got, `"fails":[]`) || strings.Contains(got, `"ran":0`) {
		t.Fatalf("a leaving page's navigation: %s", got)
	}
}
