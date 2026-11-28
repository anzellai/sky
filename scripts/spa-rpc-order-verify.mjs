#!/usr/bin/env node
// scripts/spa-rpc-order-verify.mjs
//
// Browser e2e for the Sky.Spa client's Msg order (runtime-go/rt/spa_rpcqueue.go).
// Sky.Live runs `update` once per Msg, in arrival order, and runs its Cmds; the
// web:app client must give the same answer. Drives the fixture
// rust/crates/sky/tests/fixtures/spa-rpc-order on BOTH targets (the web:app
// split and Sky.Live), in each browser, under SKY_CSP=strict:
//
//   seal   a client arm that spends a single-use Noise state while a server
//          RPC is in flight runs once: STATUS=rpc done SEALS=1 (the old client
//          re-ran it on a spent state: "this state value was already used");
//          on Sky.Live the reply to the click is held 400 ms, and the seal
//          still shows before the call ends, with no resync
//   timer  ticks during a call see busy = True; the calls keep coming (the old
//          client stalled at STARTED=2 DONE=1)
//   basket an add holds for a server price and records a follow-up
//          (`Tracked`) that a server chain also reaches; each add applies and
//          is tracked (the old split dropped the add: "unknown follow-up Msg")
//   pair   two independent server Msgs are in flight together: by the server's
//          own start and end stamps, both started before either ended
//
// Usage: node scripts/spa-rpc-order-verify.mjs <web:app-backend> <live-app> [--port N]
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
const LIVE = process.argv[3];
if (!SPA || !LIVE) {
  console.error("usage: spa-rpc-order-verify.mjs <web:app-backend> <live-app> [--port N]");
  process.exit(1);
}
const PORT = Number(arg("--port", "9361"));
const BROWSERS = (process.env.SKY_E2E_BROWSERS || "chromium").split(",").map((s) => s.trim()).filter(Boolean);
const HEADED = process.env.SKY_E2E_HEADED === "1";
const CHANNEL = process.env.SKY_E2E_CHANNEL || undefined;
// How long the reply to the Seal click is held on Sky.Live (see the seal step).
const SEAL_REPLY_DELAY_MS = 400;

const failures = [];
function check(step, ok, detail) {
  console.log(`${ok ? "ok  " : "FAIL"} ${step}: ${detail}`);
  if (!ok) failures.push(step);
}

