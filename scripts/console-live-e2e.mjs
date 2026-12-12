#!/usr/bin/env node
// scripts/console-live-e2e.mjs — the Sky Console shows LIVE data and keeps its
// live channel, in a real browser, directly and behind a real Caddy.
//
// Driven by scripts/console-live-e2e.sh (which builds the apps). One run is one
// app in one topology:
//
//   node scripts/console-live-e2e.mjs --app <binary> --name <label>
//        --port <app port> [--caddy <caddy binary> --caddy-port <https port>]
//        [--commit <expected stamped commit>] [--cwd <dir>]
//
// With --caddy the page is served by Caddy over HTTPS + HTTP/2 (local_certs),
// with the production shape the field report came from: `encode zstd gzip`,
// reverse_proxy with `flush_interval -1`, `transport http { read_timeout 2m }`,
// active health checks, TWO upstream slots with `lb_policy first` (the second
// slot is empty, as between deploys), and a strict
// `Content-Security-Policy: script-src 'self' 'wasm-unsafe-eval'`.
// Without --caddy the browser talks to the app directly and the app sends the
// strict policy itself (SKY_CSP=strict).
//
// The app runs as production does: ENV=production, SKY_CONSOLE_AUTH=token,
// memory session store.
//
// Asserts, in order:
//   1. sign-in with the console token works;
//   2. the header shows the live process ("Sky <v> · prod · uptime N") and the
//      uptime COUNTS UP; requests total > 0 after generated traffic; the stamped
//      commit and build time are shown (not "dev" / "unknown");
//   3. the Logs tab lists a log line and the Traces tab lists a span;
//   4. for 40 s the live channel holds: no "Reconnecting"/"offline" banner, no
//      failed SSE request (a server deadline used to cut it at 30 s);
//   5. the backend restarts (memory store: every session is gone) and the
//      console recovers BY ITSELF within 15 s: a new process uptime in the
//      header, no banner, no reload loop;
//   6. zero console errors outside the restart window, zero CSP violations.
//   With --app-auth the app runs with SKY_CONSOLE_AUTH=app and no console
//   token (an app built with `App.withConsoleAuth`, e.g. the app-console-auth
//   fixture). Step 1 is then: no session and a non-admin app cookie get 403
//   and no console session; an admin app cookie gets in (the check reads the
//   request); signed in as a user THROUGH THE APP (the sign-in lives in the
//   model) gets 403; signed in as an admin through the app, the browser opens
//   the console with no login form (the check reads the model). Steps 2 to 6 run unchanged,
//   so the restart in step 5 also proves the admin gets back in by itself.
//   With --analytics (an app that tracks on "Sign up", e.g. the
//   console-analytics fixture): a visitor in a SECOND browser context presses
//   "Sign up", and the Analytics tab must list the tracked event and count an
//   identified user (> 0).
//
// Exit 0 on PASS, 1 on FAIL (every failed check is printed).

import pw from "playwright";
import { spawn } from "node:child_process";
import { guardChild } from "./lib/child-guard.mjs";
import { CONSOLE_TOTP_SECRET, submitConsoleCode } from "./lib/console-totp.mjs";
import { mkdtempSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import net from "node:net";

const argv = process.argv.slice(2);
const arg = (k, d) => {
  const i = argv.indexOf(k);
  return i >= 0 && i + 1 < argv.length ? argv[i + 1] : d;
};
const APP = arg("--app");
const NAME = arg("--name", "app");
const PORT = Number(arg("--port", "9620"));
const CADDY = arg("--caddy", "");
const CADDY_PORT = Number(arg("--caddy-port", String(PORT + 5)));
const COMMIT = arg("--commit", "");
const BUILT_AT = arg("--built-at", "");
const CWD = arg("--cwd", process.cwd());
const ANALYTICS = argv.includes("--analytics");
const APP_AUTH = argv.includes("--app-auth");
if (!APP) {
  console.error("console-live-e2e: --app <binary> is required");
  process.exit(2);
}
const TOKEN = "console-live-e2e-token-0123456789abcdef";
const VIA = CADDY ? "caddy" : "direct";
const ORIGIN = CADDY ? `https://localhost:${CADDY_PORT}` : `http://127.0.0.1:${PORT}`;
const tag = `[${NAME} ${VIA}]`;
const work = mkdtempSync(join(tmpdir(), "sky-console-live-"));

const failures = [];
const fail = (msg) => {
  failures.push(msg);
  console.log(`${tag} FAIL ${msg}`);
};
const info = (msg) => console.log(`${tag} ${msg}`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function portOpen(port) {
  return new Promise((resolve) => {
    const s = net.connect(port, "127.0.0.1");
    s.on("connect", () => { s.end(); resolve(true); });
    s.on("error", () => { s.destroy(); resolve(false); });
  });
}
async function waitPort(port, ms) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await portOpen(port)) return true;
    await sleep(150);
  }
  return false;
}

