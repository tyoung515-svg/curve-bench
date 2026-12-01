// Screenshots the running Curve Bench window through the WebView2 remote-debugging port.
// Dev tool only (Node 22+, no dependencies). Start the app with:
//   set WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222
//   set CB_FAKE=1
//   npm run tauri dev
// Then:
//   node scripts/cdp-shot.mjs --route tune --out tune.png --width 1440
// Options: --route monitor|tune|bench  --out file.png  --width px  --height px (default: full page)
//          --js "code"   run in the page before the shot (e.g. click a button)   --wait ms (default 2500)
//          --port 9222
//          --selector "css"   crop the shot to that element (e.g. 'section[aria-label="Core headroom"]'); with it the page is laid out at its full height first

import { writeFileSync, mkdirSync } from "node:fs";
import { dirname } from "node:path";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith("--") ? [...acc, [a.slice(2), all[i + 1]]] : acc), []),
);
const port = args.port ?? "9222";
const width = Number(args.width ?? 1440);
const wait = Number(args.wait ?? 2500);
const out = args.out ?? "shot.png";

const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
const page = targets.find((t) => t.type === "page" && /localhost:1420|tauri\.localhost/.test(t.url)) ?? targets.find((t) => t.type === "page");
if (!page) throw new Error("no page target on the debugging port");

const ws = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error("websocket failed")); });
let id = 0;
const pending = new Map();
ws.onmessage = (m) => {
  const msg = JSON.parse(m.data);
  if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
};
const send = (method, params = {}) => new Promise((res, rej) => {
  const i = ++id;
  pending.set(i, (m) => (m.error ? rej(new Error(`${method}: ${m.error.message}`)) : res(m.result)));
  ws.send(JSON.stringify({ id: i, method, params }));
});
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

await send("Emulation.setDeviceMetricsOverride", { width, height: Number(args.height ?? 900), deviceScaleFactor: 1, mobile: false });
if (args.route) await send("Runtime.evaluate", { expression: `location.hash = '#/${args.route}'` });
await sleep(wait);
if (args.js) {
  const r = await send("Runtime.evaluate", { expression: args.js, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) console.error("js error:", r.exceptionDetails.text, r.exceptionDetails.exception?.description);
  else if (r.result?.value !== undefined) console.log("js result:", JSON.stringify(r.result.value));
  await sleep(800);
}
let clip;
if (!args.height) {
  const m = await send("Page.getLayoutMetrics");
  const size = m.cssContentSize ?? m.contentSize;
  clip = { x: 0, y: 0, width, height: Math.ceil(size.height), scale: 1 };
  await send("Emulation.setDeviceMetricsOverride", { width, height: Math.ceil(size.height), deviceScaleFactor: 1, mobile: false });
  await sleep(300);
}
if (args.selector) {
  const r = await send("Runtime.evaluate", {
    expression: `(() => { const e = document.querySelector(${JSON.stringify(args.selector)}); if (!e) return null; const b = e.getBoundingClientRect(); return { x: b.left + scrollX, y: b.top + scrollY, width: b.width, height: b.height }; })()`,
    returnByValue: true,
  });
  const b = r.result?.value;
  if (!b) throw new Error("selector matched nothing: " + args.selector);
  clip = { x: Math.floor(b.x), y: Math.floor(b.y), width: Math.ceil(b.width), height: Math.ceil(b.height), scale: 1 };
}
const shot = await send("Page.captureScreenshot", { format: "png", ...(clip ? { clip } : {}), fromSurface: true });
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, Buffer.from(shot.data, "base64"));
console.log("saved", out);
await send("Emulation.clearDeviceMetricsOverride");
ws.close();