async function startApp(bin, port) {
  const env = { ...process.env, PORT: String(port), SKY_LIVE_PORT: String(port), SKY_CSP: "strict" };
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

async function launch(name) {
  if (name === "webkit") return pw.webkit.launch({ headless: !HEADED });
  return pw.chromium.launch({ headless: !HEADED, channel: CHANNEL });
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
const counts = (s) => {
  const m = s.match(/BUSY=(\w+) STARTED=(\d+) DONE=(\d+) TICKS=(\d+)/);
  return m ? { busy: m[1], started: +m[2], done: +m[3], ticks: +m[4] } : null;
};

async function scenario(browserName, target, url) {
  const browser = await launch(browserName);
  const tag = `${target}/${browserName}`;
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("console", (m) => {
    // A missing favicon is the browser's own request, not the app's.
    if (m.type() === "error" && !/favicon/.test(m.location()?.url || "")) errors.push(m.text());
  });
  try {
    await page.goto(url, { waitUntil: "load" });
    await page.waitForTimeout(1500);

    // ---- seal --------------------------------------------------------------
    await page.click("#start");
    const ready = await waitFor(page, "seal", (v) => v.includes("ready"), 10000);
    check(`${tag} seal: transport built`, ready.includes("STATUS=ready SEALS=0"), ready);
    await page.click("#go");
    await page.waitForTimeout(300);
    // The seal must apply while the 2 s server call still runs. That is a
    // question of ORDER (the Seal view before the SlowDone view), not of how
    // fast the Seal reply comes back: the check waits until the row shows the
    // seal or the call's end, and passes only on "in flight SEALS=1". It used
    // to read the row a fixed 200 ms after the click, and one CI run read it
    // before Sky.Live's reply to the click had arrived (SEALS=0, the reply
    // applied a moment later, still before SlowDone). On Sky.Live the reply
    // to the Seal click is held SEAL_REPLY_DELAY_MS here on every run, so a
    // slow reply is the case this step always measures, and the reply must
    // apply as it is: a resync request would mean the client held it.
    const sealed = { sentAt: 0, answeredMs: -1, resyncs: 0 };
    await page.route("**/_sky/event", async (route) => {
      let body = {};
      try { body = JSON.parse(route.request().postData() || "{}"); } catch (_) {}
      if (body.msg === "__skyResync") sealed.resyncs++;
      if (body.msg === "Seal") {
        sealed.sentAt = Date.now();
        await new Promise((r) => setTimeout(r, SEAL_REPLY_DELAY_MS));
        const resp = await route.fetch();
        sealed.answeredMs = Date.now() - sealed.sentAt;
        return route.fulfill({ response: resp });
      }
      return route.continue();
    });
    await page.click("#sealbtn");
    const during = await waitFor(page, "seal", (v) => v.includes("SEALS=1") || !v.includes("in flight"), 15000);
    const reply = target === "live" ? ` (reply after ${sealed.answeredMs} ms, ${sealed.resyncs} resyncs)` : "";
    check(`${tag} seal: runs during the RPC`, during === "STATUS=rpc in flight SEALS=1", during + reply);
    if (target === "live") {
      check(`${tag} seal: the reply to the click applies, no resync`, sealed.answeredMs >= SEAL_REPLY_DELAY_MS && sealed.resyncs === 0, reply);
    }
    await page.unroute("**/_sky/event");
    const after = await waitFor(page, "seal", (v) => !v.includes("in flight"), 15000);
    check(`${tag} seal: after the RPC`, after === "STATUS=rpc done SEALS=1", after);

    // ---- pair --------------------------------------------------------------
    // Overlap is proved from the server's own record, not from a wall-clock
    // total a loaded machine can stretch (#347): each call answers
    // "label@start-stop" with the server clock at its start and its end, and
    // both must have started before either ended. Two serialised calls give
    // the later start at or after the earlier end, and this check goes red.
    const t0 = Date.now();
    await page.click("#pairbtn");
    const PAIR = /^A=a@(\d+)-(\d+) B=b@(\d+)-(\d+)$/;
    const pair = await waitFor(page, "pair", (v) => PAIR.test(v), 15000);
    const ms = Date.now() - t0;
    const m = PAIR.exec(pair);
    check(`${tag} pair: both answered`, m !== null, pair);
    if (m) {
      const [aStart, aStop, bStart, bStop] = m.slice(1, 5).map(Number);
      check(
        `${tag} pair: each call ran its 1500 ms on the server`,
        aStop - aStart >= 1500 && bStop - bStart >= 1500,
        `A ${aStop - aStart} ms, B ${bStop - bStart} ms`,
      );
      const lastStart = Math.max(aStart, bStart);
      const firstStop = Math.min(aStop, bStop);
      check(
        `${tag} pair: in flight together (both started before either ended)`,
        lastStart < firstStop,
        `last start ${lastStart - Math.min(aStart, bStart)} ms, first end ${firstStop - Math.min(aStart, bStart)} ms after the first start; ${ms} ms wall clock`,
      );
    }

    // ---- basket ------------------------------------------------------------
    // Each add holds for its server price and records a `Tracked` follow-up;
    // the sign-in chain reaches `Tracked` on the server too.
    await page.click("#addbtn");
    await page.click("#addbtn");
    await page.click("#signinbtn");
    const basket = await waitFor(page, "basket", (v) => v.endsWith("TRACKS=3"), 15000);
    check(
      `${tag} basket: each add applies and is tracked`,
      basket === "BASKET=tea@9.99,tea@9.99 USER=ada TRACKS=3",
      basket,
    );

    // ---- timer -------------------------------------------------------------
    await page.click("#timeron");
    await page.waitForTimeout(7000);
    const c1 = counts(await text(page, "timer"));
    await page.waitForTimeout(4000);
    const c2 = counts(await text(page, "timer"));
    check(`${tag} timer: calls completed`, c1 && c1.done >= 3, JSON.stringify(c1));
    check(`${tag} timer: one call at a time`, c2 && (c2.started - c2.done === 0 || c2.started - c2.done === 1), JSON.stringify(c2));
    check(`${tag} timer: calls keep coming`, c1 && c2 && c2.done > c1.done, `${c1?.done} -> ${c2?.done}`);
    check(`${tag} no page errors`, errors.length === 0, errors.join(" | ") || "none");
    return { seal: after, pairMs: ms, timer: c2, basket };
  } finally {
    await browser.close();
  }
}

let apps = [];
try {
  const results = {};
  for (const [target, bin, port] of [
    ["web:app", SPA, PORT],
    ["live", LIVE, PORT + 1],
  ]) {
    const app = await startApp(bin, port);
    apps.push(app);
    for (const b of BROWSERS) {
      results[`${target}/${b}`] = await scenario(b, target, `http://127.0.0.1:${port}/`);
    }
    app.proc.kill("SIGKILL");
  }
  // web:app gives Live's answer.
  for (const b of BROWSERS) {
    const s = results[`web:app/${b}`];
    const l = results[`live/${b}`];
    check(`${b}: seal matches Sky.Live`, s.seal === l.seal, `web:app "${s.seal}" / live "${l.seal}"`);
    check(`${b}: basket matches Sky.Live`, s.basket === l.basket, `web:app "${s.basket}" / live "${l.basket}"`);
    check(
      `${b}: timer within Sky.Live's range`,
      Math.abs(s.timer.done - l.timer.done) <= 3,
      `web:app DONE=${s.timer.done} / live DONE=${l.timer.done}`,
    );
  }
  console.log(failures.length ? `VERDICT=FAIL ${failures.join("; ")}` : "VERDICT=PASS web:app matches Sky.Live on every scenario");
  process.exitCode = failures.length ? 2 : 0;
} catch (e) {
  console.error("HARNESS ERROR:", e.message);
  for (const a of apps) console.error(a.log().slice(-2000));
  process.exitCode = 1;
} finally {
  for (const a of apps) a.proc.kill("SIGKILL");
  process.exit(process.exitCode ?? 1);
}
