#!/usr/bin/env node
// scripts/session-state-browser-verify.mjs
//
// Browser e2e for Std.Session (#374, docs/skyspa/session-state.md). Drives the
// web:app backend built from rust/crates/sky/tests/fixtures/spa-session-state-e2e,
// in each browser:
//
//   plant    a same-origin fetch of /_rpc/Add puts a canary item in the
//            session state (the browser attaches the sky_spa cookie)
//   run      click add, show and bump, so the client runs RPCs and saves its
//            model; reload, so the SSR page, its seed and the saved model are
//            read back
//   stored   Show proves the state holds the canary item (the scan is not
//            vacuous), and the client saved a model (localStorage is not empty)
//   scan     the canary is in no localStorage or sessionStorage value, not in
//            document.cookie, not in the page, and not in any response body
//            the browser received
//
// Usage: node scripts/session-state-browser-verify.mjs <web:app-backend> [--port N]
//   SKY_E2E_BROWSERS  comma list of chromium,webkit (default chromium)
//   SKY_E2E_CHANNEL   a Playwright Chromium channel, e.g. "chrome"
//   SKY_E2E_HEADED=1  run the browsers headed
// Exit: 0 PASS · 2 FAIL · 1 harness error.
import pw from "playwright";
import { spawn } from "node:child_process";
import { dirname } from "node:path";
import { guardChild } from "./lib/child-guard.mjs";

function arg(name, def) {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
}
const SPA = process.argv[2];
if (!SPA) {
  console.error("usage: session-state-browser-verify.mjs <web:app-backend> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9393"));
const BROWSERS = (process.env.SKY_E2E_BROWSERS || "chromium").split(",").map((s) => s.trim()).filter(Boolean);
const HEADED = process.env.SKY_E2E_HEADED === "1";
const CHANNEL = process.env.SKY_E2E_CHANNEL || undefined;
const BACKEND_DIR = dirname(dirname(SPA));
const URL = `http://127.0.0.1:${PORT}/`;
const CANARY = "SKYSTATECANARYb7c2";

const failures = [];
function check(step, ok, detail) {
  console.log(`${ok ? "ok  " : "FAIL"} ${step}: ${detail}`);
  if (!ok) failures.push(step);
}

async function startApp(bin, port) {
  const env = { ...process.env, PORT: String(port), SKY_CSP: "strict" };
  delete env.SKY_LIVE_STORE;
  delete env.SKY_LIVE_STORE_PATH;
  delete env.SKY_SESSION_STATE_MAX_BYTES;
  const proc = guardChild(spawn(bin, [], { cwd: BACKEND_DIR, env }));
  let log = "";
  proc.stdout.on("data", (d) => (log += d));
  proc.stderr.on("data", (d) => (log += d));
  const deadline = Date.now() + 30000;
  while (!/listening/i.test(log)) {
    if (Date.now() > deadline || proc.exitCode !== null) throw new Error(`${bin} never listened:\n${log}`);
    await new Promise((r) => setTimeout(r, 100));
  }
  return { proc, log: () => log };
}

async function launch(name) {
  if (name === "webkit") return pw.webkit.launch({ headless: !HEADED });
  return pw.chromium.launch({ headless: !HEADED, channel: CHANNEL });
}

const count = async (page) => {
  const t = await page.locator("text=/^COUNT=/").first().innerText();
  return Number(t.trim().slice("COUNT=".length));
};
async function waitCount(page, want, ms) {
  const deadline = Date.now() + ms;
  let v = await count(page);
  while (v !== want && Date.now() < deadline) {
    await page.waitForTimeout(50);
    v = await count(page);
  }
  return v;
}

async function runBrowser(name) {
  const browser = await launch(name);
  try {
    const ctx = await browser.newContext();
    const page = await ctx.newPage();
    const bodies = [];
    page.on("response", async (r) => {
      try {
        bodies.push({ url: r.url(), text: await r.text() });
      } catch (_) {
        // A redirect or a body the browser did not keep.
      }
    });
    await page.goto(URL, { waitUntil: "load" });
    await page.waitForFunction(() => document.querySelector("[data-sky-hydrated], #app") !== null);
    await page.waitForTimeout(500);

    // plant: one canary item in the session state, from the page's own origin.
    const planted = await page.evaluate(async (canary) => {
      const r = await fetch("/_rpc/Add", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ sku: canary }),
      });
      return { status: r.status, text: await r.text() };
    }, CANARY);
    check(`${name} plant`, planted.status === 200 && planted.text.includes('["Ok",1]'), `${planted.status} ${planted.text}`);

    // run: add (live-sku) gives 2, bump gives 3, show reads 2 back.
    await page.getByText("add", { exact: true }).click();
    check(`${name} add`, (await waitCount(page, 2, 10000)) === 2, `COUNT=${await count(page)}`);
    await page.getByText("bump", { exact: true }).click();
    check(`${name} bump`, (await waitCount(page, 3, 10000)) === 3, `COUNT=${await count(page)}`);
    await page.getByText("show", { exact: true }).click();
    check(`${name} stored`, (await waitCount(page, 2, 10000)) === 2, `Show reads the 2 items (one is the canary)`);
    await page.waitForTimeout(500);
    await page.reload({ waitUntil: "load" });
    await page.waitForTimeout(1000);

    const storage = await page.evaluate(() => {
      const dump = (s) => {
        const out = {};
        for (let i = 0; i < s.length; i++) out[s.key(i)] = s.getItem(s.key(i));
        return out;
      };
      return {
        local: dump(window.localStorage),
        session: dump(window.sessionStorage),
        cookie: document.cookie,
        html: document.documentElement.outerHTML,
      };
    });
    const localText = JSON.stringify(storage.local);
    check(`${name} saved model`, Object.keys(storage.local).length > 0, `localStorage keys: ${Object.keys(storage.local).join(", ")}`);
    check(`${name} localStorage`, !localText.includes(CANARY), "no canary");
    check(`${name} sessionStorage`, !JSON.stringify(storage.session).includes(CANARY), "no canary");
    check(`${name} document.cookie`, !storage.cookie.includes(CANARY), "no canary");
    check(`${name} page`, !storage.html.includes(CANARY), "no canary in the rendered page");
    const leaked = bodies.filter((b) => b.text.includes(CANARY) && !b.url.endsWith("/_rpc/Add"));
    check(`${name} responses`, leaked.length === 0, leaked.length ? leaked.map((b) => b.url).join(", ") : `${bodies.length} bodies, no canary`);
    // The plant's own answer is the count only.
    const plantAnswer = bodies.filter((b) => b.url.endsWith("/_rpc/Add") && b.text.includes(CANARY));
    check(`${name} RPC answers`, plantAnswer.length === 0, "no Add answer carries the canary");
    await ctx.close();
  } finally {
    await browser.close();
  }
}

let app;
try {
  app = await startApp(SPA, PORT);
  for (const b of BROWSERS) await runBrowser(b);
} catch (e) {
  console.error(`session-state-browser-verify: harness error: ${e.stack || e}`);
  if (app) console.error(app.log());
  process.exit(1);
} finally {
  if (app) app.proc.kill("SIGTERM");
}
if (failures.length) {
  console.error(`session-state-browser-verify: FAIL (${failures.join(", ")})`);
  process.exit(2);
}
console.log("session-state-browser-verify: PASS");
