// A tiny stand-in for benchd that speaks the v1 JSON-RPC contract over a Windows named pipe (or a
// unix socket) and serves fixtures/json. It exists to test the app's REAL transport path
// (Rust named-pipe client, reconnect, notifications) without the real helper. Dev tool only.
//
//   node scripts/mock-benchd.mjs                          # listens on \\.\pipe\cb-mock
//   set CB_PIPE=\\.\pipe\cb-mock && npm run tauri dev     # point the app at it (no CB_FAKE)
//
// Not a second fake backend: it answers a small fixed set of methods and exits with the process.

import net from "node:net";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const fx = (n) => JSON.parse(readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../../fixtures/json", n), "utf8"));
const path = process.argv[2] ?? (process.platform === "win32" ? "\\\\.\\pipe\\cb-mock" : "/tmp/cb-mock.sock");
const snapshot = fx("snapshot.json");
const ledger = fx("ledger.json");
let tick = 0;

const sim = () => {
  tick += 1;
  const s = structuredClone(snapshot);
  s.ts = new Date().toISOString();
  for (const r of s.readings) {
    if (r.id === "cpu.tctl") r.value = +(50 + 8 * Math.sin(tick / 5)).toFixed(1);
    if (r.id === "cpu.package_power") r.value = Math.round(60 + 30 * Math.sin(tick / 5));
  }
  return s;
};

const handlers = {
  "system.info": () => fx("system_info.json"),
  "sensors.snapshot": () => sim(),
  "sensors.stats": () => ({ since: new Date().toISOString(), stats: { "cpu.tctl": { min: 42, avg: 50, max: 59, n: tick } } }),
  "sensors.reset_stats": () => ({ since: new Date().toISOString() }),
  "tune.live": () => fx("live_tune.json"),
  "tune.bios": () => fx("bios_tune.json"),
  "events.list": () => ({ events: fx("events.json") }),
  "bench.tests": () => ({
    builtin: [{ id: "catch", name: "Catch test", kind: "builtin", params: { rounds: { type: "int", default: 4, min: 1, max: 48 } }, destructive: false }],
    recipes: [fx("recipe_corecycler.json")],
  }),
  "ledger.query": (p) => ({ rows: ledger.filter((r) => !p?.kind || r.kind === p.kind).slice(0, p?.limit ?? 50) }),
};

net
  .createServer((sock) => {
    console.log("client connected");
    let sub = null;
    let buf = "";
    const send = (o) => sock.write(JSON.stringify(o) + "\n");
    sock.on("data", (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        if (!line.trim()) continue;
        const req = JSON.parse(line);
        const { id, method, params } = req;
        if (method === "sensors.subscribe") {
          clearInterval(sub);
          sub = setInterval(() => send({ jsonrpc: "2.0", method: "sensors.update", params: sim() }), params?.interval_ms ?? 1000);
          send({ jsonrpc: "2.0", id, result: { v: 1, ok: true } });
        } else if (method === "events.subscribe") {
          send({ jsonrpc: "2.0", id, result: { v: 1, ok: true } });
        } else if (method === "bench.run") {
          const run_id = "mock-run-1";
          send({ jsonrpc: "2.0", id, result: { v: 1, run_id } });
          let pct = 0;
          const t = setInterval(() => {
            pct += 20;
            const done = pct >= 100;
            send({ jsonrpc: "2.0", method: "bench.progress", params: { run_id, test: params.test, state: done ? "passed" : "running", pct, crumb: `mock step ${pct / 20}`, started: new Date().toISOString(), ended: done ? new Date().toISOString() : null, result: null } });
            if (done) clearInterval(t);
          }, 1000);
        } else if (/^(tune\.set_|fans\.)/.test(method)) {
          send({ jsonrpc: "2.0", id, error: { code: -32001, message: "NotInV1", data: { v: 1 } } });
        } else if (handlers[method]) {
          send({ jsonrpc: "2.0", id, result: { v: 1, ...handlers[method](params) } });
        } else {
          send({ jsonrpc: "2.0", id, error: { code: -32601, message: `Method not found: ${method}`, data: { v: 1 } } });
        }
      }
    });
    sock.on("close", () => {
      clearInterval(sub);
      console.log("client gone");
    });
    sock.on("error", () => {});
  })
  .listen(path, () => console.log("mock benchd listening on", path));
