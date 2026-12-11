// scripts/lib/console-totp.mjs — the Sky Console's second factor in e2e
// drivers (#412). With SKY_CONSOLE_TOTP_SECRET set, the console's token
// sign-in asks for a TOTP code (the factor is optional; without the secret
// the token alone signs in). These drivers keep the second-factor path
// covered: they set CONSOLE_TOTP_SECRET in the app's environment and call
// submitConsoleCode after they submit the token.
import { createHmac } from "node:crypto";

// A fixed test secret (base32), never a real one.
export const CONSOLE_TOTP_SECRET = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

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

function codeAt(secret, step) {
  const msg = Buffer.alloc(8);
  msg.writeBigUInt64BE(BigInt(step));
  const h = createHmac("sha1", base32Decode(secret)).update(msg).digest();
  const o = h[h.length - 1] & 0x0f;
  const bin = ((h[o] & 0x7f) << 24) | (h[o + 1] << 16) | (h[o + 2] << 8) | h[o + 3];
  return String(bin % 1000000).padStart(6, "0");
}

// consoleTotpCode is the RFC 6238 code (HMAC-SHA-1, 6 digits, 30 s) for
// `offset` steps from now.
export function consoleTotpCode(secret = CONSOLE_TOTP_SECRET, offset = 0) {
  return codeAt(secret, Math.floor(Date.now() / 1000 / 30) + offset);
}

// A step is used once per console process. Each sign-in takes the first step
// after the last one used, which the server accepts while it is at most one
// step ahead of now (the window); past that it waits for the clock.
let lastStep = -1;

async function nextCode(secret) {
  for (;;) {
    const now = Math.floor(Date.now() / 1000 / 30);
    const step = Math.max(now, lastStep + 1);
    if (step <= now + 1) {
      lastStep = step;
      return codeAt(secret, step);
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
}

// submitConsoleCode fills the code form, when the page shows one, and
// waits for the console. It returns true when there was a code step.
export async function submitConsoleCode(page, secret = CONSOLE_TOTP_SECRET) {
  const code = page.locator("input[name=code]");
  if ((await code.count()) === 0) return false;
  await code.fill(await nextCode(secret));
  await Promise.all([
    page.waitForNavigation({ waitUntil: "domcontentloaded" }),
    page.locator("button[type=submit]").click(),
  ]);
  return true;
}
