#!/usr/bin/env node
// Sky.Spa wasm memory after hydration (issue #547).
//
// Starts a freshly built web:app backend on a free loopback port with a clean
// synthetic environment (never the caller's), loads a page in a real browser,
// waits for the client to hydrate, waits a settle period, then reads the
// `byteLength` of the wasm instance's linear memory, captured by an init script
// that wraps WebAssembly.instantiate / instantiateStreaming. When the client
// exposes `__skyMemStats` (always, since the fix for #547) the Go heap split is
// read too. Prints one JSON line of numbers. With --max-mb it fails over the
// limit. Only numeric measurements are emitted.
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import net from "node:net";
import { spawn } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import pw from "playwright";
import { guardChild } from "./lib/child-guard.mjs";

const backend = process.argv[2];
assert(backend, "usage: spa-memory-verify.mjs <backend> [--browser chromium|webkit] [--path /] [--max-mb N] [--settle-ms 3000] [--url origin] [--interact] [--signin] [--max-signed-in-mb N]");
const option = (name, fallback) => {
  const i = process.argv.indexOf(name);
  return i < 0 ? fallback : process.argv[i + 1];
};
const engineName = option("--browser", "chromium");
assert(["chromium", "webkit", "firefox"].includes(engineName), "Unknown browser");
const pagePath = option("--path", "/");
const maxMb = option("--max-mb", null);
const settleMs = Number(option("--settle-ms", "3000"));
const externalUrl = option("--url", null);
// --env KEY=VALUE (repeatable): a setting the backend needs, such as a local
// test database URL. Never the caller's environment.
const extraEnv = {};
process.argv.forEach((a, i) => {
  if (a === "--env") {
    const kv = process.argv[i + 1] || "";
    const eq = kv.indexOf("=");
    assert(eq > 0, "--env takes KEY=VALUE");
    extraEnv[kv.slice(0, eq)] = kv.slice(eq + 1);
  }
});
// --interact: drive a scripts/spa-memory-fixture.mjs client after the sample
// (a record update, a TCO jump arm and a table lookup) and check the values.
const interact = process.argv.includes("--interact");
// --signin: then press the sign-in button of a `spa-memory-fixture.mjs --signin`
// client, wait for the server answer, settle, and read the memory again
// (`signedInMB`, limited by --max-signed-in-mb). The sign-in sends the whole
// model, so the client builds its large request and response codecs (#547
// round 2).
const signin = process.argv.includes("--signin");
const maxSignedInMb = option("--max-signed-in-mb", null);
const label = option("--label", path.basename(path.dirname(path.dirname(path.resolve(backend)))));

let child = null;
let origin = externalUrl;
let scratch = null;
if (!externalUrl) {
  scratch = await fs.mkdtemp(path.join(os.tmpdir(), "sky-spa-memory-"));
  const home = path.join(scratch, "home");
  await fs.mkdir(home);
  const listener = net.createServer();
  await new Promise(resolve => listener.listen(0, "127.0.0.1", resolve));
  const port = listener.address().port;
  await new Promise(resolve => listener.close(resolve));
  origin = `http://127.0.0.1:${port}`;
  child = guardChild(spawn(path.resolve(backend), [], {
    cwd: path.dirname(path.dirname(path.resolve(backend))),
    env: {
      HOME: home, PATH: "/usr/bin:/bin", LANG: "en_US.UTF-8",
      ENV: "dev", PORT: String(port), HOST: "127.0.0.1",
      SKY_DATA_DIR: path.join(scratch, "data"), SKY_LIVE_STORE: "memory",
      ...extraEnv,
    },
    stdio: ["ignore", "pipe", "pipe"],
  }));
  // Drain without printing: application logs may contain runtime configuration.
  child.stdout.resume();
  child.stderr.resume();
}

