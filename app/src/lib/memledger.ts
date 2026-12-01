// The memory ledger in the app: the web tool's `state.mem` rebuilt from ledger rows (docs/CONTRACTS.md "Memory boots"), the live boot read
// from the sensors, the planned boot, the read-back check, and the rows the Memory tab appends. Pure, so it is tested (memledger.test.ts).

import { isMemory, memoryTimeline, profileName } from "./ledgerview";
import { MemRules, MEM_BAD, MEM_GOOD, MT, type Boot, type Kit, type MemState, type PlanResult, type StepSet } from "./memrules";
import type { Index } from "./sensors";
import type { LedgerRow, StatsResult } from "./types";
import { epoch } from "./format";

const num = (x: unknown): number | null => (typeof x === "number" && Number.isFinite(x) ? x : null);
const obj = (x: unknown): Record<string, unknown> => (x && typeof x === "object" && !Array.isArray(x) ? (x as Record<string, unknown>) : {});
const numMap = (x: unknown): Record<string, number> => {
  const o: Record<string, number> = {};
  for (const [k, v] of Object.entries(obj(x))) {
    const n = num(v);
    if (n !== null) o[k] = n;
  }
  return o;
};
const r2 = (x: number): number => Math.round(x * 100) / 100;

export interface MemLedger {
  state: MemState;
  /** The newest kit row (null when the ledger has none: the kit was never imported or entered). */
  kitRow: LedgerRow | null;
  /** Memory boot rows, oldest first. */
  bootRows: LedgerRow[];
  /** Memory test results (kind run, domain memory), newest first. */
  results: LedgerRow[];
}

/** The web tool's `state.mem`, from the ledger: kit (newest kit row), boots (the memory timeline, each with its events), cur = the last boot. */
export function memFromRows(rows: LedgerRow[]): MemLedger {
  const mem = rows.filter(isMemory);
  const byTs = (a: LedgerRow, b: LedgerRow) => epoch(a.ts) - epoch(b.ts);
  const events = mem.filter((r) => r.kind === "event").sort(byTs);
  const kitRow = [...events].reverse().find((r) => r.data.t === "kit") ?? null;
  const kd = obj(kitRow?.data);
  const kitRaw = obj(kd.kit);
  const kit: Kit = {
    part: typeof kitRaw.part === "string" ? kitRaw.part : "",
    sticks: num(kitRaw.sticks),
    gb: num(kitRaw.gb),
    die: typeof kitRaw.die === "string" ? kitRaw.die : "",
    dieTag: typeof kitRaw.dieTag === "string" ? kitRaw.dieTag : "",
    rank: typeof kitRaw.rank === "string" ? kitRaw.rank : "",
    prate: num(kitRaw.prate),
    pvolt: num(kitRaw.pvolt),
    pmax: num(kitRaw.pmax),
    pt: numMap(kitRaw.pt),
  };
  // risk acceptances: the kit row's `ack` (imported from the web tool), then every ack event (the newest per rail wins)
  const ack: NonNullable<MemState["ack"]> = {};
  for (const [k, v] of Object.entries(obj(kd.ack))) {
    const a = num(obj(v).v);
    if (a !== null) ack[k] = { v: a };
  }
  for (const e of events) if (e.data.t === "ack" && typeof e.data.rail === "string" && num(e.data.v) !== null) ack[e.data.rail] = { v: num(e.data.v)!, at: e.ts };
  const skipRow = [...events].reverse().find((r) => r.data.t === "plan" || r.data.t === "kit");
  const skip: Record<string, boolean> = {};
  for (const [k, v] of Object.entries(obj(obj(skipRow?.data.plan).skip))) if (v === true) skip[k] = true;
  const knownRow = [...events].reverse().find((r) => r.data.t === "promote");
  const known = typeof knownRow?.data.boot === "string" ? knownRow.data.boot : typeof kd.known === "string" ? kd.known : null;

  const tl = memoryTimeline(rows);
  const bootRows = tl.map((e) => e.row);
  const boots: Boot[] = tl.map((e) => {
    const d = e.row.data;
    return {
      id: e.name,
      rate: num(d.rate),
      div: num(d.div) ?? 1,
      fclk: num(d.fclk),
      t: numMap(d.t),
      v: numMap(d.v),
      temp: num(d.temp),
      kinds: Array.isArray(d.kinds) ? (d.kinds as string[]) : [],
      when: e.row.ts,
      ev: events.filter((x) => x.data.boot === e.name && typeof x.data.t === "string" && x.data.t !== "kit").map((x) => ({ t: String(x.data.t), text: typeof x.data.text === "string" ? x.data.text : "" })),
    };
  });
  const last = boots[boots.length - 1];
  const cur: Boot = last ? { rate: last.rate, div: last.div, fclk: last.fclk, t: { ...last.t }, v: { ...last.v }, temp: last.temp } : { t: {}, v: {} };
  const results = mem.filter((r) => r.kind === "run").sort((a, b) => byTs(b, a));
  return { state: { kit, cur, boots, plan: { skip }, known, ack }, kitRow, bootRows, results };
}

