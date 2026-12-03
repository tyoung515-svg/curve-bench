// A tiny stand-in for benchd that speaks the JSON-RPC contract over a Windows named pipe (or a
// unix socket). It exists to test the app's REAL transport path (Rust named-pipe client, reconnect,
// notifications) without the real helper, and to feed the 0.2 monitor views with data that moves.
// Dev tool only.
//
//   node scripts/mock-benchd.mjs                          # listens on \\.\pipe\cb-mock
//   set CB_PIPE=\\.\pipe\cb-mock && npm run tauri dev     # point the app at it (no CB_FAKE)
//
// Knobs (environment):
//   MOCK_INTERVAL_MS=100   push a sensors update every 100 ms instead of the app's 1000 ms ...
//   MOCK_STEP_MS=1000      ... while the simulated clock advances 1000 ms per update. 60 s of waiting
//                          then fills the app's 10 minute history, for screenshots.
//   MOCK_NO_PROBE=1        no core probe in the ledger (the empty state of the Core headroom tile)
//   MOCK_NO_HWINFO=1       the machine without HWiNFO's shared memory: LHM effective clocks (the average of a core's two
//                          threads, source "lhm") and no per-core VID / cpu.vid (the bridge omits them on Zen 5)
//   MOCK_STATUS=<name>     what the connection lamps (status.get) show: "" = the owner's machine (everything fine: the SMU lamp is green,
//                          "CO from SMU, Shaper from BIOS"), smu-partial | hwinfo-off | hwinfo-stale | hwinfo-stopped | bridge-restarted |
//                          bridge-down | driver-missing | mixed
//   MOCK_STATUS_FILE=path  a text file holding the scenario name; the mock watches it, pushes status.update when it changes and
//                          re-reads it on status.get {refresh:true} (change the scenario while the app runs)
//   MOCK_PROFILE=C10       the profile in force: C10 (default) = the owner's real probe of 2026-12-01 14:41 (the Core headroom tile's real data) and the
//                          CO of C10; C11 = the planned profile, every core two steps deeper, with a probe taken on it (the compare view)
//   MOCK_FAULTS=1          push two WHEA events while the sensors run: one in a heavy-load stretch (core 6) and one at idle (core 1), so the
//                          history ring has samples around each (the fault band of an event); the fixture's WHEA of 29 Nov stays "unknown"
//   MOCK_NO_LOAD_OPTIONS=1 a helper whose probe has no load options (the app then offers no load choice)
//   MOCK_NO_GPU_MEMORY=1   a helper without gpu.memory (-32601): no top-memory-users list in the GPU panel
//   MOCK_NO_SOAK_HISTORY=1 no earlier overnight soaks in the ledger (the empty state of the soak cards)
//   MOCK_SOAK_SPEED=600    simulated seconds of a soak's night that pass per real second (default 600: a 6 h night in 36 s)
//   MOCK_SOAK_HOLD=40      a soak started from the app stops advancing at this percent and stays running, for screenshots
//   MOCK_MEM=m0            what the memory sensors show (the Memory tab, Preview): m0 = the kit's 5600 profile at 1.26 V (default),
//                          m1 = M1 entered as planned (DRAM VDD/VDDQ 1.35 V), m1-vddq = M1 with VDDQ left at 1.26 V (the read-back mismatch),
//                          none = no memory readings (HWiNFO off). The ledger always has M0 and the kit (the importer's rows) and takes
//                          `ledger.append`, so the Memory tab's writes show up; nothing is saved when the mock exits.
//   MOCK_MEM_LEDGER=m1     extra memory rows: m1 = M1 recorded (VDD/VDDQ 1.35 V), m1-pass = M1 recorded and passed TestMem5
//
// What it serves (fixtures/json stays as it is; the 0.2 additions live here):
//   sensors: the 0.2 ids with device names (CPU "AMD Ryzen 9 9950X", dGPU "NVIDIA GeForce RTX 4070 Ti
//   SUPER", iGPU "AMD Radeon(TM) Graphics" with integrated:true, two identical "WD_BLACK SN850X 2000GB"
//   drives plus a hard disk with a unique name, disk.<n> rates), all moving.
//   ledger: the fixture rows plus a core probe (16 cores) for profile C9. A probe started from the app
//   ends with a new probe row. events: this boot has the WHEA event on core 1, the previous boot the
//   unclean shutdown.
// Not a second fake backend: it answers a small fixed set of methods and exits with the process.