// ── the app ──────────────────────────────────────────────────────────────────
let appProc = null;
function startApp() {
  const env = {
    ...process.env,
    ENV: "production",
    SKY_CONSOLE_AUTH: APP_AUTH ? "app" : "token",
    SKY_CONSOLE_TOKEN: TOKEN,
    // In production the token sign-in asks for a TOTP code too (#412).
    SKY_CONSOLE_TOTP_SECRET: CONSOLE_TOTP_SECRET,
    SKY_ADMIN_TOKEN: "console-live-e2e-admin-token-0123456789",
    SKY_LIVE_PORT: String(PORT),
    PORT: String(PORT),
    SKY_DB_PATH: join(work, "app.db"),
  };
  delete env.SKY_LIVE_STORE; // memory store, as the field deploy
  if (APP_AUTH) delete env.SKY_CONSOLE_TOKEN;
  if (CADDY) delete env.SKY_CSP;
  else env.SKY_CSP = "strict";
  appProc = guardChild(spawn(APP, [], { cwd: CWD, env, stdio: ["ignore", "pipe", "pipe"] }));
  const out = [];
  appProc.stdout.on("data", (d) => out.push(String(d)));
  appProc.stderr.on("data", (d) => out.push(String(d)));
  appProc.logTail = () => out.join("").split("\n").slice(-30).join("\n");
  return appProc;
}
async function stopApp() {
  if (!appProc || appProc.exitCode !== null) return;
  const p = appProc;
  const exited = new Promise((r) => p.once("exit", r));
  p.kill("SIGTERM");
  await Promise.race([exited, sleep(10000)]);
  if (p.exitCode === null) p.kill("SIGKILL");
}

// ── Caddy ────────────────────────────────────────────────────────────────────
let caddyProc = null;
async function startCaddy() {
  const dir = join(work, "caddy");
  mkdirSync(dir, { recursive: true });
  const cfg = `{
	admin localhost:${CADDY_PORT + 2}
	local_certs
	skip_install_trust
	http_port ${CADDY_PORT + 1}
	https_port ${CADDY_PORT}
	storage file_system ${join(dir, "data")}
}
localhost:${CADDY_PORT} {
	log {
		output file ${join(dir, "access.log")}
	}
	header Content-Security-Policy "script-src 'self' 'wasm-unsafe-eval'"
	encode zstd gzip
	reverse_proxy 127.0.0.1:${PORT} 127.0.0.1:${PORT + 1} {
		lb_policy first
		flush_interval -1
		health_uri /_sky/healthz
		health_interval 2s
		transport http {
			read_timeout 2m
		}
	}
}
`;
  writeFileSync(join(dir, "Caddyfile"), cfg);
  caddyProc = guardChild(spawn(CADDY, ["run", "--config", join(dir, "Caddyfile"), "--adapter", "caddyfile"], {
    cwd: dir,
    env: { ...process.env, HOME: dir, XDG_DATA_HOME: join(dir, "xdg-data"), XDG_CONFIG_HOME: join(dir, "xdg-config") },
    stdio: ["ignore", "pipe", "pipe"],
  }));
  const out = [];
  caddyProc.stdout.on("data", (d) => out.push(String(d)));
  caddyProc.stderr.on("data", (d) => out.push(String(d)));
  caddyProc.logTail = () => out.join("").split("\n").filter((l) => /abort|EOF|error/i.test(l)).slice(-8).join("\n");
  if (!(await waitPort(CADDY_PORT, 20000))) throw new Error("caddy did not listen on " + CADDY_PORT);
}