export const verdictOf = (b: Boot | undefined): "failed" | "clean" | "testing" => MemRules.verdict(b?.ev, MEM_BAD, MEM_GOOD);

/** Name of the next memory boot: M(max+1), M0 when there is none. */
export function nextBootId(boots: Boot[]): string {
  const nums = boots.map((b) => /^M(\d+)$/.exec(b.id ?? "")).filter((x): x is RegExpExecArray => !!x).map((x) => Number(x[1]));
  return "M" + (nums.length ? Math.max(...nums) + 1 : 0);
}

// ---------- the live boot, from the sensors ----------

export interface LiveRead {
  boot: Boot;
  /** Fields read from the sensors (`rate`, `t.cl`, `v.vdd`...). */
  read: string[];
  /** Extra readings for the panel: command rate, UCLK, bandwidth, PMIC flags. */
  cr: number | null;
  uclk: number | null;
  mclk: number | null;
  pmic: { slot: string; flag: "pmic_hot" | "pmic_ov" | "pmic_uv" }[];
}

const TIMING_KEYS = ["cl", "trcd", "trp", "tras", "trc", "trfc"] as const;

/** The boot as the sensors show it (HWiNFO via the bridge). Voltages to 2 decimals and the highest stick's DRAM rails, as the web tool's paste did. */
export function liveBoot(ix: Index): LiveRead {
  const g = (id: string): number | null => num(ix[id]?.value);
  const read: string[] = [];
  const boot: Boot = { t: {}, v: {} };
  const mclk = g("mem.mclk"),
    uclk = g("mem.uclk"),
    fclk = g("mem.fclk");
  if (mclk !== null && mclk > 0) {
    boot.rate = Math.round((mclk * 2) / 100) * 100;
    read.push("rate");
    if (uclk !== null && uclk > 0) {
      boot.div = mclk / uclk > 1.5 ? 2 : 1;
      read.push("div");
    }
  }
  if (fclk !== null && fclk > 0) {
    boot.fclk = Math.round(fclk);
    read.push("fclk");
  }
  for (const k of TIMING_KEYS) {
    const x = g(`mem.timing.${k}`);
    if (x !== null && x > 0) {
      boot.t![k] = Math.round(x);
      read.push(`t.${k}`);
    }
  }
  const slots = Object.keys(ix)
    .map((id) => /^mem\.dimm\.([A-Z]\d+)\./.exec(id)?.[1])
    .filter((x): x is string => !!x)
    .filter((x, i, a) => a.indexOf(x) === i)
    .sort();
  const maxOf = (tail: string): number | null => {
    const xs = slots.map((s) => g(`mem.dimm.${s}.${tail}`)).filter((x): x is number => x !== null);
    return xs.length ? Math.max(...xs) : null;
  };
  const rails: [string, number | null][] = [
    ["vsoc", g("cpu.vsoc")],
    ["vddio", g("cpu.vddio")],
    ["misc", g("cpu.vmisc")],
    ["vdd", maxOf("vdd")],
    ["vddq", maxOf("vddq")],
    ["vpp", maxOf("vpp")],
  ];
  for (const [k, x] of rails)
    if (x !== null) {
      boot.v![k] = r2(x);
      read.push(`v.${k}`);
    }
  const temp = maxOf("temp");
  if (temp !== null) {
    boot.temp = Math.round(temp * 10) / 10;
    read.push("temp");
  }
  const pmic: LiveRead["pmic"] = [];
  for (const s of slots) for (const f of ["pmic_hot", "pmic_ov", "pmic_uv"] as const) if (g(`mem.dimm.${s}.${f}`) === 1) pmic.push({ slot: s, flag: f });
  return { boot, read, cr: g("mem.timing.cr"), uclk, mclk, pmic };
}

// ---------- the planned boot and the read-back ----------

