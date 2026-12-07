#!/usr/bin/env node
// scripts/spa-deep-recursion-verify.mjs
//
// Browser e2e for the stack byte guard (v0.33.0 C4) in a compiled Sky.Spa
// client. On wasm every Go call is also a call of the JS engine, whose own
// stack is about 1 MiB, so a deep recursion could end as the engine's
// unclassified `RangeError` (or a dead tab) instead of the classified
// `RecursionLimit` panic. The guard yields the engine's stack as the Go stack
// grows and refuses past the byte budget (runtime-go/rt/stackhi).
//
// Drives the fixture rust/crates/sky/tests/fixtures/spa-deep-recursion in
// headless Chromium, WebKit and Firefox (each engine has its own stack size,
// and the guard must fit the smallest). For each of a deep non-tail recursion
// in `update`, a deep view render, `==` and `Json.Encode.encode` of a deep
// value:
//   * the console gets the client panic net's report (`[sky.spa] <stage>
//     panicked; kept last good model`, live_wasm.go spaReportPanic) naming
//     `rt.RecursionLimit`;
//   * no `RangeError` / "Maximum call stack" reaches the page or the console;
//   * the last good model is kept (the note does not change) and the tab is
//     alive: "Ping" still counts.
//
// Usage: node scripts/spa-deep-recursion-verify.mjs <backend-app> [--port N]
//   SKY_E2E_BROWSERS  comma list of chromium,webkit,firefox (default all three)
// Exit: 0 PASS · 2 FAIL · 1 harness error.
import pw from "playwright";
import { spawn } from "node:child_process";
import { guardChild } from "./lib/child-guard.mjs";
import { dirname } from "node:path";

function arg(name, def) {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : def;
}
const BACKEND = process.argv[2];
if (!BACKEND) {
  console.error("usage: spa-deep-recursion-verify.mjs <backend-app> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9013"));
const BACKEND_DIR = dirname(dirname(BACKEND));

const proc = guardChild(spawn(BACKEND, [], { cwd: BACKEND_DIR, env: { ...process.env, PORT: String(PORT) } }));
let serverLog = "";
proc.stdout.on("data", (d) => (serverLog += d));
proc.stderr.on("data", (d) => (serverLog += d));
const listening = new Promise((res) => proc.stdout.on("data", (d) => d.toString().includes("Sky server listening") && res()));

const BROWSERS = (process.env.SKY_E2E_BROWSERS || "chromium,webkit,firefox")
  .split(",")
  .map((s) => s.trim())
  .filter(Boolean);
for (const b of BROWSERS) {
  if (!["chromium", "webkit", "firefox"].includes(b)) {
    console.error(`unknown browser in SKY_E2E_BROWSERS: ${b}`);
    process.exit(1);
  }
}
const failures = [];
const CASES = [
  { id: "deep-update", what: "a non-tail recursion in update" },
  { id: "deep-view", what: "a view render of a deep element" },
  { id: "deep-equal", what: "== of a deep value" },
  { id: "deep-json", what: "Json.Encode.encode of a deep value" },
];

let browser;
async function runBrowser(name) {
  browser = await pw[name].launch({ headless: true });
  const page = await browser.newPage();
  const errors = [];
  const pageErrors = [];
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(m.text());
  });
  page.on("pageerror", (e) => pageErrors.push(e.message));
  let crashed = false;
  page.on("crash", () => (crashed = true));

  await page.goto(`http://127.0.0.1:${PORT}/`, { waitUntil: "networkidle" });
  await page.waitForSelector("#ping", { timeout: 20000 });
  await page.waitForTimeout(1000); // wasm boot + hydrate

  const text = async (sel) => (await page.locator(sel).innerText()).trim();
  const ping = async () => {
    const before = await text("#pings");
    await page.locator("#ping").click();
    await page.waitForFunction((b) => document.querySelector("#pings")?.innerText.trim() !== b, before, {
      timeout: 30000,
    });
    return text("#pings");
  };

  console.log(`ok   [${name}] boot: ${await ping()}`);
  for (const c of CASES) {
    const seen = errors.length;
    const note = await text("#note");
    await page.locator(`#${c.id}`).click();
    // The refusal is reported on the console; wait for it (the recursion
    // grows the stack to the budget first, which takes a few seconds).
    const deadline = Date.now() + 120000;
    while (Date.now() < deadline && !crashed && !errors.slice(seen).some((e) => e.includes("[sky.spa]"))) {
      await page.waitForTimeout(250);
    }
    const mine = errors.slice(seen);
    const report = mine.find((e) => e.includes("[sky.spa]") && e.includes("panicked"));
    const classified = report && report.includes("rt.RecursionLimit");
    const engine = [...mine, ...pageErrors].find((e) => /RangeError|Maximum call stack/.test(e));
    if (crashed) {
      failures.push(`${name} ${c.id}: the tab crashed`);
      console.log(`FAIL [${name}] ${c.id} (${c.what}): the tab crashed`);
      break;
    }
    if (!classified || engine) {
      failures.push(`${name} ${c.id}: ${engine ? "engine overflow: " + engine : "no classified RecursionLimit report: " + (report || mine.join(" | ") || "none")}`);
      console.log(`FAIL [${name}] ${c.id} (${c.what}): ${failures[failures.length - 1]}`);
      continue;
    }
    const kept = (await text("#note")) === note;
    let alive = "";
    try {
      alive = await ping();
    } catch (e) {
      alive = "";
    }
    if (!kept) failures.push(`${name} ${c.id}: the model changed after the refusal`);
    if (!alive) failures.push(`${name} ${c.id}: the tab does not answer after the refusal`);
    console.log(
      `${kept && alive ? "ok  " : "FAIL"} [${name}] ${c.id} (${c.what}): ${report.slice(0, 160)}; model kept ${kept}; ${alive || "no answer"}`,
    );
  }
  for (const e of pageErrors) {
    console.log(`[${name}] [pageerror] ${e}`);
    failures.push(`${name} page error: ${e}`);
  }

  await browser.close();
  browser = undefined;
}

try {
  await Promise.race([
    listening,
    new Promise((_, rej) => setTimeout(() => rej(new Error("backend never listened\n" + serverLog)), 20000)),
  ]);
  for (const name of BROWSERS) await runBrowser(name);
  console.log(
    failures.length
      ? `VERDICT=FAIL ${failures.join("; ")}`
      : `VERDICT=PASS every deep recursion is the classified RecursionLimit and the tab lives (${BROWSERS.join(", ")})`,
  );
  process.exitCode = failures.length ? 2 : 0;
} catch (e) {
  console.error("HARNESS ERROR:", e.message);
  process.exitCode = 1;
} finally {
  try {
    await browser?.close();
  } catch (_) {}
  proc.kill("SIGKILL");
  process.exit(process.exitCode ?? 1);
}
