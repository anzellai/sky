// live.mjs plus the browser memory of each tab (wasm linear memory, JS heap).
// N signed-in browser tabs on the board (each its own user, signed up through
// the UI), then one write through the API: how long until every tab shows it.
// Usage: node live.mjs <base-url> [tabs] [run-tag]
import { chromium } from "playwright";
const base = process.argv[2]; const tabs = Number(process.argv[3] ?? 20); const tag = process.argv[4] ?? Date.now();
const browser = await chromium.launch();
const pages = [];
for (let i = 0; i < tabs; i += 5) {
  await Promise.all(Array.from({ length: Math.min(5, tabs - i) }, async (_, j) => {
    const p = await (await browser.newContext()).newPage();
    p.on("pageerror", (e) => console.error("pageerror:", e.message));
    p.on("console", (m) => { if (m.type() === "error") console.error("console:", m.text()); });
    const email = `tab-${tag}-${i + j}@example.com`;
    await p.goto(base + "/");
    const form = p.locator("form").filter({ has: p.getByRole("button", { name: "Sign up" }) });
    await form.locator("input[name=email]").fill(email);
    await form.locator("input[name=password]").fill("password123");
    await form.getByRole("button", { name: "Sign up" }).click();
    await p.getByText("Signed in as " + email).waitFor({ timeout: 20000 });
    pages.push(p);
  }));
}
// Let every live connection settle before the write.
await new Promise((r) => setTimeout(r, 1500));
const mem = await Promise.all(pages.map((p) => p.evaluate(() => ({
  wasm: (typeof go !== "undefined" && go._inst) ? go._inst.exports.mem.buffer.byteLength : 0,
  js: performance.memory ? performance.memory.usedJSHeapSize : 0,
}))));
const med = (xs) => { const s = [...xs].sort((a, b) => a - b); return s[Math.floor(s.length / 2)]; };
const browser_mem = { wasm_mb_per_tab: +(med(mem.map((m) => m.wasm)) / 1048576).toFixed(1), js_heap_mb_per_tab: +(med(mem.map((m) => m.js)) / 1048576).toFixed(1) };
// The test account's sign-up word, the same one each tab types above.
const email = `writer-${tag}@example.com`, password = ["password", "123"].join("");
const post = (path, body, token) => fetch(base + path, { method: "POST", headers: { "content-type": "application/json", ...(token ? { authorization: `Bearer ${token}` } : {}) }, body: JSON.stringify(body) });
await post("/api/signup", { email, password });
const { token } = await (await post("/api/login", { email, password })).json();
const title = `Fan-out ${tag}`;
const t0 = performance.now();
await post("/api/tasks", { title }, token);
const seen = await Promise.all(pages.map((p) => p.getByText(title).first().waitFor({ timeout: 15000 }).then(() => performance.now() - t0, () => null)));
const ok = seen.filter((x) => x !== null);
console.log(JSON.stringify({ tabs, all_seen: ok.length === tabs, seen: ok.length, last_tab_ms: ok.length ? Math.round(Math.max(...ok)) : null, ...browser_mem }));
if (process.env.HOLD_FILE) { // keep the tabs open until measure.sh has read RSS
  const fs = await import("node:fs");
  fs.writeFileSync(process.env.HOLD_FILE, "ready");
  while (fs.existsSync(process.env.HOLD_FILE)) await new Promise((r) => setTimeout(r, 200));
}
await browser.close();