// ── page helpers ─────────────────────────────────────────────────────────────
async function bodyText(page) {
  try { return await page.evaluate(() => document.body ? document.body.innerText : ""); } catch { return ""; }
}
function headerOf(text) {
  const m = text.match(/Sky (\S+) · (prod|dev) · uptime (\d+)(s|m|h)/);
  if (!m) return null;
  const mult = { s: 1, m: 60, h: 3600 }[m[4]];
  return { version: m[1], mode: m[2], uptime: Number(m[3]) * mult, raw: m[0] };
}
async function waitHeader(page, pred, ms) {
  const end = Date.now() + ms;
  let last = null;
  while (Date.now() < end) {
    last = headerOf(await bodyText(page));
    if (last && pred(last)) return last;
    await sleep(500);
  }
  return last;
}
async function bannerState(page) {
  try {
    return await page.evaluate(() => {
      const el = document.getElementById("__sky-status");
      if (!el) return "none";
      const c = (el.className.match(/sky-status--(\w+)/) || [])[1] || "none";
      return c;
    });
  } catch { return "unknown"; }
}
async function clickTab(page, label) {
  await page.getByText(label, { exact: true }).first().click();
}

// ── the run ──────────────────────────────────────────────────────────────────
let browser = null;
let phase = "boot";
const consoleErrors = [];
const cspViolations = [];
const sseFailures = [];
let navigations = 0;
const navLog = [];