/** The boot the owner should enter next: the revert values, or the last boot with the next step's change applied. Null when nothing is due. */
export function plannedBoot(m: MemState, P: PlanResult): { boot: Boot; set: StepSet; step: string } | null {
  const apply = (set: StepSet, whole: boolean): Boot => {
    const c = m.cur;
    return {
      rate: set.rate ?? c.rate,
      div: set.div ?? c.div ?? 1,
      fclk: set.fclk ?? c.fclk,
      t: whole ? { ...(set.t ?? {}) } : { ...(c.t ?? {}), ...(set.t ?? {}) },
      v: whole ? { ...(set.v ?? {}) } : { ...(c.v ?? {}), ...(set.v ?? {}) },
    };
  };
  if (P.revert?.set) return { boot: apply(P.revert.set, true), set: P.revert.set, step: "revert" };
  const r = P.rows.find((x) => x.id === P.next);
  if (!r?.set) return null;
  return { boot: apply(r.set, false), set: r.set, step: r.id };
}

export interface Mismatch {
  field: string;
  label: string;
  plan: number;
  live: number;
}

const FIELD_LABEL: Record<string, string> = {
  rate: "Data rate", div: "Controller ratio", fclk: "FCLK",
  "v.vsoc": "VSOC", "v.vddio": "CPU VDDIO", "v.misc": "VDD_MISC", "v.vdd": "DRAM VDD", "v.vddq": "DRAM VDDQ", "v.vpp": "DRAM VPP",
};
export const fieldLabel = (f: string): string => FIELD_LABEL[f] ?? (f.startsWith("t.") ? MT.find((x) => x[0] === f.slice(2))?.[1] ?? f : f);

// Same tolerance as the rules' voltage comparison: a rail set to 1.25 V reads about 1.26 V on the sensor.
const VSTEP = 0.0151;

/** Every field the plan sets that the live boot read differently, like the CPU read-back. Fields the sensors do not show are not compared. */
export function mismatches(plan: Boot, live: Boot): Mismatch[] {
  const out: Mismatch[] = [];
  const cmp = (field: string, a: number | null | undefined, b: number | null | undefined, tol: number) => {
    if (a == null || b == null) return;
    if (Math.abs(a - b) > tol) out.push({ field, label: fieldLabel(field), plan: a, live: b });
  };
  cmp("rate", plan.rate, live.rate, 1);
  cmp("div", plan.div, live.div, 0);
  cmp("fclk", plan.fclk, live.fclk, 1);
  for (const [k] of MT) cmp(`t.${k}`, plan.t?.[k], live.t?.[k], 0);
  for (const k of ["vdd", "vddq", "vpp", "vsoc", "vddio", "misc"]) cmp(`v.${k}`, plan.v?.[k], live.v?.[k], VSTEP);
  return out;
}

/** The boot to record: the live reading, with every value the sensors do not show taken from `hand` (the plan, or what the owner typed). */
export function bootToRecord(live: LiveRead, hand: Boot): { boot: Boot; handFields: string[] } {
  const b: Boot = { rate: live.boot.rate ?? hand.rate, div: live.boot.div ?? hand.div ?? 1, fclk: live.boot.fclk ?? hand.fclk, t: { ...(live.boot.t ?? {}) }, v: { ...(live.boot.v ?? {}) }, temp: live.boot.temp ?? null };
  const handFields: string[] = [];
  if (live.boot.rate == null && hand.rate != null) handFields.push("rate");
  if (live.boot.fclk == null && hand.fclk != null) handFields.push("fclk");
  for (const [k, x] of Object.entries(hand.t ?? {}))
    if (b.t![k] == null && x != null) {
      b.t![k] = x;
      handFields.push(`t.${k}`);
    }
  for (const [k, x] of Object.entries(hand.v ?? {}))
    if (b.v![k] == null && x != null) {
      b.v![k] = x;
      handFields.push(`v.${k}`);
    }
  return { boot: b, handFields };
}

// ---------- rows the Memory tab appends ----------

