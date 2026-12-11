#!/usr/bin/env node
// scripts/mfa-e2e-verify.mjs
//
// Browser e2e for the second factors of Std.Auth (#411), driven by
// scripts/mfa-e2e.sh against the fixture rust/crates/sky/tests/fixtures/mfa-e2e,
// under SKY_CSP=strict. Chromium runs a virtual WebAuthn authenticator (CDP
// WebAuthn domain: CTAP2, internal, resident keys, user verification).
// Asserted, for one build:
//
//   * the user registers (Std.Auth);
//   * TOTP: enrolment, confirmation with a code computed here from the shown
//     secret (RFC 6238), and a sign-in with the password and a new code;
//     the code used at confirmation is refused (replay);
//   * Passkey: registration through the island "sky-passkey" and
//     /_sky/passkey.js, then a sign-in with no user name that the server
//     proves is user 1;
//   * zero securitypolicyviolation events, zero page errors.
//
// SKY_E2E_CHANNEL names a Playwright Chromium channel ("chrome" for Google
// Chrome) instead of the bundled Chromium.
//
// Usage: node scripts/mfa-e2e-verify.mjs <app-binary> --port N [--mode live|spa] [--cwd DIR]
import pw from "playwright";
import { spawn } from "node:child_process";
import { createHmac } from "node:crypto";
import { guardChild } from "./lib/child-guard.mjs";
import { dirname } from "node:path";

const { chromium } = pw;
const argv = process.argv.slice(2);
const APP = argv[0];
function arg(name, dflt) {
  const i = argv.indexOf(name);
  return i >= 0 && i + 1 < argv.length ? argv[i + 1] : dflt;
}
if (!APP) {
  console.error("usage: mfa-e2e-verify.mjs <app-binary> --port N [--mode live|spa] [--cwd DIR]");
  process.exit(2);
}
const PORT = Number(arg("--port", "9580"));
const MODE = arg("--mode", "live");
const CWD = arg("--cwd", dirname(dirname(APP)));
// WebAuthn needs a domain as the relying party id: localhost (a secure
// context over plain HTTP).
const ORIGIN = `http://localhost:${PORT}`;
const TAG = `mfa/${MODE}`;

try {
  await fetch(ORIGIN + "/", { signal: AbortSignal.timeout(1000) });
  console.error(`${TAG}: harness error: port ${PORT} is already serving; stop that process first`);
  process.exit(1);
} catch (_) {}

const env = { ...process.env, PORT: String(PORT), SKY_LIVE_PORT: String(PORT), ENV: "development", SKY_CSP: "strict" };
const proc = guardChild(spawn(APP, [], { cwd: CWD, env }));
let serverLog = "";
proc.stdout.on("data", (d) => (serverLog += d));
proc.stderr.on("data", (d) => (serverLog += d));
let exited = null;
proc.on("exit", (code, sig) => (exited = { code, sig }));

const failures = [];
function check(step, ok, detail) {
  console.log(`${ok ? "ok  " : "FAIL"} [${TAG}] ${step}${detail ? ": " + detail : ""}`);
  if (!ok) failures.push(step);
}

