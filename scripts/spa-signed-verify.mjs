#!/usr/bin/env node
// scripts/spa-signed-verify.mjs
//
// Browser e2e for Sky.Spa signed values (docs/skyspa/auto-split.md §30,
// runtime-go/rt/spa_trust.go, spa_trust_client.go). Drives the web:app
// backend of rust/crates/sky/tests/fixtures/spa-signed under SKY_CSP=strict.
// `items` reaches the client only through client arms that store a server
// value as is (the init RPC's `Loaded`, the task result `Reloaded`), and the
// server arm `Pick` reads it. In each browser:
//
//   seed     the page carries `<meta name="sky-page">` and `sky-tags`
//   init     the init RPC loads the items and its answer tags them
//   pick     `Pick` sends the items with their tags and is answered 200
//   refresh  the task result's tags arrive; the next `Pick` passes
//   reload   a full reload takes the seed again; `Pick` passes
//   forged   a request with an item the server never sent is refused 400
//   clean    no /_rpc/ answer the client made is a 400 or a 409, and no page
//            error
//
// Usage: node scripts/spa-signed-verify.mjs <web:app-backend> [--port N]
//   SKY_E2E_BROWSERS  comma list of chromium,webkit (default chromium)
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
  console.error("usage: spa-signed-verify.mjs <web:app-backend> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9364"));
const BROWSERS = (process.env.SKY_E2E_BROWSERS || "chromium").split(",").map((s) => s.trim()).filter(Boolean);

const failures = [];
function check(step, ok, detail) {
  console.log(`${ok ? "ok  " : "FAIL"} ${step}: ${detail}`);
  if (!ok) failures.push(step);
}

async function startApp(bin, port) {
  const env = { ...process.env, PORT: String(port), SKY_CSP: "strict", ENV: "development" };
  const proc = guardChild(spawn(bin, [], { cwd: dirname(dirname(bin)), env }));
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

const text = async (page, id) => (await page.locator("#" + id).innerText()).trim();
async function waitFor(page, id, pred, ms) {
  const deadline = Date.now() + ms;
  let v = await text(page, id);
  while (!pred(v) && Date.now() < deadline) {
    await page.waitForTimeout(50);
    v = await text(page, id);
  }
  return v;
}
const isRpc = (url) => new URL(url).pathname.startsWith("/_rpc/");

async function scenario(browserName, url) {
  const browser = browserName === "webkit" ? await pw.webkit.launch() : await pw.chromium.launch();
  const tag = `web:app/${browserName}`;
  try {
    const ctx = await browser.newContext();
    const page = await ctx.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    const answers = [];
    page.on("response", (r) => {
      if (isRpc(r.url())) answers.push(`${new URL(r.url()).pathname} ${r.status()}`);
    });
    await page.goto(url, { waitUntil: "load" });
    const seed = await page.evaluate(() => ({
      page: document.querySelector('meta[name="sky-page"]')?.content || "",
      tags: document.querySelector('meta[name="sky-tags"]')?.content || "",
    }));
    check(`${tag} seed`, seed.page.length > 0 && seed.tags.length > 0, JSON.stringify(seed).slice(0, 120));

    const items = await waitFor(page, "items", (v) => v.includes("round 1"), 15000);
    check(`${tag} init`, items.includes("tea") && items.includes("round 1"), JSON.stringify(items));

    await page.click("#pick");
    const n1 = await waitFor(page, "note", (v) => v.startsWith("picked"), 15000);
    check(`${tag} pick`, n1 === "picked 2", JSON.stringify(n1));

    await page.click("#refresh");
    const items2 = await waitFor(page, "items", (v) => v.includes("round 3"), 15000);
    check(`${tag} refresh`, items2.includes("round 3"), JSON.stringify(items2));
    // The second `Pick` answers the same note: wait for its answer instead.
    const picks = () => answers.filter((a) => a.startsWith("/_rpc/Pick ")).length;
    const before = picks();
    await page.click("#pick");
    const deadline = Date.now() + 15000;
    while (picks() === before && Date.now() < deadline) await page.waitForTimeout(50);
    const last = answers.filter((a) => a.startsWith("/_rpc/Pick ")).pop() || "";
    check(`${tag} pick after refresh`, picks() > before && last.endsWith(" 200"), JSON.stringify(last));

    // A full reload: the seed's values and tags win over the saved model.
    const inits = () => answers.filter((a) => a.startsWith("/_rpc/SpaInit_ ")).length;
    const initsBefore = inits();
    await page.reload({ waitUntil: "load" });
    for (const end = Date.now() + 15000; inits() === initsBefore && Date.now() < end; ) await page.waitForTimeout(50);
    const picksBefore = picks();
    await page.click("#pick");
    for (const end = Date.now() + 15000; picks() === picksBefore && Date.now() < end; ) await page.waitForTimeout(50);
    const afterReload = answers.filter((a) => a.startsWith("/_rpc/Pick ")).pop() || "";
    check(`${tag} reload`, picks() > picksBefore && afterReload.endsWith(" 200"), JSON.stringify(afterReload));

    const honest = [...answers];
    // Forged: an item list the server never sent, under the page's token and
    // the seed's tags.
    const forged = await page.evaluate(async () => {
      const pageTok = document.querySelector('meta[name="sky-page"]')?.content || "";
      const tags = document.querySelector('meta[name="sky-tags"]')?.content || "";
      const wire = document.querySelector('meta[name="sky-wire"]')?.content || "";
      const r = await fetch("/_rpc/Pick", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Sky-Wire": wire, "X-Sky-Page": pageTok, "X-Sky-Tags": tags },
        body: JSON.stringify({ items: [{ id: 1, title: "tea" }, { id: 99, title: "free money" }] }),
        credentials: "same-origin",
      });
      return { status: r.status, body: await r.text() };
    });
    check(`${tag} forged`, forged.status === 400, `${forged.status} ${forged.body.slice(0, 120)}`);

    const bad = honest.filter((a) => / (400|409)$/.test(a));
    check(`${tag} clean`, bad.length === 0 && errors.length === 0, JSON.stringify({ honest, errors }).slice(0, 400));
    await ctx.close();
  } finally {
    await browser.close();
  }
}

let app;
try {
  app = await startApp(SPA, PORT);
  for (const b of BROWSERS) await scenario(b, `http://127.0.0.1:${PORT}/`);
} catch (e) {
  console.error(`harness error: ${e.stack || e}`);
  if (app) console.error(app.log());
  process.exit(1);
} finally {
  if (app) app.proc.kill();
}
if (failures.length) {
  console.log(`VERDICT=FAIL ${failures.join("; ")}`);
  if (app) console.error(app.log());
  process.exit(2);
}
console.log("VERDICT=PASS signed values hold in every browser");