let browser;
let exitCode = 0;
try {
  let ready = false;
  for (let n = 0; n < 300; n++) {
    if (child) assert(child.exitCode === null, "Backend exited before readiness");
    try { ready = (await fetch(origin + "/_sky/readyz", { signal: AbortSignal.timeout(1000) })).ok; } catch {}
    if (ready) break;
    await delay(100);
  }
  assert(ready, "Backend did not become ready");
  browser = await pw[engineName].launch({ headless: true });
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  await context.addInitScript(() => {
    const keep = result => {
      const inst = result && (result.instance || result);
      const exp = inst && inst.exports;
      if (exp) {
        for (const k of Object.keys(exp)) {
          if (exp[k] instanceof WebAssembly.Memory) globalThis.__skyWasmMemory = exp[k];
        }
      }
      return result;
    };
    const wrap = name => {
      const orig = WebAssembly[name];
      if (typeof orig !== "function") return;
      WebAssembly[name] = function (...args) { return orig.apply(this, args).then(keep); };
    };
    wrap("instantiate");
    wrap("instantiateStreaming");
  });
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", e => errors.push(String(e && e.message || e).slice(0, 200)));
  const t0 = Date.now();
  await page.goto(origin + pagePath, { waitUntil: "load" });
  await page.waitForFunction(() => globalThis.__skyWasmMemory !== undefined, null, { timeout: 60000 });
  await page.waitForFunction(() => !document.documentElement.hasAttribute("data-sky-hydrating")
    && !document.querySelector("[data-sky-hydrating]"), null, { timeout: 60000 });
  const hydrateMs = Date.now() - t0;
  await delay(settleMs);
  const sample = await page.evaluate(() => {
    const out = { wasmBytes: globalThis.__skyWasmMemory.buffer.byteLength };
    // The sizes (never the contents) of the SSR seed and the saved model.
    const seed = document.getElementById("sky-model");
    out.seedBytes = seed ? seed.textContent.length : 0;
    let saved = 0;
    try {
      for (let i = 0; i < localStorage.length; i++) {
        const k = localStorage.key(i);
        if (k && k.startsWith("sky:spa:")) saved += (localStorage.getItem(k) || "").length;
      }
    } catch {}
    out.savedBytes = saved;
    if (typeof globalThis.__skyMemStats === "function") {
      try { Object.assign(out, JSON.parse(globalThis.__skyMemStats())); } catch {}
    }
    return out;
  });
  const result = {
    label, browser: engineName, path: pagePath, hydrateMs,
    wasmMB: +(sample.wasmBytes / 1048576).toFixed(1), ...sample, pageErrors: errors.length,
  };
  if (interact) {
    const text = id => page.locator("#" + id).textContent();
    const expect = async (id, want) => {
      await page.waitForFunction(([i, w]) => document.getElementById(i)?.textContent === w, [id, want], { timeout: 10000 })
        .catch(async () => assert.fail(`#${id} is ${JSON.stringify(await text(id))}, expected ${JSON.stringify(want)}`));
    };
    // The fixture writes the values it expects beside its sky.toml.
    const want = JSON.parse(await fs.readFile(
      path.join(path.dirname(path.resolve(backend)), "../../../../../expect.json"), "utf8"));
    await page.locator("#set").click();
    await expect("value", want.set);
    // M1 jumps to M0 with the old counter, then the counter moves by 2.
    await page.locator("#jump").click();
    await expect("value", want.jump1);
    await page.locator("#jump").click();
    await expect("value", want.jump2);
    // A table lookup arm (its result is not shown; the page must stay up).
    await page.locator("#lookup").click();
    await expect("value", want.jump2);
    result.interacted = true;
  }
  if (signin) {
    await page.locator("#signin").click();
    await page.waitForFunction(() => document.getElementById("who")?.textContent === "signed in", null, { timeout: 60000 })
      .catch(async () => assert.fail(`#who is ${JSON.stringify(await page.locator("#who").textContent())}, expected "signed in"`));
    await delay(settleMs);
    const after = await page.evaluate(() => {
      const out = { wasmBytes: globalThis.__skyWasmMemory.buffer.byteLength };
      if (typeof globalThis.__skyMemStats === "function") {
        try { out.go = JSON.parse(globalThis.__skyMemStats()); } catch {}
      }
      return out;
    });
    result.signedInMB = +(after.wasmBytes / 1048576).toFixed(1);
    result.signedInGo = after.go;
  }
  result.pageErrors = errors.length;
  console.log(JSON.stringify(result));
  assert.equal(errors.length, 0, "the page reported an error");
  if (maxMb !== null && result.wasmMB > Number(maxMb)) {
    console.error(`spa-memory: ${label} on ${engineName} uses ${result.wasmMB} MB of wasm memory after hydration, over the ${maxMb} MB limit`);
    exitCode = 1;
  }
  if (maxSignedInMb !== null && !(result.signedInMB <= Number(maxSignedInMb))) {
    console.error(`spa-memory: ${label} on ${engineName} uses ${result.signedInMB} MB of wasm memory after sign-in, over the ${maxSignedInMb} MB limit`);
    exitCode = 1;
  }
} finally {
  if (browser) await browser.close();
  if (child) {
    child.kill("SIGTERM");
    await delay(200);
  }
  if (scratch) await fs.rm(scratch, { recursive: true, force: true });
}
process.exit(exitCode);