const nowTs = (): string => {
  const d = new Date();
  const off = -d.getTimezoneOffset();
  const p = (n: number) => String(Math.trunc(Math.abs(n))).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}${off >= 0 ? "+" : "-"}${p(off / 60)}:${p(off % 60)}`;
};
export { nowTs };

/** A memory boot row (kind profile, domain memory). `failedPost`: the planned values never booted; recorded with a `post` event. */
export function bootRow(id: string, b: Boot, opts: { last: Boot | undefined; plan: { step: string; set: StepSet } | null; mismatch: Mismatch[]; source: "hwinfo" | "plan"; hand: string[]; ts?: string }): LedgerRow {
  const ts = opts.ts ?? nowTs();
  return {
    id,
    kind: "profile",
    ts,
    profile: id,
    data: {
      domain: "memory",
      rate: b.rate ?? null,
      div: b.div ?? 1,
      fclk: b.fclk ?? null,
      t: b.t ?? {},
      v: b.v ?? {},
      temp: b.temp ?? null,
      kinds: opts.last ? MemRules.changeKinds(opts.last, b) : [],
      plan: opts.plan ? { next: opts.plan.step, set: opts.plan.set } : null,
      mismatch: opts.mismatch,
      read: { source: opts.source, at: ts, hand: opts.hand },
      public: { when_ts: ts },
    },
  };
}

export function memEventRow(boot: string, t: string, text: string, extra: Record<string, unknown> = {}, ts = nowTs()): LedgerRow {
  return { id: "", kind: "event", ts, profile: boot, data: { domain: "memory", boot, t, text, ...extra } };
}

export function kitRowOf(kit: Kit, prev: LedgerRow | null, ts = nowTs()): LedgerRow {
  const pd = obj(prev?.data);
  return { id: "", kind: "event", ts, profile: null, data: { domain: "memory", t: "kit", kit, plan: pd.plan ?? { skip: {} }, ack: pd.ack ?? {}, known: pd.known ?? null } };
}

export interface TestResult {
  result: "pass" | "fail";
  errors: number | null;
  testNo: number | null;
  minutes: number | null;
  cycles: number | null;
  tool: string;
  test: string;
  peak: Record<string, number>;
  started: string;
  ended: string;
  cpuProfile: string | null;
  sourceRun?: string | null;
}

/** The DIMM temperature peaks over a test window, from `sensors.stats` (reset at the start of the window). Slot -> max °C. */
export function dimmPeaks(stats: StatsResult | null): Record<string, number> {
  const out: Record<string, number> = {};
  for (const [id, st] of Object.entries(stats?.stats ?? {})) {
    const m = /^mem\.dimm\.([A-Z]\d+)\.temp$/.exec(id);
    if (m && Number.isFinite(st.max)) out[m[1]] = Math.round(st.max * 10) / 10;
  }
  return out;
}

export const peakOf = (p: Record<string, number>): number | null => {
  const xs = Object.values(p);
  return xs.length ? Math.max(...xs) : null;
};

/** The memory test result row (kind run, tagged with the memory boot) and the boot event that carries the verdict (`pass` / `memerr`). */
export function resultRows(boot: string, r: TestResult, warn: number): LedgerRow[] {
  const peak = peakOf(r.peak);
  const run: LedgerRow = {
    id: "",
    kind: "run",
    ts: r.ended,
    profile: boot,
    data: {
      domain: "memory",
      bench: "Memory test",
      test: r.test,
      tool: r.tool,
      result: r.result,
      errors: r.errors,
      test_no: r.testNo,
      minutes: r.minutes,
      cycles: r.cycles,
      dimm_peak_c: r.peak,
      dimm_warn: peak !== null && peak >= warn,
      cpu_profile: r.cpuProfile,
      started: r.started,
      ended: r.ended,
      ...(r.sourceRun ? { source_run: r.sourceRun } : {}),
    },
  };
  const text =
    r.result === "pass"
      ? `${r.tool}: passed${r.minutes != null ? ` in ${r.minutes} min` : ""}${peak !== null ? `, DIMM peak ${peak} °C` : ""}`
      : `${r.tool}: ${r.errors ?? "?"} error(s)${r.testNo != null ? ` (test ${r.testNo})` : ""}${peak !== null ? `, DIMM peak ${peak} °C` : ""}`;
  return [run, memEventRow(boot, r.result === "pass" ? "pass" : "memerr", text, {}, r.ended)];
}

/** An approved recipe that runs TestMem5 (id, tool or exe naming testmem5 / tm5), if one is configured. */
export function testMem5Recipe<T extends { id: string; tool: string; launch?: { exe?: string }; approved_by?: string | null }>(recipes: T[]): T | null {
  const re = /testmem5|(^|[^a-z0-9])tm5([^a-z0-9]|$)/i;
  return recipes.find((r) => !!r.approved_by && (re.test(r.id) || re.test(r.tool) || re.test(r.launch?.exe ?? ""))) ?? null;
}

export { profileName };