try {
  startApp();
  if (!(await waitPort(PORT, 30000))) throw new Error("app did not listen on " + PORT + "\n" + appProc.logTail());
  if (CADDY) await startCaddy();

  browser = await pw.chromium.launch({ args: ["--ignore-certificate-errors"] });
  const ctx = await browser.newContext({ ignoreHTTPSErrors: true });
  await ctx.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) => {
      console.error("CSP-VIOLATION " + e.violatedDirective + " " + e.blockedURI);
    });
  });
  const page = await ctx.newPage();
  page.on("console", (m) => {
    const t = m.text();
    if (t.startsWith("CSP-VIOLATION")) cspViolations.push(t);
    if (m.type() === "error") consoleErrors.push({ phase, text: t.slice(0, 200) });
  });
  page.on("requestfailed", (r) => {
    if (r.url().includes("/_sky/sse")) sseFailures.push({ phase, err: r.failure()?.errorText, at: Date.now() });
  });
  page.on("framenavigated", (f) => {
    if (f === page.mainFrame()) {
      navigations++;
      navLog.push({ phase, url: f.url(), at: Date.now() });
    }
  });
  page.on("requestfailed", (r) => {
    if (r.resourceType() === "document") navLog.push({ phase, url: r.url(), failed: r.failure()?.errorText, at: Date.now() });
  });

  // 1. sign in (signIn is reused by step 7)
  let signIn = null;
  phase = "login";
  if (APP_AUTH) {
    // The app decides. Anyone it does not recognise as an admin is refused and
    // gets no console session: the gate fails closed.
    // Header-only probes run in their OWN request context, so a console
    // session one of them earns never reaches the browser below.
    const api = await pw.request.newContext({ ignoreHTTPSErrors: true });
    const probe = async (who, cookie, want) => {
      const r = await api.get(ORIGIN + "/_sky/console/", { headers: cookie ? { cookie } : {}, maxRedirects: 0 });
      const issued = (r.headers()["set-cookie"] || "").split("\n").some((c) => /^__Host-sky_console=[^;]+/.test(c));
      if (r.status() !== want) fail(`${who}: /_sky/console/ answered ${r.status()} under SKY_CONSOLE_AUTH=app, want ${want}`);
      else if (want === 403 && issued) fail(`${who}: refused, but was issued a console session cookie`);
      else if (want === 200 && !issued) fail(`${who}: admitted, but got no console session cookie`);
      else info(`${who}: ${want}${want === 403 ? ", no console session" : ", console session issued"}`);
    };
    await probe("no session", "", 403);
    await probe("a non-admin app cookie", "session=user-session", 403);
    await probe("an admin app cookie (the check reads the request)", "session=admin-session", 200);
    await api.dispose();

    // The sign-in that lives in the MODEL: sign in through the app itself,
    // then open the console with the browser's own cookies.
    // A click that lands before the client (Live JS / Spa wasm) has attached
    // its handlers does nothing, so click until the app answers (SignIn is
    // idempotent), and name the page text when it never does.
    signIn = async (role) => {
      await page.goto(ORIGIN + "/", { waitUntil: "domcontentloaded" });
      const done = () => page.evaluate((r) => document.body.innerText.includes(`Signed in as ${r}`), role);
      for (let attempt = 0; attempt < 3 && !(await done()); attempt++) {
        await page
          .getByRole("button", { name: `Sign in as ${role}`, exact: true })
          .first()
          .click({ timeout: 20000 })
          .catch(async (e) => {
            const text = (await page.evaluate(() => document.body.innerText)).replace(/\n/g, " | ").slice(0, 160);
            throw new Error(`no "Sign in as ${role}" button on ${page.url()}; page: ${text}; playwright: ${String(e.message).replace(/\s+/g, " ").slice(-400)}`);
          });
        await page.waitForFunction((r) => document.body.innerText.includes(`Signed in as ${r}`), role, { timeout: 5000 }).catch(() => {});
      }
      if (!(await done())) {
        const text = (await page.evaluate(() => document.body.innerText)).replace(/\n/g, " | ").slice(0, 160);
        throw new Error(`signing in as ${role} through the app did not take effect; page: ${text}`);
      }
    };
    await signIn("user");
    const asUser = await ctx.request.get(ORIGIN + "/_sky/console/", { maxRedirects: 0 });
    if (asUser.status() !== 403) fail(`signed in as a user (model): the console answered ${asUser.status()}, want 403`);
    else info("signed in as a user (model): 403");
    await signIn("admin");
    const adminResp = await page.goto(ORIGIN + "/_sky/console/", { waitUntil: "domcontentloaded" });
    if ((await page.locator("input[name=token]").count()) > 0) fail("an admin was shown the token login form");
    // The 403 page is titled "Sky Console — 403", so the text alone does not
    // show the console opened: the status must be 200 as well.
    if (!adminResp || adminResp.status() !== 200) fail(`signed in as an admin (model): the console answered ${adminResp ? adminResp.status() : "nothing"}, want 200`);
    else if (!/Sky Console/.test(await bodyText(page))) fail("signed in as an admin (model): the console did not open");
    else info("signed in as an admin (model): the console opens with no token");
  } else {
    await page.goto(ORIGIN + "/_sky/console/", { waitUntil: "domcontentloaded" });
    const form = page.locator("input[name=token]");
    if ((await form.count()) === 0) fail("no login form at /_sky/console/ under SKY_CONSOLE_AUTH=token");
    await form.fill(TOKEN);
    await Promise.all([page.waitForNavigation({ waitUntil: "domcontentloaded" }), page.locator("button[type=submit]").click()]);
    if (!(await submitConsoleCode(page))) fail("production token sign-in did not ask for the TOTP code");
    if (!/Sky Console/.test(await bodyText(page))) fail("signed-in page is not the console");
  }
  phase = "steady";
  const steadyFrom = Date.now();

  // traffic: page views + a 404, through the same origin
  for (let i = 0; i < 6; i++) await ctx.request.get(ORIGIN + "/").catch(() => {});
  // The access log records a path by the telemetry rules (v0.29.1,
  // docs/observability.md): a segment that looks like a route name is kept,
  // and one with a digit is `:redacted`. So the run marks its own request
  // with a name the rule keeps, and checks that a data-looking path never
  // reaches the Logs tab raw.
  await ctx.request.get(ORIGIN + "/console-live-missing").catch(() => {});
  await ctx.request.get(ORIGIN + "/console-live-e2e-token123").catch(() => {});

  // 2. live header, counting uptime
  const h1 = await waitHeader(page, (h) => h.mode === "prod", 15000);
  if (!h1) fail(`header never showed the live process; header text: ${(await bodyText(page)).slice(0, 120)}`);
  else if (h1.mode !== "prod") fail(`header says "${h1.mode}" under ENV=production: ${h1.raw}`);
  if (h1) {
    info(`header ${h1.raw}`);
    const h2 = await waitHeader(page, (h) => h.uptime > h1.uptime, 12000);
    if (!h2 || h2.uptime <= h1.uptime) fail(`uptime did not count up (${h1.uptime}s → ${h2 ? h2.uptime : "?"}s): the console's data never updates`);
    else info(`uptime counts: ${h1.uptime}s → ${h2.uptime}s`);
  }
  {
    const end = Date.now() + 12000;
    let req = 0;
    while (Date.now() < end) {
      const m = (await bodyText(page)).match(/REQUESTS TOTAL\s*\n\s*(\d+)/i);
      req = m ? Number(m[1]) : 0;
      if (req > 0) break;
      await sleep(500);
    }
    if (req > 0) info(`requests total ${req}`);
    else fail("requests total stayed 0 after generated traffic");
  }
  {
    const t = await bodyText(page);
    const commit = (t.match(/COMMIT\s*\n\s*(\S+)/i) || [])[1] || "";
    const built = (t.match(/BUILT AT\s*\n\s*(\S+)/i) || [])[1] || "";
    info(`commit ${commit}  built ${built}`);
    if (COMMIT && commit !== COMMIT) fail(`commit shows "${commit}", want the stamped "${COMMIT}"`);
    if (!/^\d{4}-\d{2}-\d{2}T/.test(built)) fail(`built-at shows "${built}", want the build time`);
    if (BUILT_AT && built !== BUILT_AT) fail(`built-at shows "${built}", want the stamped "${BUILT_AT}"`);
  }

  // 3. a log line and a span
  await clickTab(page, "Logs");
  {
    const end = Date.now() + 12000;
    let ok = false;
    while (Date.now() < end && !ok) {
      const t = await bodyText(page);
      // The access log of the request this run made (its path is unique).
      ok = t.includes("console-live-missing");
      if (!ok) await sleep(500);
    }
    if (!ok) fail("the Logs tab did not list the access log line of a request this run made");
    else info("logs tab lists entries");
    const raw = await bodyText(page);
    if (raw.includes("console-live-e2e-token123")) fail("the Logs tab shows a data-looking request path raw; telemetry must record it as :redacted");
    else info("a data-looking path is not in the Logs tab raw");
  }
  await clickTab(page, "Traces");
  {
    const end = Date.now() + 12000;
    let ok = false;
    while (Date.now() < end && !ok) {
      const t = await bodyText(page);
      ok = !/No traces captured/.test(t) && /\d+(\.\d+)?\s?ms/.test(t);
      if (!ok) await sleep(500);
    }
    if (!ok) fail("the Traces tab listed no span");
    else info("traces tab lists spans");
  }
  // 3b. analytics: a visitor signs up; the console shows the event + user
  if (ANALYTICS) {
    const visitor = await browser.newContext({ ignoreHTTPSErrors: true });
    try {
      const vp = await visitor.newPage();
      await vp.goto(ORIGIN + "/", { waitUntil: "domcontentloaded" });
      await vp.getByText("Sign up", { exact: true }).first().click();
      // The app confirms the tracked sign-up in its own view.
      await vp.waitForFunction(() => /(^|\n)signed up(\n|$)/.test(document.body.innerText), null, { timeout: 10000 });
    } catch (e) {
      let vt = "";
      try { vt = (await visitor.pages()[0].evaluate(() => document.body.innerText)).replace(/\n/g, " | ").slice(0, 200); } catch {}
      fail("the fixture visitor could not sign up: " + String(e).split("\n")[0] + " — page: " + vt);
    } finally {
      await visitor.close();
    }
    await clickTab(page, "Analytics");
    const end = Date.now() + 15000;
    let t = "", users = 0, seen = false;
    while (Date.now() < end) {
      t = await bodyText(page);
      seen = t.includes("console_e2e_signup");
      users = Number((t.match(/IDENTIFIED USERS[^\n]*\n\s*(\d+)/i) || [])[1] || 0);
      if (seen && users > 0) break;
      await sleep(500);
    }
    if (!seen) fail("the Analytics tab did not list the tracked console_e2e_signup event");
    if (users <= 0) fail(`the Analytics tab counts ${users} identified users after an identified sign-up`);
    if (seen && users > 0) info(`analytics tab lists console_e2e_signup, identified users ${users}`);
  }
  await clickTab(page, "Overview");

  // 4. the live channel holds past the old 30 s cut
  const holdUntil = steadyFrom + 42000;
  const badBanner = [];
  while (Date.now() < holdUntil) {
    const b = await bannerState(page);
    if (b === "reconnecting" || b === "offline" || b === "lost") badBanner.push(b);
    await sleep(2000);
  }
  const steadySse = sseFailures.filter((f) => f.phase === "steady");
  if (steadySse.length) fail(`the console's SSE failed ${steadySse.length}x while the backend was up: ${steadySse.map((f) => f.err).join(", ")}`);
  if (badBanner.length) fail(`the banner showed ${[...new Set(badBanner)].join("/")} ${badBanner.length}x in 40 s with the backend up`);
  if (!badBanner.length && !steadySse.length) info(`live channel held ${Math.round((Date.now() - steadyFrom) / 1000)} s with no banner`);
  const before = headerOf(await bodyText(page));

  // The console follows the app's sign-in: it re-runs the app's check at most
  // every 60 s. This fixture's Sky.Live sign-in lives in a memory-store
  // session, which a restart ends, and the console then (correctly) ends with
  // it. Give the admin the fixture's app cookie as well, the way an app whose
  // sign-in outlives a restart has one, so step 5 still measures recovery.
  if (APP_AUTH) await ctx.addCookies([{ name: "session", value: "admin-session", url: ORIGIN }]);

  // 5. restart the backend; the console must recover by itself
  phase = "restart";
  const navBefore = navigations;
  const stoppedAt = Date.now();
  await stopApp();
  await sleep(1000);
  startApp();
  const restartedAt = Date.now();
  if (!(await waitPort(PORT, 30000))) throw new Error("app did not come back\n" + appProc.logTail());
  const recovered = await waitHeader(page, (h) => h.mode === "prod" && before && h.uptime < before.uptime, 15000);
  const tookS = ((Date.now() - restartedAt) / 1000).toFixed(1);
  if (!recovered || !before || recovered.uptime >= before.uptime) {
    fail(`the console did not recover within 15 s of the restart (banner: ${await bannerState(page)}; header: ${recovered ? recovered.raw : "none"})`);
    // What the page did around the restart, so a failure says why.
    info(`page now: ${page.url()}; body: ${JSON.stringify((await bodyText(page)).slice(0, 160))}`);
    for (const n of navLog.filter((n) => n.at >= stoppedAt - 2000)) {
      info(`  navigation ${((n.at - restartedAt) / 1000).toFixed(1)} s after the restart: ${n.url}${n.failed ? " FAILED " + n.failed : ""}`);
    }
    for (const f of sseFailures.filter((f) => f.at >= stoppedAt - 2000).slice(0, 8)) {
      info(`  stream failure ${((f.at - restartedAt) / 1000).toFixed(1)} s after the restart: ${f.err}`);
    }
    for (const e of consoleErrors.filter((e) => e.phase === "restart").slice(0, 8)) info(`  console: ${e.text}`);
  } else {
    info(`recovered in ${tookS} s: ${recovered.raw} (page loads during recovery: ${navigations - navBefore})`);
  }
  phase = "recovered";
  await sleep(5000);
  const b2 = await bannerState(page);
  if (b2 === "reconnecting" || b2 === "offline" || b2 === "lost") fail(`after recovery the banner shows ${b2}`);
  if (navigations - navBefore > 2) fail(`recovery reloaded the page ${navigations - navBefore} times (a reload loop)`);
  const h3 = headerOf(await bodyText(page));
  if (recovered && (!h3 || h3.uptime <= recovered.uptime)) fail("after recovery the uptime does not count up");

  // 6. errors
  const hard = consoleErrors.filter((e) => e.phase === "steady" || e.phase === "recovered");
  if (hard.length) fail(`console errors with the backend up: ${hard.map((e) => e.text).join(" | ")}`);
  if (cspViolations.length) fail(`CSP violations: ${cspViolations.join(" | ")}`);
  const allowed = consoleErrors.filter((e) => e.phase === "restart").length;
  if (allowed) info(`${allowed} console error(s) during the restart window (the old connection dropping)`);

  // 7. under SKY_CONSOLE_AUTH=app a console cookie is not a 4-hour bearer
  // token. (a) `_logout` revokes it on the server: a copy of it, replayed
  // without the app's own session, is refused at once. (b) once the app stops
  // admitting the browser (sign-out, demotion), the console refuses it within
  // the 60 s re-check window. (c) a console tab left open through that
  // sign-out stops receiving data and shows it is signed out in that window.
  if (APP_AUTH) {
    phase = "revoke";
    // Park `page` on the app before `_logout`. It is still the console tab
    // from the steps above, and `_logout` ends its session: its live channel
    // then reports auth-required and the console reloads itself. That reload
    // raced the `page.goto("/")` in signIn below ("navigation is interrupted
    // by another navigation", seen on a release run). Step (c) opens its own
    // console tab for the signed-out case.
    await page.goto(ORIGIN + "/", { waitUntil: "domcontentloaded" });
    const consoleCookieOf = async () => (await ctx.cookies(ORIGIN)).find((c) => c.name === "__Host-sky_console");
    await ctx.request.get(ORIGIN + "/_sky/console/", { maxRedirects: 0 });
    const held = await consoleCookieOf();
    if (!held) fail("revoke: the signed-in admin holds no console cookie");
    else {
      const api = await pw.request.newContext({ ignoreHTTPSErrors: true });
      const replay = async () =>
        (await api.get(ORIGIN + "/_sky/console/", { headers: { cookie: `__Host-sky_console=${held.value}` }, maxRedirects: 0 })).status();
      const before = await replay();
      if (before !== 200) fail(`revoke: a copy of the admin's console cookie answered ${before} before _logout, want 200 (inside the re-check window)`);
      await ctx.request.get(ORIGIN + "/_sky/console/_logout", { maxRedirects: 0 });
      const after = await replay();
      if (after !== 403) fail(`revoke: a copy of the console cookie answered ${after} right after _logout, want 403 (the server revokes it)`);
      else info("_logout revokes the console cookie on the server: a copy of it gets 403 at once");
      await api.dispose();
    }
    // (b) The admin opens the console again, then stops being one in the app.
    const readmit = await ctx.request.get(ORIGIN + "/_sky/console/", { maxRedirects: 0 });
    if (readmit.status() !== 200) fail(`revoke: the admin could not reopen the console after _logout (${readmit.status()})`);
    await ctx.addCookies([{ name: "session", value: "signed-out", url: ORIGIN }]);
    // (c) An open console tab: the admin (signed in through the app, the
    // model) keeps a console tab open while the app signs them out. The
    // tab's live data must stop and the tab must show it is signed out
    // within the same window. The gate used to run only when the stream
    // opened, so the open tab kept receiving telemetry after the 403.
    await signIn("admin");
    const tab = await ctx.newPage();
    tab.on("console", (m) => {
      if (m.type() === "error") consoleErrors.push({ phase, text: m.text().slice(0, 200) });
    });
    await tab.goto(ORIGIN + "/_sky/console/", { waitUntil: "domcontentloaded" });
    const reqTotal = async () => {
      const m = (await bodyText(tab)).match(/REQUESTS TOTAL\s*\n\s*(\d+)/i);
      return m ? Number(m[1]) : null;
    };
    const tabSignedOut = async () => {
      const t = await bodyText(tab);
      return /Sky Console — 403|consoleAuth denied/.test(t) || (await bannerState(tab)) === "lost";
    };
    {
      const first = await reqTotal();
      for (let i = 0; i < 3; i++) await ctx.request.get(ORIGIN + "/").catch(() => {});
      let moved = false;
      const end = Date.now() + 12000;
      while (Date.now() < end && !moved) {
        const n = await reqTotal();
        moved = first !== null && n !== null && n > first;
        if (!moved) await sleep(500);
      }
      if (!moved) fail(`open tab: the admin's console tab shows no live data before the sign-out (requests total ${first})`);
      else info("open tab: the admin's console tab receives live data");
    }
    await signIn("user");
    const demotedAt = Date.now();
    let refusedAfter = -1;
    let tabOutAfter = -1;
    while (Date.now() < demotedAt + 68000 && (refusedAfter < 0 || tabOutAfter < 0)) {
      if (tabOutAfter < 0 && (await tabSignedOut())) tabOutAfter = Math.round((Date.now() - demotedAt) / 1000);
      if (refusedAfter < 0) {
        const r = await ctx.request.get(ORIGIN + "/_sky/console/", { maxRedirects: 0 });
        if (r.status() === 403) refusedAfter = Math.round((Date.now() - demotedAt) / 1000);
      }
      await sleep(2000);
    }
    if (refusedAfter < 0) fail("revoke: 68 s after the app signed the admin out, the console still opens (the cookie outlives the sign-in)");
    else info(`signed out of the app: the console refuses the browser after ${refusedAfter} s (re-check window 60 s)`);
    if (refusedAfter >= 0 && (await consoleCookieOf())) fail("revoke: the refusal did not clear the browser's console cookie");
    if (tabOutAfter < 0) {
      fail(`open tab: 68 s after the app signed the admin out, the open console tab does not show it is signed out (requests total ${await reqTotal()}, banner ${await bannerState(tab)})`);
    } else {
      // Traffic keeps coming; the signed-out tab must not count it.
      const a = await reqTotal();
      for (let i = 0; i < 4; i++) await ctx.request.get(ORIGIN + "/").catch(() => {});
      await sleep(4000);
      const b = await reqTotal();
      if (a !== null && b !== null && b > a) fail(`open tab: the signed-out console tab still receives live data (requests total ${a} -> ${b})`);
      else info(`open tab: the console tab shows it is signed out after ${tabOutAfter} s and its live data stops (requests total ${a} -> ${b})`);
    }
    await tab.close();
  }
} catch (e) {
  fail("run aborted: " + (e && e.stack ? e.stack.split("\n").slice(0, 3).join(" ") : e));
} finally {
  if (failures.length && caddyProc && caddyProc.logTail) {
    const t = caddyProc.logTail();
    if (t) console.log(`${tag} caddy log (abort/EOF/error lines):\n${t}`);
  }
  if (failures.length && appProc && appProc.logTail) console.log(`${tag} app log tail:\n${appProc.logTail()}`);
  try { if (browser) await browser.close(); } catch {}
  await stopApp();
  if (caddyProc && caddyProc.exitCode === null) caddyProc.kill("SIGTERM");
  console.log(failures.length ? `${tag} FAIL (${failures.length})` : `${tag} PASS`);
  process.exit(failures.length ? 1 : 0);
}