async function waitListening() {
  for (let i = 0; i < 240; i++) {
    if (exited) throw new Error(`app exited early (${JSON.stringify(exited)})\n${serverLog}`);
    try {
      const r = await fetch(ORIGIN + "/");
      if (r.status < 500) return r;
    } catch (_) {}
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error("app never listened\n" + serverLog);
}

function base32Decode(s) {
  const alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
  let bits = 0, value = 0;
  const out = [];
  for (const ch of s.replace(/=+$/, "").toUpperCase()) {
    value = (value << 5) | alpha.indexOf(ch);
    bits += 5;
    if (bits >= 8) {
      out.push((value >>> (bits - 8)) & 0xff);
      bits -= 8;
    }
  }
  return Buffer.from(out);
}

// RFC 6238: HMAC-SHA-1, 6 digits, 30 seconds, `offset` steps from now.
function totp(secret, offset) {
  const step = Math.floor(Date.now() / 1000 / 30) + offset;
  const msg = Buffer.alloc(8);
  msg.writeBigUInt64BE(BigInt(step));
  const h = createHmac("sha1", base32Decode(secret)).update(msg).digest();
  const o = h[h.length - 1] & 0x0f;
  const bin = ((h[o] & 0x7f) << 24) | (h[o + 1] << 16) | (h[o + 2] << 8) | h[o + 3];
  return String(bin % 1000000).padStart(6, "0");
}

const status = (page) => page.evaluate(() => (document.getElementById("status") || {}).textContent || "");
async function statusIs(page, want, ms = 15000) {
  try {
    await page.waitForFunction((w) => ((document.getElementById("status") || {}).textContent || "").startsWith(w), want, { timeout: ms });
    return true;
  } catch (_) {
    return false;
  }
}

let browser;
try {
  await waitListening();
  browser = await chromium.launch({ headless: true, channel: process.env.SKY_E2E_CHANNEL || undefined });
  const context = await browser.newContext({ viewport: { width: 1000, height: 900 } });
  const violations = [];
  const errors = [];
  await context.exposeBinding("__skyCspReport", (_src, v) => violations.push(v));
  await context.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) => {
      try {
        window.__skyCspReport(`${e.violatedDirective} blocked=${e.blockedURI}`);
      } catch (_) {}
    }, true);
  });
  const page = await context.newPage();
  page.on("pageerror", (e) => errors.push("[pageerror] " + e.message));

  // A virtual platform authenticator with resident keys and user verification.
  const cdp = await context.newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  const { authenticatorId } = await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });

  await page.goto(ORIGIN + "/", { waitUntil: "load" });
  if (MODE === "spa") {
    await page.waitForFunction(() => !document.documentElement.hasAttribute("data-sky-hydrating"), null, { timeout: 30000 });
  } else {
    await page.waitForTimeout(1000);
  }
  check("the passkey script registered its island", await page.evaluate(() => !!(window.Sky && window.Sky.island)));

  await page.click("#setup");
  check("the user registers", await statusIs(page, "user 1"), await status(page));

  // TOTP
  await page.click("#enrol");
  check("the TOTP enrolment starts", await statusIs(page, "enrolment started"), await status(page));
  const secret = await page.evaluate(() => document.getElementById("secret").textContent.trim());
  check("the secret is 32 base32 characters", /^[A-Z2-7]{32}$/.test(secret), secret.length + " chars");
  const first = totp(secret, 0);
  await page.fill("#code", first);
  await page.waitForTimeout(300);
  await page.click("#confirm");
  check("a code from the secret confirms the factor", await statusIs(page, "totp on, 10 recovery codes"), await status(page));
  await page.click("#signin-totp");
  check("the code used at confirmation is refused (replay)", await statusIs(page, "error PermissionDenied"), await status(page));
  await page.fill("#code", totp(secret, 1));
  await page.waitForTimeout(300);
  await page.click("#signin-totp");
  check("the password and a new code sign in", await statusIs(page, "signed in with totp as 1"), await status(page));

  // Passkey
  await page.click("#register-passkey");
  check("a passkey registers through the island", await statusIs(page, "passkey registered"), await status(page));
  const { credentials } = await cdp.send("WebAuthn.getCredentials", { authenticatorId });
  check("the authenticator holds one resident credential", credentials.length === 1 && credentials[0].isResidentCredential, JSON.stringify(credentials.map((c) => c.isResidentCredential)));
  await page.click("#signin-passkey");
  check("the passkey signs in with no user name", await statusIs(page, "signed in with passkey as 1"), await status(page));

  check("zero securitypolicyviolation events", violations.length === 0, violations.slice(0, 3).join(" | "));
  check("zero page errors", errors.length === 0, errors.slice(0, 3).join(" | "));
} catch (e) {
  failures.push(String(e && e.stack ? e.stack : e));
  console.log(`FAIL [${TAG}] ${e && e.stack ? e.stack : e}`);
} finally {
  if (browser) await browser.close().catch(() => {});
  proc.kill("SIGTERM");
}

if (failures.length) {
  console.log(`${TAG}: FAIL (${failures.length})`);
  if (process.env.MFA_E2E_VERBOSE) console.log(serverLog);
  process.exit(1);
}
console.log(`${TAG}: PASS`);
