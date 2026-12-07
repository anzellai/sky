#!/usr/bin/env node
// scripts/spa-idor-verify.mjs
//
// Browser e2e for Sky.Spa membership witnesses (docs/skyspa/auto-split.md §30,
// runtime-go/rt/spa_witness.go). Drives the web:app backend of
// rust/crates/sky/tests/fixtures/spa-idor under SKY_CSP=strict. The view
// shows a Delete button for each of the signed-in user's own notes; the wasm
// client sends each `Delete id` with a witness that `id` is the id of a note
// the server sent to this page. In each browser:
//
//   signin   Log in (a signed session), the page loads again signed in
//   load     Load lists the user's own notes (1 and 2, never 4242)
//   own      the page's Delete of an own note sends a witness and is 200
//   route tags  the Delete request carries only the tags of the sources
//            Delete checks (the page's sky-tag-routes table)
//   forged   the same request (its token, tags and genuine witness) with the
//            id of another user's note (4242) is refused 400
//   nowit    a Delete of 4242 with no witness is refused 400
//   clean    no /_rpc/ answer the client made is a 400 or a 409, the log
//            still shows the honest delete, and no page error
//
// Usage: node scripts/spa-idor-verify.mjs <web:app-backend> [--port N]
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
  console.error("usage: spa-idor-verify.mjs <web:app-backend> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9368"));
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

const text = async (page, id) => ((await page.locator("#" + id).count()) ? (await page.locator("#" + id).innerText()).trim() : "");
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
    // The page's own Delete request, kept to replay with a forged id.
    let deleteReq = null;
    page.on("request", (r) => {
      if (isRpc(r.url()) && new URL(r.url()).pathname === "/_rpc/Delete" && !deleteReq) {
        deleteReq = { url: r.url(), headers: r.headers(), body: r.postData() || "" };
      }
    });
    await page.goto(url, { waitUntil: "load" });
    await page.waitForSelector("#login", { timeout: 15000 });

    // Sign in: the answer changes the signed session, so the page loads again.
    const loads = () => answers.filter((a) => a.startsWith("/_rpc/LogIn ")).length;
    await page.click("#login");
    for (const end = Date.now() + 15000; loads() === 0 && Date.now() < end; ) await page.waitForTimeout(50);
    const login = answers.find((a) => a.startsWith("/_rpc/LogIn ")) || "";
    check(`${tag} signin`, login.endsWith(" 200"), JSON.stringify(login));
    await page.waitForLoadState("load");
    await page.waitForTimeout(600);
    await page.waitForSelector("#load", { timeout: 15000 });

    await page.click("#load");
    await page.waitForSelector("#delete-2", { timeout: 15000 }).catch(() => {});
    const own = await page.locator("#delete-1").count() + (await page.locator("#delete-2").count());
    const theirs = await page.locator("#delete-4242").count();
    check(`${tag} load`, own === 2 && theirs === 0, `own ${own}, theirs ${theirs}`);

    await page.click("#delete-2");
    const log = await waitFor(page, "log", (v) => v.startsWith("deleted"), 15000);
    const del = answers.filter((a) => a.startsWith("/_rpc/Delete ")).pop() || "";
    check(`${tag} own`, log === "deleted 2" && del.endsWith(" 200"), `${JSON.stringify(log)} ${del}`);
    const wit = deleteReq ? JSON.parse(deleteReq.body || "{}") : {};
    check(`${tag} witness`, typeof wit.spaWit_ === "string" && wit.spaWit_.length > 0, (deleteReq?.body || "none").slice(0, 120));

    // The page sends a route only the tags of the sources it checks
    // (`<meta name="sky-tag-routes">`): Delete checks the notes list only.
    const table = await page.evaluate(() => document.querySelector('meta[name="sky-tag-routes"]')?.content || "");
    const ids = ((table.split(";").find((e) => e.startsWith("Delete=")) || "Delete=").slice(7)).split(".").filter(Boolean);
    const sent = (deleteReq?.headers["x-sky-tags"] || "").split(",").filter(Boolean).map((t) => t.split(".")[0]);
    check(
      `${tag} route tags`,
      ids.length > 0 && sent.length > 0 && sent.every((id) => ids.includes(id)),
      JSON.stringify({ table, sent }),
    );

    const honest = [...answers];
    // Forged: the page's own request (token, tags, genuine witness), with the
    // id of another user's note.
    const replay = async (mutate) =>
      page.evaluate(
        async ({ url, headers, body }) => {
          const keep = {};
          for (const [k, v] of Object.entries(headers)) {
            if (/^(content-type|x-sky-[a-z-]+)$/i.test(k)) keep[k] = v;
          }
          const r = await fetch(url, { method: "POST", headers: keep, body, credentials: "same-origin" });
          return { status: r.status, body: await r.text() };
        },
        { url: new URL(deleteReq.url).pathname, headers: deleteReq.headers, body: mutate(deleteReq.body) },
      );
    if (deleteReq) {
      const swap = (b) => {
        const o = JSON.parse(b);
        for (const k of Object.keys(o)) if (o[k] === 2) o[k] = 4242;
        return JSON.stringify(o);
      };
      const forged = await replay(swap);
      check(`${tag} forged`, forged.status === 400, `${forged.status} ${forged.body.slice(0, 120)}`);
      const noWit = await replay((b) => {
        const o = JSON.parse(swap(b));
        delete o.spaWit_;
        return JSON.stringify(o);
      });
      check(`${tag} nowit`, noWit.status === 400, `${noWit.status} ${noWit.body.slice(0, 120)}`);
    } else {
      check(`${tag} forged`, false, "the page sent no Delete request");
    }

    const after = await text(page, "log");
    const bad = honest.filter((a) => / (400|409)$/.test(a));
    check(
      `${tag} clean`,
      bad.length === 0 && errors.length === 0 && after === "deleted 2",
      JSON.stringify({ honest, errors, after }).slice(0, 400),
    );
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
console.log("VERDICT=PASS membership witnesses hold in every browser");
