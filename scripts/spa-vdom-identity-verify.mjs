#!/usr/bin/env node
// scripts/spa-vdom-identity-verify.mjs
//
// Browser e2e for the Sky.Spa DOM driver: node identity across the shared
// diff, the form-control payloads, the Elm rule for refused input, IME, labels,
// injected styles, hydration parity and route-param decoding. Drives the
// fixture rust/crates/sky/tests/fixtures/spa-vdom-identity (see its header for
// the finding each control pins) in real headless Chromium.
//
// With --live the app is the same fixture built for Sky.Live (--target web),
// and only the checks that exercise the SHARED diff and the stdlib run: node
// identity (F8, K2), select value (F4), injected styles (F6) and labels
// (UF-13). The Live client's own payload / input-authority / IME handling is covered
// by the Sky.Live suites.
//
// Usage: node scripts/spa-vdom-identity-verify.mjs <app> [--port N] [--live]
// Exit: 0 PASS · 2 FAIL · 1 harness error.
import pw from "playwright";
const { chromium } = pw;
import { spawn } from "node:child_process";
import { guardChild } from "./lib/child-guard.mjs";
import { dirname } from "node:path";

function arg(name, def) {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
}
const BACKEND = process.argv[2];
if (!BACKEND) {
  console.error("usage: spa-vdom-identity-verify.mjs <backend-app> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9200"));
const BASE = `http://127.0.0.1:${PORT}`;
const BACKEND_DIR = dirname(dirname(BACKEND));
const LIVE = process.argv.includes("--live");

const proc = guardChild(spawn(BACKEND, [], { cwd: BACKEND_DIR, env: { ...process.env, PORT: String(PORT), SKY_LIVE_PORT: String(PORT) } }));
let serverLog = "";
proc.stdout.on("data", (d) => (serverLog += d));
proc.stderr.on("data", (d) => (serverLog += d));
const listening = new Promise((res) => proc.stdout.on("data", (d) => /listening/i.test(d.toString()) && res()));

const failures = [];
function check(ok, step, detail) {
  console.log(`${ok ? "ok  " : "FAIL"} ${step}${detail ? " — " + detail : ""}`);
  if (!ok) failures.push(step);
}

function watch(page, sink) {
  page.on("pageerror", (e) => sink.push(`[pageerror] ${e.message}`));
  page.on("console", (m) => {
    const t = m.text();
    if ((t.includes("[sky.spa]") || t.includes("[sky.live]")) && (m.type() === "warning" || m.type() === "error")) sink.push(`[${m.type()}] ${t}`);
  });
}

const text = (page, sel) => page.locator(sel).first().innerText();
const logText = (page) => text(page, "#log");
const stateText = (page) => text(page, "#state");
// Sky.Live round-trips every event (and debounces typing), so it settles slower.
const settle = (page) => page.waitForTimeout(LIVE ? 700 : 150);

// A marker script set on the server nodes BEFORE the wasm boots. Every Sky page
// is served under the strict Content-Security-Policy (`script-src 'self'`, the
// default since v0.33.0), which blocks an inline <script>, so the marker is a
// same-origin script file the test serves itself: a classic script placed just
// before /wasm_exec.js runs in document order, as the inline one did.
async function markBeforeBoot(page, route, js) {
  const path = `/__e2e_mark_${Math.random().toString(36).slice(2)}.js`;
  await page.route(BASE + path, (r) => r.fulfill({ status: 200, contentType: "text/javascript", body: js }));
  const resp = await route.fetch();
  const served = await resp.text();
  const tag = `<script src="/wasm_exec.js">`;
  if (!served.includes(tag)) throw new Error(`markBeforeBoot: the page has no ${tag}`);
  await route.fulfill({ response: resp, body: served.replace(tag, `<script src="${path}"></script>` + tag) });
  return served;
}

async function boot(page, path = "/") {
  await page.goto(BASE + path, { waitUntil: LIVE ? "load" : "networkidle" });
  await page.waitForFunction(() => !document.documentElement.hasAttribute("data-sky-hydrating"), null, { timeout: 15000 });
  await page.waitForTimeout(300);
}