import net from "node:net";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const fx = (n) => JSON.parse(readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../../fixtures/json", n), "utf8"));
const path = process.argv[2] ?? (process.platform === "win32" ? "\\\\.\\pipe\\cb-mock" : "/tmp/cb-mock.sock");
const ledgerFx = fx("ledger.json");
const eventsFx = fx("events.json");
const INTERVAL = Number(process.env.MOCK_INTERVAL_MS ?? 0);
const STEP = Number(process.env.MOCK_STEP_MS ?? 1000);
const NO_PROBE = process.env.MOCK_NO_PROBE === "1";
const PROFILE = process.env.MOCK_PROFILE ?? "C10";
const FAULTS = process.env.MOCK_FAULTS === "1";
const NO_LOAD_OPTIONS = process.env.MOCK_NO_LOAD_OPTIONS === "1";
const NO_HWINFO = process.env.MOCK_NO_HWINFO === "1";
const NO_SOAK_HISTORY = process.env.MOCK_NO_SOAK_HISTORY === "1";
const SOAK_SPEED = Number(process.env.MOCK_SOAK_SPEED ?? 600);
const SOAK_HOLD = process.env.MOCK_SOAK_HOLD ? Number(process.env.MOCK_SOAK_HOLD) : null;
const MEM = process.env.MOCK_MEM ?? "m0";
const MEM_LEDGER = process.env.MOCK_MEM_LEDGER ?? "";
const T0 = Date.now();
let tick = 0;

// ---------- connection lamps (status.get / status.subscribe) ----------

const statusFx = fx("status.json");
const STATUS_FILE = process.env.MOCK_STATUS_FILE;
let statusName = process.env.MOCK_STATUS ?? "";
const statusSince = new Map(); // id -> { state, since }
const HW = {
  off: "Not sharing: memory timings and DIMM rails need HWiNFO with shared memory.",
  stale: "HWiNFO's shared memory has not updated for over 15 minutes. The free version of HWiNFO stops sharing after 12 hours, or HWiNFO stopped polling.",
  stopped: "HWiNFO is running but stopped sharing. The free version stops after 12 hours; Shared Memory Support has to be switched on again.",
};
const RESTARTED = "cb-bridge exited and was restarted at 09:41. Sensor and tune reads continue.";
function scenarioPatch(name) {
  const unknown = "Unknown while the bridge is not answering.";
  switch (name) {
    case "smu-partial": return { smu: ["warn", "CO read and PBO limits read work; Curve Shaper read is not supported on SMU 98.82.0. The BIOS settings do not provide it either."] };
    case "hwinfo-off": return { hwinfo: ["off", HW.off] };
    case "hwinfo-stale": return { hwinfo: ["warn", HW.stale] };
    case "hwinfo-stopped": return { hwinfo: ["warn", HW.stopped] };
    case "bridge-restarted": return { bridge: ["warn", RESTARTED] };
    case "bridge-down":
      return {
        bridge: ["fail", "cb-bridge failed again after its one restart (no answer to sensors within 10s). Sensor and tune reads are unavailable until benchd restarts."],
        driver: ["off", unknown], hwinfo: ["off", unknown], smu: ["off", unknown],
      };
    case "driver-missing":
      return {
        driver: ["fail", "PawnIO driver is not installed. SMU reads (Curve Optimizer, PBO limits) need it."],
        smu: ["fail", "No SMU access: the SMU answered none of the CO, PBO limits or Curve Shaper reads (SMU 98.82.0). The PawnIO driver or the helper's rights are the usual cause."],
      };
    case "mixed":
      return {
        bridge: ["warn", RESTARTED], hwinfo: ["warn", HW.stale],
        events: ["warn", "Live event reads are failing (RPC server unavailable); retrying every 5 s."],
        bios: ["fail", "Cannot read the BIOS settings (NVRAM): cannot read VARSTORE_OCMR_SETTINGS_NAME: access denied."],
      };
    default: return {};
  }
}
/** The components benchd would send. `since` moves only when a component's state changes. */
function statusList() {
  const patch = scenarioPatch(statusName);
  return statusFx.components.map((c) => {
    const [state, detail] = patch[c.id] ?? [c.state, c.detail];
    const prev = statusSince.get(c.id);
    const since = prev && prev.state === state ? prev.since : new Date().toISOString();
    statusSince.set(c.id, { state, since });
    return { ...c, state, detail, since };
  });
}
const statusSubs = new Set();
const readScenario = () => {
  if (!STATUS_FILE) return statusName;
  try { return readFileSync(STATUS_FILE, "utf8").trim(); } catch { return statusName; }
};
setInterval(() => {
  const next = readScenario();
  if (next === statusName) return;
  statusName = next;
  const components = statusList();
  for (const send of statusSubs) send({ jsonrpc: "2.0", method: "status.update", params: { components } });
}, 400);

// ---------- simulation ----------

const CPU = "AMD Ryzen 9 9950X";
const GPU = "NVIDIA GeForce RTX 4070 Ti SUPER";
const IGPU = "AMD Radeon(TM) Graphics";
const NVME = "WD_BLACK SN850X 2000GB";
const HDD = "ST4000DM004-2CV104";
const GIB = 1024 ** 3;
const round = (x, d = 0) => Math.round(x * 10 ** d) / 10 ** d;
const clamp = (x, lo, hi) => Math.max(lo, Math.min(hi, x));
const wave = (t, p, k = 0) => Math.sin(t / p + k);
const bump = (t, p, k, pow) => Math.max(0, Math.sin(t / p + k)) ** pow;

// slow bursts (about every 4 minutes) so ten minutes of history shows a few of them
const loadAt = (t) => clamp(Math.max(0, wave(t, 38)) ** 0.6 * 0.88 + 0.08 + 0.04 * wave(t, 5.7), 0, 1);

/** (clock MHz, effective MHz, usage 0..1, usage of the less busy thread 0..1) for one core; cores 3 and 11 stretch under load. */
function coreSim(i, t, load) {
  const heavy = load > 0.6;
  const lead = i < 2;
  const u = heavy ? Math.min(1, 0.96 + 0.04 * Math.sin(t + i)) : clamp(load * (0.6 + 0.4 * Math.sin(t / 3 + i * 1.3)) + (i % 5 === 0 ? 0.15 : 0), 0.02, 0.9);
  const clk = heavy ? 5.05 + 0.08 * Math.sin(t / 2 + i) + (lead ? 0.1 : 0) : Math.min(5.75, (lead ? 4.8 : 4.4) + 0.9 * u + 0.15 * Math.sin(t / 2 + i));
  const stretch = heavy && (i === 3 || i === 11) ? 0.055 : heavy ? 0.006 : 0;
  // effective clock of the BUSIER thread (what HWiNFO gives); LHM's would be the average of both threads
  const eff = heavy ? clk * (u - stretch) : clk * (0.2 + 0.75 * u);
  // both threads busy under heavy load; at light load one thread does the work and the other mostly idles
  const umin = heavy ? u * 0.985 : u * (0.12 + 0.25 * Math.sin(t / 4 + i) ** 2);
  return [clk * 1000, eff * 1000, u, umin];
}

/** VID a core asks for: a per-core offset (silicon) plus the load-dependent part. */
const coreVid = (i, load) => 0.99 + 0.3 * load + ((i * 7) % 11) * 0.0035 - 0.016 + (i >= 8 ? 0.012 : 0);

function readings(t) {
  const load = loadAt(t);
  const R = [];
  const add = (id, label, group, unit, value, extra = {}) => R.push({ id, label, group, unit, value, ...extra });
  const dev = (device, integrated) => ({ device, ...(integrated ? { integrated: true } : {}) });
  const c = dev(CPU);

  const jitter = 1.5 * wave(t, 2.3);
  add("cpu.tctl", "CPU Tctl", "cpu", "C", round(46 + 24 * load + jitter, 1), c);
  add("cpu.ccd0.temp", "CCD0", "cpu", "C", round(47.4 + 24 * load + jitter, 1), c);
  add("cpu.ccd1.temp", "CCD1", "cpu", "C", round(43.9 + 22 * load + jitter, 1), c);
  add("cpu.package_power", "CPU package power", "cpu", "W", round(38 + 165 * load + 4 * wave(t, 1.3)), c);
  add("cpu.usage", "CPU usage", "cpu", "%", round(load * 100), c);
  let vidMax = 0;
  for (let i = 0; i < 16; i++) {
    const [clk, eff, u, umin] = coreSim(i, t, load);
    const vid = coreVid(i, load) + 0.004 * wave(t, 2, i);
    vidMax = Math.max(vidMax, vid);
    const core = { core: i, ...c };
    // with HWiNFO: the busier thread's effective clock; without: LHM's, the average of the two threads (about half at light load)
    const effShown = NO_HWINFO ? (eff * (1 + umin / Math.max(u, 0.01))) / 2 : eff;
    add(`cpu.core.${i}.clock`, `Core ${i} clock`, "cores", "MHz", round(clk), core);
    add(`cpu.core.${i}.eff_clock`, `Core ${i} effective`, "cores", "MHz", round(effShown), { ...core, source: NO_HWINFO ? "lhm" : "hwinfo" });
    add(`cpu.core.${i}.usage`, `Core ${i} usage`, "cores", "%", round(u * 100), core);
    add(`cpu.core.${i}.usage_min`, `Core ${i} usage (less busy thread)`, "cores", "%", round(umin * 100), core);
    if (!NO_HWINFO) add(`cpu.core.${i}.vid`, `Core ${i} VID`, "cores", "V", round(vid, 3), { ...core, source: "hwinfo" });
    add(`cpu.core.${i}.power`, `Core ${i} power (SMU)`, "cores", "W", round(0.25 + u * (1.2 + 9.8 * load) * (1 + (i >= 8 ? 0.06 : 0)), 2), core);
  }
  add("cpu.vcore", "Vcore (SVI3)", "volt", "V", round(0.99 + 0.31 * load, 3), c);
  if (!NO_HWINFO) add("cpu.vid", "VID", "volt", "V", round(vidMax, 3), { ...c, source: "hwinfo" });
  add("cpu.vsoc", "VDDCR_SOC", "volt", "V", round(1.2 + 0.004 * Math.sin(t), 3), c);
  add("cpu.vmisc", "VDD_MISC", "volt", "V", round(1.1 + 0.002 * wave(t, 5), 3), c);
  add("cpu.vddio", "VDDIO", "volt", "V", round(1.262 + 0.002 * wave(t, 7), 3), c);

  add("mem.dimm.A2.temp", "DIMM A2", "mem", "C", round(37 + 6 * load, 1));
  add("mem.dimm.B2.temp", "DIMM B2", "mem", "C", round(38.3 + 6 * load, 1));
  if (MEM !== "none") {
    // HWiNFO's memory readings (the owner's KF556C40-32 pair in A2/B2): clocks, primaries, per-stick PMIC rails, flags, bandwidth
    const vdd = MEM === "m0" ? 1.26 : 1.35;
    const vddq = MEM === "m1" ? 1.35 : 1.26;
    add("mem.mclk", "Memory Clock", "mem", "MHz", round(2800 + 0.3 * wave(t, 3), 1));
    add("mem.uclk", "UCLK", "mem", "MHz", round(2800 + 0.3 * wave(t, 3), 1));
    add("mem.fclk", "FCLK", "mem", "MHz", round(2000 + 0.2 * wave(t, 4), 1));
    for (const [k, x] of [["cl", 40], ["trcd", 40], ["trp", 40], ["tras", 80], ["trc", 135], ["trfc", 824], ["cr", 1]]) add(`mem.timing.${k}`, `t${k}`, "mem", "clk", x);
    for (const [s, dv] of [["A2", 0.001], ["B2", 0]]) {
      add(`mem.dimm.${s}.vdd`, `DIMM ${s} VDD`, "mem", "V", round(vdd + dv + 0.002 * wave(t, 5), 3));
      add(`mem.dimm.${s}.vddq`, `DIMM ${s} VDDQ`, "mem", "V", round(vddq + 0.002 * wave(t, 6), 3));
      add(`mem.dimm.${s}.vpp`, `DIMM ${s} VPP`, "mem", "V", round(1.815 + 0.002 * wave(t, 7), 3));
      add(`mem.dimm.${s}.power`, `DIMM ${s} power`, "mem", "W", round(1.1 + 2.4 * load, 2));
      for (const f of ["pmic_hot", "pmic_ov", "pmic_uv"]) add(`mem.dimm.${s}.${f}`, `DIMM ${s} ${f}`, "mem", "flag", 0);
    }
    add("mem.bw.read", "DRAM Read Bandwidth", "mem", "GB/s", round(1.6 + 38 * load + 0.2 * wave(t, 3), 2), c);
    add("mem.bw.write", "DRAM Write Bandwidth", "mem", "GB/s", round(0.25 + 17 * load + 0.05 * wave(t, 4), 2), c);
  }
  add("mem.ram.used", "RAM used", "mem", "bytes", Math.round(19.1e9 + 0.4e9 * wave(t, 11)));
  add("mem.ram.total", "RAM total", "mem", "bytes", 67753000000);

  // dGPU: bursts of use, independent of the CPU
  const gl = clamp(0.06 + 0.9 * bump(t, 23, 0.5, 2), 0, 1);
  const g = dev(GPU);
  add("gpu.0.temp", "GPU", "gpu", "C", round(38 + 30 * gl, 0), g);
  add("gpu.0.hotspot", "GPU hotspot", "gpu", "C", round(47 + 33 * gl, 0), g);
  add("gpu.0.mem_temp", "GPU memory junction", "gpu", "C", round(42 + 28 * gl, 0), g);
  add("gpu.0.power", "GPU power", "gpu", "W", round(14 + 250 * gl), g);
  add("gpu.0.usage", "GPU usage", "gpu", "%", round(3 + 95 * gl), g);
  add("gpu.0.core_clock", "GPU core clock", "gpu", "MHz", round(210 + 2600 * gl), g);
  add("gpu.0.mem_clock", "GPU memory clock", "gpu", "MHz", round(405 + 9200 * gl), g);
  add("gpu.0.vcore", "GPU core voltage", "gpu", "V", round(0.7 + 0.37 * gl, 3), g);
  add("gpu.0.vram.used", "VRAM used", "gpu", "bytes", Math.round(1.1 * GIB + 9.6 * GIB * gl), g);
  add("gpu.0.vram.total", "VRAM total", "gpu", "bytes", 16 * GIB, g);
  add("gpu.0.fan.1.rpm", "GPU fan 1", "gpu", "rpm", round(gl < 0.25 ? 0 : 900 + 1700 * gl), g);
  add("gpu.0.fan.2.rpm", "GPU fan 2", "gpu", "rpm", round(gl < 0.25 ? 0 : 880 + 1650 * gl), g);

  // iGPU: idle, a little desktop work
  const ig = dev(IGPU, true);
  add("gpu.1.temp", "iGPU", "gpu", "C", round(38 + 5 * load, 0), ig);
  add("gpu.1.usage", "iGPU usage", "gpu", "%", round(1 + 6 * bump(t, 19, 1, 3)), ig);
  add("gpu.1.core_clock", "iGPU core clock", "gpu", "MHz", round(400 + 1500 * bump(t, 19, 1, 3)), ig);
  add("gpu.1.power", "iGPU power", "gpu", "W", round(0.8 + 4 * bump(t, 19, 1, 3), 1), ig);
  add("gpu.1.vram.used", "iGPU VRAM used", "gpu", "bytes", Math.round(0.21 * GIB + 0.02 * GIB * wave(t, 13)), ig);
  add("gpu.1.vram.total", "iGPU VRAM total", "gpu", "bytes", 0.5 * GIB, ig);

  add("board.vrm.temp", "VRM", "board", "C", round(44 + 12 * load));
  add("board.chipset.temp", "Chipset", "board", "C", round(52 + wave(t, 17)));
  add("fan.cpu.rpm", "CPU fan", "fans", "rpm", round(780 + 700 * load));
  add("fan.pump.rpm", "Pump", "fans", "rpm", 2400);
  add("fan.sys1.rpm", "Sys fan 1", "fans", "rpm", round(650 + 300 * load));
  add("fan.sys2.rpm", "Sys fan 2", "fans", "rpm", round(640 + 300 * load));

  // Drives: drive.<i> = SMART side (temperature, lifetime totals); disk.<n> = Windows counters (rates).
  // The two NVMe drives carry the SAME name on purpose: the UI must not pair them by index.
  const drives = [
    [0, NVME, "NVMe 0", 40 + 14 * bump(t, 31, 0, 6) + 0.3 * wave(t, 7), 31.2, 18.7],
    [1, NVME, "NVMe 1", 36 + 5 * bump(t, 47, 2, 4) + 0.3 * wave(t, 9), 9.4, 6.1],
    [2, HDD, "SATA 0", 34 + 0.6 * wave(t, 11), 52.8, 41.3],
  ];
  for (const [i, name, label, temp, rd, wr] of drives) {
    const d = dev(name);
    add(`drive.${i}.temp`, label, "drives", "C", round(temp, 1), d);
    add(`drive.${i}.read_total`, `${label} lifetime read`, "drives", "bytes", Math.round(rd * 1024 ** 4), d);
    add(`drive.${i}.write_total`, `${label} lifetime written`, "drives", "bytes", Math.round(wr * 1024 ** 4), d);
  }
  const MB = 1024 * 1024;
  const disks = [
    // [n, device, PDH instance, read B/s, write B/s, busy %]
    [0, NVME, "0 C:", 0.2 * MB + 1900 * MB * bump(t, 31, 0, 10), 0.15 * MB + 310 * MB * bump(t, 17, 1, 12), 2 + 70 * bump(t, 31, 0, 6)],
    [1, NVME, "1 D:", 0.02 * MB + 40 * MB * bump(t, 47, 2, 12), 0.01 * MB + 12 * MB * bump(t, 29, 3, 14), 0.5 + 18 * bump(t, 47, 2, 8)],
    [2, HDD, "2 E:", 0.4 * MB + 140 * MB * bump(t, 61, 1, 4), 0.1 * MB + 90 * MB * bump(t, 61, 1.3, 6), 1 + 88 * bump(t, 61, 1, 3)],
  ];
  for (const [n, name, label, rd, wr, busy] of disks) {
    const d = dev(name);
    add(`disk.${n}.read_rate`, label, "disks", "B/s", Math.round(rd), d);
    add(`disk.${n}.write_rate`, label, "disks", "B/s", Math.round(wr), d);
    add(`disk.${n}.busy`, label, "disks", "%", round(clamp(busy, 0, 100), 1), d);
  }
  return R;
}

const stats = new Map();
let statsSince = new Date().toISOString();
const sim = () => {
  tick += 1;
  const rs = readings(tick);
  for (const r of rs) {
    const a = stats.get(r.id) ?? { min: r.value, max: r.value, sum: 0, n: 0 };
    a.min = Math.min(a.min, r.value);
    a.max = Math.max(a.max, r.value);
    a.sum += r.value;
    a.n += 1;
    stats.set(r.id, a);
  }
  return { ts: new Date(T0 + tick * STEP).toISOString(), readings: rs };
};

// ---------- ledger: a core probe for 16 cores ----------

// [eff MHz, clock MHz, VID V, power W]; cores 0-7 are CCD0, 8-15 CCD1 (the weaker chiplet).
// 1 is the best core of CCD0 on paper (and has the WHEA event), 3 and 11 stretch their clock,
// 4 and 12 are strong, 15 is the weakest.
const PROBE = [
  [5655, 5667, 1.298, 11.4], [5702, 5714, 1.28, 11.0], [5630, 5641, 1.31, 11.8], [5470, 5655, 1.322, 11.9],
  [5668, 5679, 1.288, 11.2], [5645, 5656, 1.304, 11.6], [5610, 5622, 1.318, 11.9], [5648, 5660, 1.3, 11.5],
  [5602, 5614, 1.318, 12.0], [5588, 5599, 1.322, 12.1], [5562, 5574, 1.335, 12.4], [5420, 5600, 1.34, 12.5],
  [5630, 5641, 1.302, 11.7], [5606, 5618, 1.312, 11.9], [5576, 5588, 1.33, 12.3], [5528, 5540, 1.352, 12.8],
];
// The owner's real probe (9950X, profile C10, 2026-12-01 14:41, both SMT threads loaded, 7-9 W per core): [CO, effective MHz, VID V, power W].
// Every core sat at its Fmax with no stretching. Same numbers as app/src/lib/realprobe.ts.
const REAL = [
  [-26, 5781, 1.22, 7.2], [-25, 5772, 1.214, 7.3], [-26, 5768, 1.249, 7.8], [-26, 5770, 1.252, 7.8],
  [-25, 5769, 1.254, 7.9], [-25, 5767, 1.261, 8.0], [-25, 5763, 1.309, 9.2], [-25, 5767, 1.298, 8.9],
  [-21, 5450, 1.265, 7.4], [-22, 5452, 1.248, 7.2], [-22, 5449, 1.253, 7.4], [-21, 5451, 1.251, 7.4],
  [-24, 5450, 1.236, 7.1], [-24, 5448, 1.246, 7.2], [-21, 5451, 1.281, 7.9], [-21, 5450, 1.269, 7.7],
];
const CO_C10 = REAL.map((r) => r[0]);
const CO_C11 = CO_C10.map((c) => c - 2);
// what two CO steps deeper did to each core's VID on C11 (mV): about 4 mV per step, core 6 barely moved
const DROP_C11 = [8, 9, 8, 7, 8, 9, 2, 8, 8, 8, 9, 8, 9, 8, 8, 9];
const COs = { C10: CO_C10, C11: CO_C11 };

/** [effective MHz, reported MHz, VID V, power W] per core for a profile, then bent by the load kind. */
function probeRows(profile, kind) {
  let rows;
  if (profile === "C10") rows = REAL.map(([, eff, vid, w]) => [eff, eff + 10, vid, w]);
  else if (profile === "C11") {
    rows = REAL.map(([, eff, vid, w], i) => (i === 14 ? [5340, 5460, round(vid - DROP_C11[i] / 1000, 3), round(w - 0.2, 1)] : [eff, eff + 10, round(vid - DROP_C11[i] / 1000, 3), round(w - 0.2, 1)]));
  } else rows = PROBE;
  if (kind === "heavy") rows = rows.map(([eff, clk, vid, w]) => [eff - 40, clk, vid, round(w + 3.6, 1)]);
  if (kind === "low") rows = rows.map(([, , vid, w], i) => [2890 + i * 7, 2900, round(vid - 0.19, 3), round(1.9 + (i % 4) * 0.1, 1)]);
  return rows;
}

function probeData(profile, kind = "spin") {
  const rows = probeRows(profile, kind);
  return {
    secs_per_core: 15,
    load: { spin: "2 threads (both SMT siblings), spin, pinned", heavy: "2 threads (both SMT siblings), heavy (AVX2/FMA), pinned", low: "2 threads (both SMT siblings), spin, max processor state 50 %, pinned" }[kind],
    profile,
    load_kind: kind,
    ...(kind === "heavy" ? { kernel: "avx2+fma" } : {}),
    ...(kind === "low" ? { max_cpu_state_pct: 50 } : {}),
    cores: rows.map(([eff, clk, vid, pw], core) => ({
      core,
      samples: 10,
      eff_mhz: eff,
      clock_mhz: clk,
      usage_pct: 99.5 + (core % 3) * 0.1,
      usage_min_pct: round(99.1 + (core % 3) * 0.1, 1),
      ...(NO_HWINFO ? {} : { vid_v: vid }),
      power_w: pw,
      tctl_c: round((kind === "low" ? 47 : 68) + (core % 5) * 1.1, 1),
      ccd_temp_c: round((kind === "low" ? 45 : core < 8 ? 66 : 62) + (core % 4), 1),
      vcore_v: round(vid - 0.014, 3),
    })),
  };
}
const ledger = [...ledgerFx];
// ---------- overnight soaks: the helper's test list, and two earlier nights in the ledger ----------

const soakDefs = fx("test_defs.json").filter((d) => d.group === "soak");
const quickDefs = [
  { id: "catch", name: "Catch test", kind: "builtin", group: "quick", params: { rounds: { type: "int", default: 4, min: 1, max: 48 }, cores: { type: "int_list", default: "all" } }, destructive: false },
  {
    id: "probe", name: "Core probe", kind: "builtin", group: "quick", destructive: false,
    params: {
      seconds_per_core: { type: "int", default: 15, min: 8, max: 60 }, cores: { type: "int_list", default: "all" },
      ...(NO_LOAD_OPTIONS ? {} : { load: { type: "choice", options: ["spin", "heavy", "low"], default: "spin" }, low_cap_pct: { type: "int", default: 50, min: 20, max: 90 } }),
    },
  },
];
const soakSummaryFx = fx("soak_summary.json");
const soakName = (id) => soakDefs.find((d) => d.id === id)?.name ?? id;
if (!NO_SOAK_HISTORY) {
  // the good night: 03:07-09:00, six cycles, one corrected WHEA on core 3, the PC would have slept at 09:00
  ledger.push({
    id: "run-soak-20261201-0307", kind: "run", ts: "2026-12-01T03:07:11+07:00", profile: "C10",
    data: { bench: soakName("soak_light"), test: "soak_light", result: "fail", run_id: "soak-20261201-0307", started: "2026-12-01T03:07:11+07:00", ended: "2026-12-01T09:00:12+07:00", note: soakSummaryFx.text, summary: soakSummaryFx },
  });
  // a night a freeze cut short: the row the helper writes at its next start
  ledger.push({
    id: "run-soak-20261130-2305", kind: "run", ts: "2026-11-30T23:05:40+07:00", profile: "C9",
    data: {
      bench: soakName("soak_idle"), test: "soak_idle", result: "fail", run_id: "soak-20261130-2305", started: "2026-11-30T23:05:40+07:00", ended: null, interrupted: true,
      reason: "unclean_shutdown", recovered_at: "2026-12-01T02:31:05+07:00", last_crumb_at: "2026-12-01T01:48:12+07:00", unclean_shutdown_at: "2026-12-01T02:29:40+07:00",
      note: "interrupted at cycle 3 idle sec 1431: cut short after about 2.7 of 6.0 h, 3 cycles, no WHEA, 1 unclean shutdown, peak Tctl 58.5 C",
      summary: {
        kind: "soak_idle", outcome: "interrupted", planned_hours: 6.0, ran_hours: 2.7, cycles: 3, cycles_complete: 2, whea: { total: 0, by_core: {} }, unclean_shutdowns: 1,
        tctl_peak_c: 58.5, ccd_peak_c: {}, dimm_peak_c: {}, keep_awake: "not_available: the run was cut short", interrupted: true,
        text: "cut short after about 2.7 of 6.0 h, 3 cycles, no WHEA, 1 unclean shutdown, peak Tctl 58.5 C",
      },
    },
  });
}
// the profile rows: C9 is in the fixture; C10 is the owner's CO of 2026-12-01 and C11 the planned one (every core two steps deeper)
ledger.push({ id: "C10", kind: "profile", ts: "2026-12-01T10:00:00+07:00", profile: "C10", data: { parent: "C9", co: CO_C10, status: "entered" } });
if (PROFILE === "C11") ledger.push({ id: "C11", kind: "profile", ts: "2026-12-02T08:00:00+07:00", profile: "C11", data: { parent: "C10", co: CO_C11, status: "entered" } });
// the frozen core's history: the fixture's WHEA of 29 Nov plus eleven more in the ledger make the twelve of the real data (made-up times)
for (let i = 0; i < 11; i++) {
  const ts = new Date(Date.UTC(2026, 10, 28, 20, 10 + i * 17)).toISOString();
  ledger.push({ id: "mock-whea-hist-" + i, kind: "event", ts, profile: i < 6 ? "C3" : "C8", data: { kind: "whea_corrected", core: 1, ts, title: "Corrected machine check (WHEA 47)", profile: i < 6 ? "C3" : "C8" } });
}
if (!NO_PROBE) {
  ledger.push({ id: "c9-probe-20261201-1220", kind: "run", ts: "2026-12-01T12:20:00+07:00", profile: "C9", data: { bench: "Core probe", result: "pass", note: "15 s per core, 16 cores", probe: probeData("C9") } });
  ledger.push({ id: "c10-probe-20261201-1441", kind: "run", ts: "2026-12-01T14:41:00+07:00", profile: "C10", data: { bench: "Core probe", result: "pass", note: "15 s per core, 16 cores", probe: probeData("C10") } });
  if (PROFILE === "C11") {
    // earlier probes of the same profile under the other loads (the app lets you switch between the load kinds and never mixes them)
    ledger.push({ id: "c11-heavy-20261202-0830", kind: "run", ts: "2026-12-02T08:30:00+07:00", profile: "C11", data: { bench: "Core probe", result: "pass", note: "15 s per core, heavy load", probe: probeData("C11", "heavy") } });
    ledger.push({ id: "c11-low-20261202-0840", kind: "run", ts: "2026-12-02T08:40:00+07:00", profile: "C11", data: { bench: "Core probe", result: "pass", note: "15 s per core, low load", probe: probeData("C11", "low") } });
  }
  if (PROFILE === "C11") ledger.push({ id: "c11-probe-20261202-0900", kind: "run", ts: "2026-12-02T09:00:00+07:00", profile: "C11", data: { bench: "Core probe", result: "pass", note: "15 s per core, 16 cores", probe: probeData("C11") } });
}

// ---------- memory tuning (the Memory and Ledger tabs, Preview) ----------
// M0 and the kit as `benchd import-ledger` writes them from the web tool's export (the reference kit, kit max 1.35 V signed off by its user)
const M0V = { vsoc: 1.19, vddio: 1.26, misc: 1.1, vdd: 1.26, vddq: 1.26, vpp: 1.82 };
const M0T = { cl: 40, trcd: 40, trp: 40, tras: 80, trc: 135, trfc: 824, trefi: 32768 };
ledger.push({ id: "M0", kind: "profile", ts: "2026-11-30T13:42:00+07:00", profile: "M0", data: { domain: "memory", rate: 5600, div: 1, fclk: 2000, t: M0T, v: M0V, temp: 38.5, kinds: [], public: { when_ts: "2026-11-30T13:42:00+07:00" } } });
ledger.push({ id: "M0-ev1", kind: "event", ts: "2026-11-30T13:42:00+07:00", profile: "M0", data: { domain: "memory", boot: "M0", t: "note", text: "Baseline before any memory tuning: the kit's own 5600 profile with tREFI raised to 32768." } });
ledger.push({
  id: "mem-kit", kind: "event", ts: "2026-11-30T13:42:00+07:00", profile: null,
  data: { domain: "memory", t: "kit", kit: { part: "KF556C40-32", sticks: 2, gb: 32, die: "", dieTag: "guessed", rank: "dual", prate: 5600, pvolt: 1.25, pmax: 1.35, pt: { cl: 40, trcd: 40, trp: 40, tras: 80 } }, plan: { skip: {} }, ack: {}, known: null },
});
if (MEM_LEDGER.startsWith("m1")) {
  const ts = "2026-12-01T19:10:00+07:00";
  ledger.push({
    id: "M1", kind: "profile", ts, profile: "M1",
    data: { domain: "memory", rate: 5600, div: 1, fclk: 2000, t: M0T, v: { ...M0V, vdd: 1.36, vddq: 1.35 }, temp: 39.4, kinds: ["voltage"], plan: { next: "volt", set: { v: { vdd: 1.35, vddq: 1.35 } } }, mismatch: [], read: { source: "hwinfo", at: ts, hand: ["t.trefi"] }, public: { when_ts: ts } },
  });
  if (MEM_LEDGER === "m1-pass") {
    ledger.push({ id: "mt-20261201-2052", kind: "run", ts: "2026-12-01T20:52:00+07:00", profile: "M1", data: { domain: "memory", bench: "Memory test", test: "memtest_manual", tool: "TestMem5 anta777 Extreme", result: "pass", errors: 0, test_no: null, minutes: 96, cycles: 3, dimm_peak_c: { A2: 46.5, B2: 47.8 }, dimm_warn: false, cpu_profile: "C10", started: "2026-12-01T19:16:00+07:00", ended: "2026-12-01T20:52:00+07:00" } });
    ledger.push({ id: "M1-ev-pass", kind: "event", ts: "2026-12-01T20:52:00+07:00", profile: "M1", data: { domain: "memory", boot: "M1", t: "pass", text: "TestMem5 anta777 Extreme: passed in 96 min, DIMM peak 47.8 °C" } });
  }
}
// the tagging fixes in the Ledger tab: a probe on a planned profile retagged by a correction row, and a failed probe that kept its data,
// with the live CO differing from the profile row and a WHEA event inside its window (made-up times)
ledger.push({ id: "C10b", kind: "profile", ts: "2026-12-01T15:00:00+07:00", profile: "C10b", data: { parent: "C10", co: CO_C11, status: "planned" } });
ledger.push({ id: "run-mock-20261201-154930-1", kind: "run", ts: "2026-12-01T15:52:10+07:00", profile: "C10b", data: { bench: "Core probe", test: "probe", result: "pass", note: "finished, no freeze", started: "2026-12-01T15:49:30+07:00", ended: "2026-12-01T15:52:10+07:00" } });
ledger.push({ id: "fix-retag-1", kind: "event", ts: "2026-12-01T16:05:00+07:00", profile: "C10", data: { correction: "retag", target: "run-mock-20261201-154930-1", from: "C10b", to: "C10", reason: "C10b was only planned; the PC ran C10" } });
ledger.push({
  id: "run-mock-20261201-180019-3", kind: "run", ts: "2026-12-01T18:04:40+07:00", profile: "C10",
  data: {
    bench: "Core probe", test: "probe", result: "fail", note: "finished with 1 WHEA event(s)", started: "2026-12-01T18:00:19+07:00", ended: "2026-12-01T18:04:40+07:00",
    probe: { ...probeData("C10"), result: "fail" },
    co_check: { status: "differs", profile_row: "C10", compared: 16, diffs: [{ core: 6, profile: -25, live: -27 }] },
  },
});
ledger.push({ id: "mock-whea-run3", kind: "event", ts: "2026-12-01T18:02:55+07:00", profile: "C10", data: { kind: "whea_corrected", level: "warn", core: 6, ts: "2026-12-01T18:02:55+07:00", title: "Corrected machine check (WHEA 47)" } });
let appended = 0;

// ---------- per-process GPU memory (gpu.memory) ----------
// The process names are made up: screenshots of the mock may be public. What Windows counts as held by applications is about 0.5 GB
// below the driver's "total - free" (gpu.<i>.vram.used), which is the gap the real PC shows.

const MIB = 1024 ** 2;
const DGPU_SHARES = [["game.exe", 4120, 0.56], ["browser.exe", 5532, 0.21], ["compositor.exe", 1104, 0.12], ["editor.exe", 7720, 0.08], ["chat.exe", 3380, 0.03]];
const IGPU_SHARES = [["compositor.exe", 1104, 0.62], ["browser.exe", 5532, 0.28], ["tray.exe", 2210, 0.02]];
function gpuMemory() {
  // the sensors of the tick the clients last saw (sim() would move the simulated clock on and show another moment's VRAM)
  const snap = { ts: new Date(T0 + tick * STEP).toISOString(), readings: readings(tick) };
  const val = (id) => snap.readings.find((r) => r.id === id)?.value ?? 0;
  const adapter = (gpu, luid, name, driverUsed, kernelTotal, gap, count, shares) => {
    const held = Math.max(0, driverUsed - gap);
    const processes = shares
      .map(([n, pid, share]) => ({ pid, name: n, dedicated: Math.round(held * share) }))
      .filter((p) => p.dedicated >= 16 * MIB)
      .sort((a, b) => b.dedicated - a.dedicated);
    return { gpu, luid, name, dedicated_total: kernelTotal, dedicated_used: Math.round(held), processes, process_count: count };
  };
  return {
    ts: snap.ts,
    adapters: [
      adapter(0, "0x00000000_0x0000F3A1", GPU, val("gpu.0.vram.used"), 16 * GIB - 4 * MIB, 0.5 * GIB, 14, DGPU_SHARES),
      adapter(1, "0x00000000_0x0000F3B7", IGPU, val("gpu.1.vram.used"), 0.5 * GIB, 0.03 * GIB, 6, IGPU_SHARES),
    ],
    note: "Shared memory counts under each process.",
  };
}

// ---------- methods ----------

const handlers = {
  "system.info": () => fx("system_info.json"),
  "sensors.snapshot": () => sim(),
  "sensors.stats": () => ({
    since: statsSince,
    stats: Object.fromEntries([...stats].map(([id, a]) => [id, { min: a.min, avg: round(a.sum / a.n, 3), max: a.max, n: a.n }])),
  }),
  "sensors.reset_stats": () => {
    stats.clear();
    statsSince = new Date().toISOString();
    return { since: statsSince };
  },
  "tune.live": () => ({ ...fx("live_tune.json"), co: COs[PROFILE] ?? fx("live_tune.json").co }),
  "tune.bios": () => ({ ...fx("bios_tune.json"), co: COs[PROFILE] ?? fx("bios_tune.json").co }),
  "events.list": (p) => {
    const [whea, kp41] = eventsFx;
    const cur = [whea];
    const prev = [kp41];
    return { events: p?.boot === "current" ? cur : p?.boot === "previous" ? prev : [...prev, ...cur] };
  },
  "bench.tests": () => ({
    builtin: [...quickDefs, ...soakDefs],
    recipes: [fx("recipe_corecycler.json")],
  }),
  "status.get": (p) => {
    if (p?.refresh) statusName = readScenario();
    return { components: statusList() };
  },
  "gpu.memory": () => gpuMemory(),
  "ledger.query": (p) => ({ rows: ledger.filter((r) => !p?.kind || r.kind === p.kind).slice(0, p?.limit ?? 50) }),
  "ledger.append": (p) => {
    const row = { ...p.row, id: p.row?.id || `${p.row?.kind ?? "row"}-mock-${++appended}` };
    ledger.push(row);
    return { id: row.id };
  },
};

// an older helper has no gpu.memory (-32601): the GPU panel then shows used / total / free and no process list
if (process.env.MOCK_NO_GPU_MEMORY === "1") delete handlers["gpu.memory"];

// ---------- a soak started from the app: an accelerated night ----------

const soakRuns = new Map();

function nightSeconds(params) {
  const now = new Date();
  if (params.until) {
    const [h, m] = String(params.until).split(":").map(Number);
    const end = new Date(now.getFullYear(), now.getMonth(), now.getDate(), h, m, 0, 0);
    if (end <= now) end.setDate(end.getDate() + 1);
    return Math.round((end - now) / 1000);
  }
  return Math.round((params.hours ?? 6) * 3600);
}

function startSoak(params) {
  const run_id = "mock-soak-" + Date.now();
  const total = nightSeconds(params.params ?? {});
  const run = {
    run_id, test: params.test, profile: params.profile ?? "C10", total, elapsed: 0, started: new Date().toISOString(),
    ends: new Date(Date.now() + total * 1000), idle_min: params.params?.idle_min ?? 40, timer: null,
  };
  soakRuns.set(run_id, run);
  return run;
}

function soakLive(run) {
  const cycleLen = (run.idle_min + 20) * 60;
  const cycle = Math.floor(run.elapsed / cycleLen) + 1;
  const into = run.elapsed % cycleLen;
  const work = run.test === "soak_idle" ? "idle-transition" : run.test === "soak_heavy" ? "heavy" : "catch";
  const order = [8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7];
  let phase, detail;
  if (run.test === "soak_heavy") {
    phase = "heavy";
    detail = `Core ${order[Math.floor(into / 70) % 16]} iteration ${Math.floor(into / 1200) + 1}`;
  } else if (into < 1200) {
    phase = work;
    detail = `round ${Math.floor(into / 600) + 1} core ${order[Math.floor(into / 38) % 16]} ${["full", "burst", "tick", "rest"][Math.floor(into / 8) % 4]} sec ${(into % 8) + 1}`;
  } else {
    phase = "idle";
    detail = `idle sec ${into - 1200}`;
  }
  return { kind: run.test, cycle, phase, detail, elapsed_s: run.elapsed, remaining_s: run.total - run.elapsed, ends_at: run.ends.toISOString(), cycles_done: cycle - 1, whea: 0 };
}

function soakSummary(run, stopped) {
  const hours = Math.round((run.elapsed / 3600) * 10) / 10;
  const cycles = Math.max(1, Math.ceil(run.elapsed / ((run.idle_min + 20) * 60)));
  const planned = (run.total / 3600).toFixed(1);
  const text = stopped ? `stopped after ${hours.toFixed(1)} of ${planned} h, ${cycles} cycles, no WHEA, peak Tctl 63.4 C` : `${hours.toFixed(1)} h, ${cycles} cycles, no WHEA, peak Tctl 63.4 C`;
  return {
    ...soakSummaryFx, kind: run.test, outcome: stopped ? "stopped" : "finished", planned_hours: Math.round((run.total / 3600) * 100) / 100, ran_hours: hours,
    cycles, cycles_complete: stopped ? cycles - 1 : cycles, whea: { total: 0, by_core: {} }, text,
  };
}

function stepSoak(run, send) {
  const pct = (run.elapsed / run.total) * 100;
  if (SOAK_HOLD === null || pct < SOAK_HOLD) run.elapsed = Math.min(run.total, run.elapsed + SOAK_SPEED);
  if (run.elapsed >= run.total) return finishSoak(run, send, false);
  const live = soakLive(run);
  send({
    jsonrpc: "2.0", method: "bench.progress",
    params: { run_id: run.run_id, test: run.test, state: "running", pct: Math.round((run.elapsed / run.total) * 1000) / 10, crumb: `cycle ${live.cycle} ${live.detail}`, started: run.started, ended: null, result: { live } },
  });
}

function finishSoak(run, send, stopped) {
  clearInterval(run.timer);
  soakRuns.delete(run.run_id);
  const summary = soakSummary(run, stopped);
  ledger.push({ id: run.run_id, kind: "run", ts: new Date().toISOString(), profile: run.profile, data: { bench: soakName(run.test), test: run.test, result: stopped ? "stopped" : "pass", note: summary.text, summary } });
  send({
    jsonrpc: "2.0", method: "bench.progress",
    params: {
      run_id: run.run_id, test: run.test, state: stopped ? "stopped" : "passed", pct: stopped ? Math.round((run.elapsed / run.total) * 1000) / 10 : 100,
      crumb: summary.text, started: run.started, ended: new Date().toISOString(), result: { summary: summary.text, soak: summary },
    },
  });
}

// ---------- faults (MOCK_FAULTS=1): WHEA events stamped with the simulated clock, pushed when the sensors reach them ----------

const eventSubs = new Set();
const FAULT_TICKS = [
  // [tick, core]: the simulated load is heavy about ticks 30-90 of each 240, idle about 120-240
  [75, 6],
  [175, 1],
];
const faultsSent = new Set();
function pushFaults(ts) {
  if (!FAULTS) return;
  for (const [t, core] of FAULT_TICKS) {
    if (tick < t || faultsSent.has(t)) continue;
    faultsSent.add(t);
    const e = {
      id: "mock-whea-" + t, ts, level: "warn", kind: "whea_corrected", title: "Corrected machine check (WHEA 47)", core, cpu: core * 2, bank: 0, bank_name: "LS (load/store)",
      status: "0x9C204000000D0175", detail: "Logged by the mock at tick " + t + " (made-up event for the fault band).", profile: PROFILE, source: "System/WHEA-Logger",
    };
    for (const send of eventSubs) send({ jsonrpc: "2.0", method: "events.new", params: e });
  }
}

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
          sub = setInterval(() => {
            const snap = sim();
            send({ jsonrpc: "2.0", method: "sensors.update", params: snap });
            pushFaults(snap.ts);
          }, INTERVAL || (params?.interval_ms ?? 1000));
          send({ jsonrpc: "2.0", id, result: { v: 1, ok: true } });
        } else if (method === "events.subscribe") {
          eventSubs.add(send);
          send({ jsonrpc: "2.0", id, result: { v: 1, ok: true } });
        } else if (method === "status.subscribe") {
          statusSubs.add(send);
          send({ jsonrpc: "2.0", id, result: { v: 1, ok: true } });
        } else if (method === "bench.stop") {
          const run = soakRuns.get(params?.run_id);
          if (!run) send({ jsonrpc: "2.0", id, error: { code: -32006, message: "NotFound: no such running run", data: { v: 1 } } });
          else {
            send({ jsonrpc: "2.0", id, result: { v: 1, ok: true } });
            finishSoak(run, send, true);
          }
        } else if (method === "bench.run" && /^soak_/.test(params?.test ?? "")) {
          const run = startSoak(params);
          send({ jsonrpc: "2.0", id, result: { v: 1, run_id: run.run_id } });
          run.timer = setInterval(() => stepSoak(run, send), 1000);
          stepSoak(run, send);
        } else if (method === "bench.run") {
          const run_id = "mock-run-" + Date.now();
          send({ jsonrpc: "2.0", id, result: { v: 1, run_id } });
          let pct = 0;
          const started = new Date().toISOString();
          const t = setInterval(() => {
            pct += 20;
            const done = pct >= 100;
            if (done && params.test === "probe") {
              ledger.push({ id: run_id, kind: "run", ts: new Date().toISOString(), profile: params.profile ?? "C9", data: { bench: "Core probe", result: "pass", note: "mock probe", probe: probeData(params.profile ?? "C9", params.params?.load ?? "spin") } });
            }
            send({ jsonrpc: "2.0", method: "bench.progress", params: { run_id, test: params.test, state: done ? "passed" : "running", pct, crumb: params.test === "probe" ? `core ${(pct / 20) * 3}, 2 threads` : `mock step ${pct / 20}`, started, ended: done ? new Date().toISOString() : null, result: null } });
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
      statusSubs.delete(send);
      eventSubs.delete(send);
      console.log("client gone");
    });
    sock.on("error", () => {});
  })
  .listen(path, () => console.log("mock benchd listening on", path));
