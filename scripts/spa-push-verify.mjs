#!/usr/bin/env node
// scripts/spa-push-verify.mjs
//
// Browser e2e for Sky.Spa push tags (v0.33.0 P3, docs/skyspa/auto-split.md
// §30, runtime-go/rt/spa_push.go Spa_streamTopicSigned). Drives the backend
// of rust/crates/sky/tests/fixtures/spa-push-counter under SKY_CSP=strict.
// `count` is written by the server arm Increment and by the client arm
// GotCount n from the "count" topic, so it is a signed value: a page that got
// its count only from a push must hold the push frame's tag to send it back.
// Two pages, A and B, in each browser:
//
//   start    both pages show count = 0
//   push     A increments; B shows count = 1 from the push
//   tag      B's next Increment carries a tag at the push version
//   back     B increments from its pushed count: the answer is 200 and both
//            pages show count = 2
//   clean    no /_rpc/ answer either page got is a 400 or a 409, no page error
//
// Usage: node scripts/spa-push-verify.mjs <backend app> [--port N]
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
const BIN = process.argv[2];
if (!BIN) {
  console.error("usage: spa-push-verify.mjs <backend app> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9371"));
const BROWSERS = (process.env.SKY_E2E_BROWSERS || "chromium").split(",").map((s) => s.trim()).filter(Boolean);
const PUSH_VERSION = "18446744073709551615";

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

const isRpc = (url) => new URL(url).pathname.startsWith("/_rpc/");

async function shows(page, n, ms) {
  const want = `count = ${n}`;
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (await page.getByText(want, { exact: true }).count()) return true;
    await page.waitForTimeout(50);
  }
  return false;
}

async function open(browser, url, answers, errors, requests) {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("response", (r) => {
    if (isRpc(r.url())) answers.push(`${new URL(r.url()).pathname} ${r.status()}`);
  });
  page.on("request", (r) => {
    if (isRpc(r.url())) requests.push({ path: new URL(r.url()).pathname, tags: r.headers()["x-sky-tags"] || "" });
  });
  await page.goto(url, { waitUntil: "load" });
  return { ctx, page };
}

async function scenario(browserName, url) {
  const browser = browserName === "webkit" ? await pw.webkit.launch() : await pw.chromium.launch();
  const tag = `push/${browserName}`;
  try {
    const answers = [];
    const errors = [];
    const reqA = [];
    const reqB = [];
    const a = await open(browser, url, answers, errors, reqA);
    const b = await open(browser, url, answers, errors, reqB);
    const start = (await shows(a.page, 0, 15000)) && (await shows(b.page, 0, 15000));
    check(`${tag} start`, start, "both pages show count = 0");
    // Let B's EventSource connect before A publishes.
    await b.page.waitForTimeout(800);
    await a.page.getByRole("button", { name: "Increment" }).click();
    const pushed = (await shows(a.page, 1, 15000)) && (await shows(b.page, 1, 15000));
    check(`${tag} push`, pushed, "B shows count = 1 from the push");
    await b.page.getByRole("button", { name: "Increment" }).click();
    const back = (await shows(b.page, 2, 15000)) && (await shows(a.page, 2, 15000));
    const inc = reqB.filter((r) => r.path === "/_rpc/Increment").pop();
    check(
      `${tag} tag`,
      !!inc && inc.tags.split(",").some((t) => t.split(".")[1] === PUSH_VERSION),
      JSON.stringify(inc || null).slice(0, 200),
    );
    const last = answers.filter((x) => x.startsWith("/_rpc/Increment ")).pop() || "";
    check(`${tag} back`, back && last.endsWith(" 200"), `${back} ${last}`);
    const bad = answers.filter((x) => / (400|409)$/.test(x));
    check(`${tag} clean`, bad.length === 0 && errors.length === 0, JSON.stringify({ answers, errors }).slice(0, 400));
    await a.ctx.close();
    await b.ctx.close();
  } finally {
    await browser.close();
  }
}

let app;
try {
  app = await startApp(BIN, PORT);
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
console.log("VERDICT=PASS a pushed value carries its tag in every browser");