let browser;
try {
  await Promise.race([
    listening,
    new Promise((_, rej) => setTimeout(() => rej(new Error("backend never listened\n" + serverLog)), 20000)),
  ]);
  browser = await chromium.launch({ headless: true });

  // ── Home: identity, payloads, reconcile, labels, IME, styles ─────────
  {
    const page = await browser.newPage();
    const warn = [];
    watch(page, warn);
    const released = [];
    page.on("console", (m) => /released function/i.test(m.text()) && released.push(m.text()));
    await boot(page);

    check((await page.locator("#sel").inputValue()) === "c", "F5 select first paint shows the model value");

    // F8 — a sibling line appears above the field mid-typing.
    await page.locator("#vv").click();
    await page.keyboard.type("abcdefg", { delay: LIVE ? 120 : 40 });
    await settle(page);
    const vv = await page.locator("#vv").inputValue();
    const focused = await page.evaluate(() => document.activeElement && document.activeElement.id === "vv");
    const st = await stateText(page);
    check(vv === "abcdefg" && st.includes("vv=abcdefg") && focused,
      "F8 sibling insert above a focused input loses no keystroke and keeps focus",
      `value=${vv} focused=${focused} state=${st.split(" ")[0]}`);

    // K2 — the keyed row's key follows the model.
    await page.locator("#b-rekey").click();
    await settle(page);
    await page.locator("#kbtn").click();
    await settle(page);
    const lg = await logText(page);
    check(lg.endsWith("PickK:b"), "K2 a re-keyed row dispatches its new message", `log=${lg}`);

    // F4 — an option prepended before the chosen one.
    await page.locator("#b-addopt").click();
    await settle(page);
    check((await page.locator("#sel").inputValue()) === "c", "F4 select keeps the model value when options change");

    if (!LIVE) {
    // F10 — key payload.
    await page.locator("#kd").click();
    await page.keyboard.press("x");
    await settle(page);
    check((await logText(page)).includes("Key:x"), "F10 onKeyDown receives event.key");

    // F11 — onCheck gets a Bool.
    await page.locator("#ck").click();
    await settle(page);
    check((await logText(page)).includes("Chk:T"), "F11 onCheck receives the checked Bool");

    // Elm rule (UF-5 by design): the DOM is written only when the rendered
    // value CHANGES. update refuses input past 3 characters, so the model and
    // the render stay "abc" and the field keeps every keystroke the user made.
    await page.locator("#lim").click();
    await page.keyboard.type("abcde", { delay: 30 });
    await settle(page);
    const lim = await page.locator("#lim").inputValue();
    check(lim === "abcde" && (await stateText(page)).includes("lim=abc accept="),
      "Elm rule: a refused edit leaves the field as the user typed it", `value=${lim}`);
    await page.locator("#b-limset").click();
    await settle(page);
    const limSet = await page.locator("#lim").inputValue();
    check(limSet === "xyz", "Elm rule: a model value that changes is applied to the field", `value=${limSet}`);
    const lockBox = page.locator("#lock input[type=checkbox]");
    await lockBox.click();
    await settle(page);
    const lockChecked = await lockBox.isChecked();
    check(lockChecked && (await logText(page)).includes("SetLock"),
      "Elm rule: an ignored tick leaves the checkbox as the user left it", `checked=${lockChecked}`);
    await page.locator("#b-lockflip").click();  // model False -> True
    await settle(page);
    await page.locator("#b-lockflip").click();  // model True -> False: checked removed
    await settle(page);
    const lockAfter = await lockBox.isChecked();
    check(!lockAfter, "Elm rule: a checked value that changes is applied to the checkbox", `checked=${lockAfter}`);

    }

    // UF-13 — the caption text is a real label.
    await page.getByText("Accept terms", { exact: true }).click();
    await settle(page);
    check((await stateText(page)).includes("accept=T"), "UF-13 clicking a checkbox caption ticks it");
    await page.getByText("Beta", { exact: true }).click();
    await settle(page);
    check((await stateText(page)).includes("colour=b"), "UF-13 clicking a radio option's text picks it");

    if (!LIVE) {
    // UF-11 — IME: pre-edit is not dispatched, the committed text is, once.
    await page.locator("#ime").click();
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("Input.imeSetComposition", { text: "k", selectionStart: 1, selectionEnd: 1 });
    await cdp.send("Input.imeSetComposition", { text: "か", selectionStart: 1, selectionEnd: 1 });
    await cdp.send("Input.insertText", { text: "か" });
    await settle(page);
    const imeLog = (await logText(page)).split(",").filter((s) => s.startsWith("Ime:"));
    const imeVal = await page.locator("#ime").inputValue();
    check(imeLog.length === 1 && imeLog[0] === "Ime:か" && imeVal === "か",
      "UF-11 IME pre-edit is not dispatched; the committed text is, once", `dispatched=${JSON.stringify(imeLog)} value=${imeVal}`);

    }

    // W1 — rows appear after an RPC reply in the slot of a placeholder button
    // whose handler differs; the diff keeps that node and rebinds it. A row
    // button pressed afterwards must dispatch, with no released js.Func left
    // attached ("call to released function" on every click).
    await page.locator("#b-loadrows").click();
    await page.locator("#row-b").waitFor({ timeout: 10000 });
    await settle(page);
    await page.locator("#row-a").click();
    await settle(page);
    await page.locator("#row-b").click();
    await settle(page);
    const rowLog = await logText(page);
    check(rowLog.includes("OpenRow:a") && rowLog.includes("OpenRow:b") && released.length === 0,
      "W1 a row button that appeared after an RPC reply dispatches with no released-function call",
      `log=${rowLog.slice(0, 80)} released=${released.length}`);

    // F6 — the injected hover style follows the model.
    const hovCss = () => page.evaluate(() => {
      const id = document.querySelector("#hov").getAttribute("sky-id");
      const st = [...document.querySelectorAll("style[data-sky-pc]")].find((s) => s.getAttribute("data-sky-pc") === id);
      return st ? st.textContent : "";
    });
    const before = await hovCss();
    await page.locator("#b-toggle").click();
    await settle(page);
    const after = await hovCss();
    check(before !== "" && after !== "" && before !== after, "F6 the injected hover <style> follows the model");

    if (!LIVE) {
    // SPA-5 — client-side navigation to a non-ASCII route param.
    await page.evaluate(() => {
      const a = document.createElement("a");
      a.href = "/u/J%C3%B6rg";
      a.id = "go-user";
      a.textContent = "user";
      document.body.appendChild(a);
    });
    await page.locator("#go-user").click();
    await settle(page);
    const nav = `${await text(page, "#uname")} ${await text(page, "#ulen")}`;
    check(nav === "name=Jörg len=4", "SPA-5 client navigation decodes the route param like the server", nav);
    }

    check(warn.length === 0, "no [sky.spa] warnings or page errors on Home", warn.join(" | "));
    await page.close();
  }

  // ── SPA-5: cold load of the route — server and client agree ──────────
  if (!LIVE) {
    const page = await browser.newPage();
    const warn = [];
    watch(page, warn);
    await boot(page, "/u/J%C3%B6rg");
    const cold = `${await text(page, "#uname")} ${await text(page, "#ulen")}`;
    check(cold === "name=Jörg len=4", "SPA-5 cold load shows the decoded route param", cold);
    check(!warn.some((w) => w.includes("hydrate skipped")), "SPA-5 cold load hydrates (server and client first views agree)", warn.join(" | "));
    await page.close();
  }

  // ── Back / Forward (popstate) runs onNavigate — both targets ─────────
  // Sky.Spa fires onNavigate on the client; Sky.Live fires it on the server
  // for the nav GET the popstate makes. Either way the app sees one Msg per
  // step and shows the page of the URL.
  {
    const page = await browser.newPage();
    await boot(page, "/u/a");
    const navsOf = async () => (await text(page, "#navs")).split(",").filter((s) => s !== "");
    const before = await navsOf();
    check(JSON.stringify(before) === JSON.stringify(["u:a"]),
      "onNavigate runs once for the first paint of a route", JSON.stringify(before));
    await page.evaluate(() => history.pushState({}, "", "/u/b"));
    await page.evaluate(() => history.back()); // popstate → /u/a
    await page.waitForTimeout(LIVE ? 900 : 400);
    await page.evaluate(() => history.forward()); // popstate → /u/b
    await page.waitForTimeout(LIVE ? 900 : 400);
    const shown = await text(page, "#uname");
    const after = await navsOf();
    check(shown === "name=b" && after.length === before.length + 2 &&
      JSON.stringify(after.slice(-2)) === JSON.stringify(["u:a", "u:b"]),
      "popstate routes the page and runs onNavigate once per Back / Forward",
      `page=${shown} before=${JSON.stringify(before)} after=${JSON.stringify(after)}`);
    await page.close();
  }

  // ── Hydration of a typical Std.Ui page (register M) ───────────────────
  // /plain holds adjacent text runs (the server writes them back to back, so
  // the browser parses ONE text node where the client tree holds several), a
  // Ui.paragraph with a link, a text input and a valued textarea. Each of
  // these used to make the client refuse the SSR DOM ("hydrate skipped, full
  // rebuild: adjacent text" / "textarea value") and rebuild the page. A marker
  // set on the server nodes BEFORE the wasm boots must survive the boot.
  if (!LIVE) {
    const page = await browser.newPage();
    const warn = [];
    watch(page, warn);
    await page.route(BASE + "/plain", (route) => markBeforeBoot(page, route,
      `for (const s of ["#hy-p", "#hy-para", "#hy-in", "#notes"]) { const n = document.querySelector(s); if (n) n.__skySsr = 1; }` +
      `const p = document.querySelector("#hy-p"); if (p && p.firstChild) p.firstChild.__skySsr = 1;`));
    await boot(page, "/plain");
    check(!warn.some((w) => w.includes("hydrate skipped")), "a page with adjacent text, a paragraph, inputs and a valued textarea hydrates", warn.join(" | "));
    const kept = await page.evaluate(() => {
      const p = document.querySelector("#hy-p");
      return {
        els: ["#hy-p", "#hy-para", "#hy-in", "#notes"].every((s) => document.querySelector(s)?.__skySsr === 1),
        text: p?.firstChild?.__skySsr === 1,
        nodes: p ? p.childNodes.length : -1,
      };
    });
    check(kept.els && kept.text, "hydration keeps the server-rendered element and text nodes", JSON.stringify(kept));
    check(kept.nodes === 4, "a server text run is split into the client's text nodes", `childNodes=${kept.nodes}`);
    check((await text(page, "#hy-p")) === "Hello, a! dark=no", "the split text run shows the server text", await text(page, "#hy-p"));
    check((await page.locator("#notes").inputValue()) === "notes", "a hydrated valued textarea shows its value");
    check((await page.locator("#sel2").inputValue()) === "c", "F5 select first paint on the hydrate path shows the model value");
    await page.locator("#b-toggle").click();
    await settle(page);
    check((await text(page, "#hy-p")) === "Hello, a! dark=yes", "a hydrated text run follows the model", await text(page, "#hy-p"));
    await page.locator("#hy-in").fill("Ada");
    await settle(page);
    check((await page.locator("#hy-in").inputValue()) === "Ada", "a hydrated text input keeps what the user types");
    check(warn.length === 0, "no [sky.spa] warnings or page errors on /plain", warn.join(" | "));
    await page.close();
  }

  // ── Hydration of shapes the HTML parser restructured (a real app) ────
  // /nested holds a paragraph whose link label is an `el` (Std.Ui emitted
  // <p><a><div>, and the parser closed the <p> at the <div>: "server DOM has
  // fewer children at …#p.1#a"), block elements inside a paragraph, and a
  // sign-in Ui.form. The request carries the CSRF cookie, as every page load
  // after a visitor's first does: the server used to add a hidden
  // `__sky_csrf` input as the form's first child ("tag differs at
  // …#form.0#div: server <input>, client <div>"). Both made the client rebuild.
  if (!LIVE) {
    const ctx = await browser.newContext();
    await ctx.addCookies([{ name: "__sky_csrf", value: "e2e-csrf-token", url: BASE }]);
    const page = await ctx.newPage();
    const warn = [];
    watch(page, warn);
    let served = "";
    await page.route(BASE + "/nested", async (route) => {
      served = await markBeforeBoot(page, route,
        `for (const s of ["#nest-cookie", "#nest-blocks", "#nest-form"]) { const n = document.querySelector(s); if (n) n.__skySsr = 1; }`);
    });
    await boot(page, "/nested");
    check(served.includes("data-sky-ssr") && served.includes("nest-form"), "/nested is server-rendered");
    check(!warn.some((w) => w.includes("hydrate skipped")),
      "a link-with-el-label paragraph, blocks in a paragraph and a form served with the CSRF cookie hydrate", warn.join(" | "));
    const kept = await page.evaluate(() => ["#nest-cookie", "#nest-blocks", "#nest-form"].every((s) => document.querySelector(s)?.__skySsr === 1));
    check(kept, "hydration keeps the server-rendered paragraph and form nodes");
    const inPara = await page.evaluate(() => {
      const a = document.querySelector("#nest-cookie a");
      return !!a && a.closest("p")?.id === "nest-cookie" && a.textContent === "privacy policy";
    });
    check(inPara, "the link and its label stay inside the paragraph");
    // The server's CSRF token input stays the form's first child through
    // hydration and through children reconciles of the form (a child inserted
    // before the fields, then removed), so a native POST stays valid.
    const tokenFirst = () => page.evaluate(() => {
      const f = document.querySelector("#nest-form");
      const t = f && f.firstElementChild;
      return !!t && t.tagName === "INPUT" && t.type === "hidden" && t.name === "__sky_csrf" && t.value === "e2e-csrf-token" &&
        f.querySelectorAll("input[name=__sky_csrf]").length === 1;
    });
    check(await tokenFirst(), "the hydrated SSR form keeps the server's CSRF token input first");
    await page.locator("#b-toggle").click();
    await settle(page);
    const extraIn = await page.locator("#nest-extra").count();
    check(extraIn === 1 && await tokenFirst(), "a re-render that inserts a form child keeps the CSRF token input first", `extra=${extraIn}`);
    await page.locator("#b-toggle").click();
    await settle(page);
    check((await page.locator("#nest-extra").count()) === 0 && await tokenFirst(),
      "a re-render that removes a form child keeps the CSRF token input first");
    await page.locator("#nest-form input[name=email]").fill("a@b.c");
    await page.locator("#nest-form input[name=password]").fill("pw");
    await page.locator("#nest-form button[type=submit]").click();
    await settle(page);
    check((await logText(page)).includes("SignIn:a@b.c"), "the hydrated sign-in form submits to update", await logText(page));
    check(warn.length === 0, "no [sky.spa] warnings or page errors on /nested", warn.join(" | "));
    await ctx.close();
  }

  // ── /fsel: a FOCUSED select (a real app's filter on a phone) ─────────
  // A phone keeps focus on a <select> after its picker closes. A pick that
  // changes a SIBLING's tag makes a patch on the common parent, which
  // contains the select. The open-select defence skipped it and the client
  // recorded it as applied, so the list never followed the filter. A pick is
  // made here with focus() first; selectOption alone does not show the bug.
  {
    const page = await browser.newPage();
    const warn = [];
    watch(page, warn);
    await boot(page, "/fsel");
    const sel = page.locator("#fsel");
    const shows = async () => ({
      list: await page.locator("#flist").count(),
      empty: await page.locator("#fempty").count(),
    });
    await sel.focus();
    await sel.selectOption("none");
    await settle(page);
    let s = await shows();
    check(s.empty === 1 && s.list === 0, "a pick on a focused select updates the sibling (list -> paragraph)",
      `list=${s.list} empty=${s.empty} state=${await text(page, "#fstate")}`);
    await sel.selectOption("all");
    await settle(page);
    s = await shows();
    check(s.list === 1 && s.empty === 0, "a second pick on the still-focused select updates the sibling back",
      `list=${s.list} empty=${s.empty}`);
    await sel.selectOption("none");
    await settle(page);
    s = await shows();
    check(s.empty === 1 && s.list === 0, "a third pick on the focused select still updates the sibling");

    // Sub ticks while the select is focused and NOT picked (its picker may
    // be open): the select and its options are never rewritten, and the
    // region catches up once the select loses focus.
    await page.locator("#b-fstart").click();
    await sel.focus();
    await page.evaluate(() => {
      const el = document.getElementById("fsel");
      el.__skyE2E = 1;
      window.__fselMut = 0;
      new MutationObserver((ms) => { window.__fselMut += ms.length; })
        .observe(el, { subtree: true, childList: true, attributes: true, characterData: true });
    });
    await page.waitForFunction(() => /ticking=F/.test(document.getElementById("fstate").textContent), null, { timeout: 15000 });
    await settle(page);
    const during = await page.evaluate(() => ({
      same: !!document.getElementById("fsel") && document.getElementById("fsel").__skyE2E === 1,
      muts: window.__fselMut,
      focused: !!document.activeElement && document.activeElement.id === "fsel",
    }));
    check(during.same && during.muts === 0 && during.focused,
      "Sub ticks while a select is focused never rewrite the select or its options", JSON.stringify(during));
    await page.evaluate(() => document.getElementById("fsel").blur());
    await settle(page);
    const tick = await page.evaluate(() => {
      const t = document.getElementById("ftick");
      return t ? t.tagName + ":" + t.textContent : "none";
    });
    const st = await text(page, "#fstate");
    check(tick === "STRONG:tick=9" && st.includes("ticks=9"),
      "the ticks held while the select was focused apply once it loses focus", `tick=${tick} state=${st}`);
    const real = warn.filter((w) => !w.includes("deferred while a <select> is open"));
    check(real.length === 0, "no warnings or page errors on /fsel", real.join(" | "));
    await page.close();
  }

  // ── JS disabled: a native POST of the SSR form passes the CSRF check ──
  // Before the wasm client runs (or with JS off) a submit is a native form
  // POST. The server-injected token must travel with it: no 403.
  if (!LIVE) {
    const ctx = await browser.newContext({ javaScriptEnabled: false });
    await ctx.addCookies([{ name: "__sky_csrf", value: "e2e-csrf-token", url: BASE }]);
    const page = await ctx.newPage();
    await page.goto(BASE + "/nested", { waitUntil: "load" });
    await page.locator("#nest-form input[name=email]").fill("a@b.c");
    await page.locator("#nest-form input[name=password]").fill("pw");
    const [resp] = await Promise.all([
      page.waitForResponse((r) => r.request().method() === "POST", { timeout: 15000 }),
      page.locator("#nest-form button[type=submit]").click(),
    ]);
    const posted = resp.request().postData() || "";
    check(posted.includes("__sky_csrf=e2e-csrf-token") && resp.status() !== 403,
      "with JS disabled a native POST of the SSR form carries the CSRF token and is not 403",
      `status=${resp.status()} body=${posted.slice(0, 80)}`);
    await ctx.close();
  }

  // ── Hydration parity: a server page that differs is rebuilt ──────────
  if (!LIVE) {
    const page = await browser.newPage();
    const warn = [];
    watch(page, warn);
    await page.route(BASE + "/", async (route) => {
      const resp = await route.fetch();
      const body = (await resp.text()).replace("Accept terms", "Tampered text");
      await route.fulfill({ response: resp, body });
    });
    await boot(page);
    const body = await page.locator("body").innerText();
    check(body.includes("Accept terms") && !body.includes("Tampered text"),
      "SPA-5 hydration verifies text parity and rebuilds a server DOM that differs");
    check((await page.locator("#sel").inputValue()) === "c", "F5 select first paint on the rebuild path shows the model value");
    await page.close();
  }
  if (failures.length) {
    console.error(`\nspa-vdom-identity: ${failures.length} FAILED: ${failures.join("; ")}`);
    process.exitCode = 2;
  } else {
    console.log("\nspa-vdom-identity: all checks PASS");
    process.exitCode = 0;
  }
} catch (e) {
  console.error("harness error:", e);
  process.exitCode = 1;
} finally {
  // A hung browser or app must not leave the gate running: close both and
  // exit explicitly on every path.
  try {
    await browser?.close();
  } catch (_) {}
  proc.kill("SIGKILL");
  process.exit(process.exitCode ?? 1);
}
