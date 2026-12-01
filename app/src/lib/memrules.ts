// The memory method, ported from the web tool: the block between the `mem-rules` markers
// (MemRules), the `mem-plan` block (MEM_PLAN), MEM_SIBLINGS / planCfg, and the data tables the Memory tab of the web tool uses
// (MEM_SRC, MEM_RAILS, MEM_DRAM, MEM_TEMP, MEM_TEXT, MT, MEM_EV, railLimit, planSay, stepLines, memLine). The logic and the numbers are
// the web tool's, unchanged: one lever per boot, walk until an error, revert, freeze. Nothing here is invented; where the web tool says a
// value is its own margin or unsourced, the text says so too. Rule tests: memrules.test.ts (the web tool's 13, ported, plus the M1 path).
/* eslint-disable @typescript-eslint/no-explicit-any */

// ====================================================================================================
// MemRules (mem-rules block, verbatim logic)
// ====================================================================================================

export interface Boot {
  id?: string;
  rate?: number | null;
  div?: number | null;
  fclk?: number | null;
  t?: Record<string, number | null | undefined>;
  v?: Record<string, number | null | undefined>;
  temp?: number | null;
  ev?: { t: string; text?: string }[];
  kinds?: string[];
  when?: string;
}

export interface Kit {
  part?: string;
  sticks?: number | null;
  gb?: number | null;
  die?: string;
  dieTag?: string;
  rank?: string;
  prate?: number | null;
  pvolt?: number | null;
  pmax?: number | null;
  pt?: Record<string, number | null | undefined>;
}

export interface MemState {
  kit: Kit;
  cur: Boot;
  boots: Boot[];
  plan?: { skip?: Record<string, boolean> };
  known?: string | null;
  ack?: Record<string, { v: number; at?: number | string }>;
}

export interface Move {
  dim: string;
  dir: number;
}
export interface Failure {
  id: string | undefined;
  boot: Boot;
  moves: Move[];
}

export const MemRules = (() => {
  const EPS = 1e-9;
  const ORDER = ["frequency", "primaries", "refresh", "subtimings", "voltage"];
  const GROUP: Record<string, string> = { cl: "primaries", trcd: "primaries", trp: "primaries", tras: "primaries", trc: "primaries", trfc: "refresh", trefi: "refresh" };
  // DDR5 moves two bits per clock, so one clock lasts 2000 / data rate (MT/s) nanoseconds.
  const toNs = (clocks: number, rate: number): number => (clocks * 2000) / rate;
  function ladder(rate: number, div?: number | null, fclk?: number | null) {
    const mclk = rate / 2,
      d = div || 1;
    return { mclk, uclk: mclk / d, fclk: fclk || null, oneToOne: d === 1, fclkPerMclk: fclk ? fclk / mclk : null };
  }
  function refresh(trfc: any, trefi: any, rate: any) {
    if (!(trfc > 0 && trefi > 0 && rate > 0)) return null;
    return { share: trfc / trefi, trfcNs: toNs(trfc, rate), trefiUs: toNs(trefi, rate) / 1000 };
  }
  const same = (a: any, b: any) => (a == null && b == null) || (a != null && b != null && Math.abs(a - b) < 1e-6);
  // Rail readings move by about 0.01 V between boots, so only a real step counts as a voltage change.
  const VSTEP = 0.0151;
  const voltSame = (a: any, b: any) => (a == null && b == null) || (a != null && b != null && Math.abs(a - b) < VSTEP);
  const keys = (a: any, b: any): string[] => Array.from(new Set(Object.keys(a || {}).concat(Object.keys(b || {}))));
  // Timings that are set by time, so they are carried over in ns when the data rate moves.
  const TIMED = ["cl", "trcd", "trp", "tras", "trc", "trfc", "trefi"];
  // Carry a timing to another data rate so that it lasts the same time. It rounds to the safe side:
  // up for ordinary timings, down for tREFI, where longer is the risky direction. CL stays even.
  function carry(key: string, clocks: any, from: any, to: any): any {
    if (clocks == null || !(from > 0) || !(to > 0) || from === to) return clocks;
    const x = (clocks * to) / from;
    if (key === "trefi") return Math.min(65535, Math.floor(x + 1e-6));
    const c = Math.ceil(x - 1e-6);
    return key === "cl" && c % 2 ? c + 1 : c;
  }
  function carryAll(t: any, from: any, to: any): Record<string, number> {
    const o: Record<string, number> = {};
    for (const k of TIMED) if (t && t[k] != null) o[k] = carry(k, t[k], from, to);
    return o;
  }
  const carriedOver = (key: string, x: any, y: any, ra: any, rb: any) => x != null && y != null && (y === carry(key, x, ra, rb) || x === carry(key, y, rb, ra));
  const rateMoved = (a: any, b: any) => a.rate > 0 && b.rate > 0 && !same(a.rate, b.rate);
  // Which kinds of setting differ between two boots. More than one kind means a failure can't name its cause.
  // When the data rate moved, a timing carried over in time counts as unchanged, and one kept at the same clocks does not.
  function changeKinds(a: any, b: any): string[] {
    const k = new Set<string>(),
      moved = rateMoved(a, b);
    for (const f of ["rate", "div", "fclk"]) if (!same(a[f], b[f])) k.add("frequency");
    for (const f of keys(a.t, b.t)) {
      const x = (a.t || {})[f],
        y = (b.t || {})[f];
      const kept = moved && TIMED.includes(f) && x != null && y != null ? carriedOver(f, x, y, a.rate, b.rate) : same(x, y);
      if (!kept) k.add(GROUP[f] || "subtimings");
    }
    for (const f of keys(a.v, b.v)) if (!voltSame((a.v || {})[f], (b.v || {})[f])) k.add("voltage");
    return ORDER.filter((x) => k.has(x));
  }
  // What a boot moved against the one before it, and which way. Timings set by time are compared as time.
  function moves(p: any, b: any): Move[] {
    const out: Move[] = [],
      moved = rateMoved(p, b);
    if (moved) out.push({ dim: "rate", dir: Math.sign(b.rate - p.rate) });
    if (p.fclk != null && b.fclk != null && !same(p.fclk, b.fclk)) out.push({ dim: "fclk", dir: Math.sign(b.fclk - p.fclk) });
    for (const f of keys(p.t, b.t)) {
      const x = (p.t || {})[f],
        y = (b.t || {})[f];
      if (x == null || y == null) continue;
      if (moved && TIMED.includes(f)) {
        if (!carriedOver(f, x, y, p.rate, b.rate)) out.push({ dim: "t." + f, dir: Math.sign(toNs(y, b.rate) - toNs(x, p.rate)) || -1 });
      } else if (!same(x, y)) out.push({ dim: "t." + f, dir: Math.sign(y - x) });
    }
    for (const f of keys(p.v, b.v)) {
      const x = (p.v || {})[f],
        y = (b.v || {})[f];
      if (x != null && y != null && !voltSame(x, y)) out.push({ dim: "v." + f, dir: Math.sign(y - x) });
    }
    return out;
  }
  const isBad = (b: any, bad: string[]) => (b.ev || []).some((e: any) => bad.includes(e.t));
  // Every failed boot, with what it had moved. The first boot has nothing before it, so it can't name a cause.
  function failures(boots: any[], bad: string[]): Failure[] {
    const out: Failure[] = [];
    for (let i = 1; i < (boots || []).length; i++) {
      if (!isBad(boots[i], bad)) continue;
      const mv = moves(boots[i - 1], boots[i]);
      if (mv.length) out.push({ id: boots[i].id, boot: boots[i], moves: mv });
    }
    return out;
  }
  function beyond(c: any, f: any, mv: Move): boolean {
    if (mv.dim === "rate") return (c.rate - f.rate) * mv.dir >= 0;
    if (mv.dim === "fclk") return c.fclk != null && (c.fclk - f.fclk) * mv.dir >= 0;
    const k = mv.dim.slice(2);
    if (mv.dim[0] === "t") {
      const x = (c.t || {})[k],
        y = (f.t || {})[k];
      if (x == null || y == null) return false;
      return TIMED.includes(k) ? (toNs(x, c.rate) - toNs(y, f.rate)) * mv.dir >= -1e-6 : (x - y) * mv.dir >= 0;
    }
    const x = (c.v || {})[k],
      y = (f.v || {})[k];
    return x != null && y != null && (x - y) * mv.dir > -VSTEP;
  }
  // A candidate hits a failure when it goes at least as far as a failed boot in every direction that boot moved.
  // A candidate with more DRAM voltage than the failed boot had is worth a retry, so it doesn't count.
  function hitsFailure(c: any, fails: Failure[]): Failure | null {
    for (const F of fails) {
      const f: any = F.boot;
      if (!(c.rate >= f.rate - EPS)) continue;
      const cv = (c.v || {}).vdd,
        fv = (f.v || {}).vdd;
      if (!F.moves.some((m) => m.dim === "v.vdd") && cv != null && fv != null && cv > fv + 0.02) continue;
      if (F.moves.every((m) => beyond(c, f, m))) return F;
    }
    return null;
  }
  // The test set: one row per lever, in the order to try them, with the next value for each.
  // States: open (has a next step), need (a value is missing), hold (not now), frozen (the next step failed before),
  // done, skipped, na (doesn't apply at this data rate), later (waits for the rows before it).
  function plan(m: any, cfg: any): PlanResult {
    const cur = m.cur || {},
      kit = m.kit || {},
      t = cur.t || {},
      v = cur.v || {},
      boots = m.boots || [];
    const skip = (m.plan && m.plan.skip) || {},
      tol = cfg.tol || 0,
      rate = cur.rate,
      tck = rate > 0 ? 2000 / rate : (null as any);
    const fails = failures(boots, cfg.bad),
      last = boots[boots.length - 1];
    let revert: PlanResult["revert"] = null;
    if (last && isBad(last, cfg.bad) && !changeKinds(last, cur).length) {
      const good = boots
        .slice(0, -1)
        .reverse()
        .find((b: any) => !isBad(b, cfg.bad));
      revert = { failed: last.id, to: good ? good.id : null, set: good ? { rate: good.rate, div: good.div || 1, fclk: good.fclk, t: Object.assign({}, good.t), v: Object.assign({}, good.v) } : null };
    }
    const work = kit.pmax != null ? Math.max(kit.pmax, kit.pvolt || 0) : kit.pvolt != null ? kit.pvolt : null;
    const cand = (set: any) => ({ rate: set.rate || rate, fclk: set.fclk != null ? set.fclk : cur.fclk, t: Object.assign({}, t, set.t || {}), v: Object.assign({}, v, set.v || {}) });
    const even = (n: number) => (n % 2 ? n + 1 : n);
    const rows: PlanRow[] = cfg.levers.map((L: any) => {
      const r: any = { id: L.id, lever: L, type: L.type, kind: L.kind || null, state: "open", set: null, from: {}, stop: {}, failed: null, need: null };
      if (skip[L.id]) {
        r.state = "skipped";
        return r;
      }
      const need = (what: string) => {
        r.state = "need";
        r.need = what;
        return r;
      };
      if (L.type === "volt") {
        if (work == null) return need("kitvolt");
        if (v.vdd == null) return need("vdd");
        r.to = work;
        if ([cur].concat(boots).some((s: any) => s.v && s.v.vdd != null && s.v.vdd >= work - tol)) r.state = "done";
        else {
          r.from = { vdd: v.vdd, vddq: v.vddq };
          r.set = { v: { vdd: work, vddq: work } };
        }
      } else if (L.type === "rate") {
        if (!rate) return need("rate");
        if (kit.prate && rate < kit.prate - 1) return need("profile");
        r.to = cfg.rateTop;
        if (rate >= cfg.rateTop) r.state = "done";
        else {
          const nr = Math.min(cfg.rateTop, cfg.rungs.find((x: number) => x > rate + 1) || cfg.rateTop);
          r.from = { rate };
          r.set = { rate: nr, div: 1, t: carryAll(t, rate, nr) };
          if (cfg.fclkAt && cfg.fclkAt[nr]) r.set.fclk = cfg.fclkAt[nr];
        }
      } else if (L.type === "walk") {
        if (!rate) return need("rate");
        const have = L.keys.filter((k: string) => t[k] != null);
        if (!have.length) return need("timing");
        const base = boots.length && boots[0].rate ? boots[0] : cur;
        const set: any = {};
        for (const k of have) {
          let stopNs = (L.dieStop && L.dieStop[kit.die]) || L.stopNs || null;
          if (stopNs == null && L.stopFrac && base.t && base.t[k] != null) stopNs = L.stopFrac * toNs(base.t[k], base.rate);
          let stop = stopNs == null ? 1 : Math.ceil(stopNs / tck - 1e-6);
          if (k === "cl") stop = even(stop);
          const step = L.stepNs ? Math.max(1, Math.round(L.stepNs / tck)) : L.step;
          let n = Math.max(stop, t[k] - step);
          if (k === "cl" && n % 2) n += 1;
          r.stop[k] = stop;
          if (n < t[k]) {
            set[k] = n;
            r.from[k] = t[k];
          }
        }
        if (Object.keys(set).length) r.set = { t: set };
        else r.state = "done";
      } else if (L.type === "sum") {
        // tRAS down to tCL + tRCD, and tRC down to tRAS + tRP
        if (t.cl == null || t.tras == null || t.trcd == null || t.trp == null) return need("timing");
        const tras = Math.min(t.tras, t.cl + t.trcd),
          trc = tras + t.trp,
          set: any = {};
        r.stop = { tras: t.cl + t.trcd, trc };
        if (tras < t.tras) {
          set.tras = tras;
          r.from.tras = t.tras;
        }
        if (t.trc == null || trc < t.trc) {
          set.trc = trc;
          r.from.trc = t.trc == null ? null : t.trc;
        }
        if (Object.keys(set).length) r.set = { t: set };
        else r.state = "done";
      } else if (L.type === "set") {
        if (L.atRate && rate !== L.atRate) {
          r.state = "na";
          return r;
        }
        if (L.minV && (v.vdd == null || v.vdd < L.minV - tol)) return need("minv");
        const have = Object.keys(L.to).filter((k) => t[k] != null);
        if (!have.length) return need("timing");
        r.missing = Object.keys(L.to).filter((k) => t[k] == null);
        const set: any = {};
        for (const k of have) {
          r.stop[k] = L.to[k];
          if (t[k] > L.to[k]) {
            set[k] = L.to[k];
            r.from[k] = t[k];
          }
        }
        if (Object.keys(set).length) r.set = { t: set };
        else r.state = "done";
      } else if (L.type === "up") {
        if (t[L.key] == null) return need("timing");
        const n = L.rungs.find((x: number) => x > t[L.key] * 1.02);
        if (n == null) r.state = "done";
        else if (cur.temp == null) return need("temp");
        else if (cfg.warn != null && cur.temp >= cfg.warn) {
          r.state = "hold";
          r.from[L.key] = t[L.key];
        } else {
          r.from[L.key] = t[L.key];
          r.set = { t: { [L.key]: n } };
        }
      } else if (L.type === "trim") {
        if (work == null || kit.pvolt == null || work - kit.pvolt < 0.02) {
          r.state = "done";
          r.none = true;
        } else if (v.vdd == null) return need("vdd");
        else if (v.vdd <= kit.pvolt + tol) r.state = "done";
        else {
          const n = Math.max(kit.pvolt, Math.round((v.vdd - L.step) * 20) / 20);
          r.to = kit.pvolt;
          r.from = { vdd: v.vdd, vddq: v.vddq };
          r.set = { v: { vdd: n, vddq: n } };
        }
      } else if (L.type === "soak") {
        const kb = m.known ? boots.find((b: any) => b.id === m.known) : null;
        if (kb && !changeKinds(kb, cur).length) r.state = "done";
      }
      if (r.set) {
        const F = hitsFailure(cand(r.set), fails);
        if (F) {
          r.state = "frozen";
          r.failed = F.id;
          r.tried = r.set;
          r.set = null;
        }
      }
      return r;
    });
    // Trimming the voltage and the final soak wait until every row before them is closed.
    const closed = (r: any) => ["done", "frozen", "skipped", "hold", "na"].includes(r.state);
    // A trim row reads as done before the voltage was ever raised, so it waits too unless there is nothing to trim.
    rows.forEach((r: any, i) => {
      if (((r.type === "trim" && !r.none) || (r.type === "soak" && r.state !== "done")) && r.state !== "skipped" && !rows.slice(0, i).every(closed)) {
        r.state = "later";
        r.set = null;
      }
    });
    const first = rows.find((r) => r.state === "open" || r.state === "need");
    return { revert, rows, next: revert ? "revert" : first ? first.id : null, work };
  }
  // lim = { advised, ceiling, tol }. acked = the highest value the owner accepted the damage notice for.
  function rail(value: number | null | undefined, lim: { advised?: number | null; ceiling?: number | null; tol?: number }, acked: number | null | undefined): RailState {
    if (value == null) return "none";
    const tol = lim.tol || 0;
    if (lim.ceiling != null && value > lim.ceiling + tol + EPS) return acked != null && value <= acked + EPS ? "accepted" : "blocked";
    if (lim.advised != null && value > lim.advised + tol + EPS) return "caution";
    return lim.ceiling == null && lim.advised == null ? "unknown" : "ok";
  }
  function heat(tempC: number | null | undefined, th: { warn?: number | null; stop?: number | null }): "none" | "hot" | "warm" | "unknown" | "ok" {
    if (tempC == null) return "none";
    if (th.stop != null && tempC >= th.stop) return "hot";
    if (th.warn != null && tempC >= th.warn) return "warm";
    return th.stop == null && th.warn == null ? "unknown" : "ok";
  }
  const median = (xs: number[]) => {
    const s = xs.slice().sort((p, q) => p - q),
      m = s.length >> 1;
    return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
  };
  // Three runs against three: every candidate run beats every baseline run, and the median gains at least 1%.
  function threeRun(base: (number | null)[], cand: (number | null)[], lowerIsBetter: boolean) {
    const b = (base || []).filter((x): x is number => x != null && x > 0),
      c = (cand || []).filter((x): x is number => x != null && x > 0);
    if (b.length < 3 || c.length < 3) return { ready: false as const };
    const gain = ((lowerIsBetter ? -1 : 1) * (median(c) - median(b))) / median(b);
    const clear = lowerIsBetter ? Math.max(...c) < Math.min(...b) : Math.min(...c) > Math.max(...b);
    return { ready: true as const, clear, gainPct: gain * 100, pass: clear && gain >= 0.01 - EPS };
  }
  // One failure event blocks the boot whatever else it scored.
  function verdict(events: { t: string }[] | undefined, bad: string[], good: string[]): "failed" | "clean" | "testing" {
    if ((events || []).some((e) => bad.includes(e.t))) return "failed";
    if ((events || []).some((e) => good.includes(e.t))) return "clean";
    return "testing";
  }
  return { ORDER, TIMED, toNs, ladder, refresh, carry, carryAll, changeKinds, moves, failures, hitsFailure, plan, rail, heat, median, threeRun, verdict };
})();

export type RailState = "none" | "accepted" | "blocked" | "caution" | "unknown" | "ok";

export interface StepSet {
  rate?: number;
  div?: number;
  fclk?: number;
  t?: Record<string, number>;
  v?: Record<string, number>;
}

export interface PlanRow {
  id: string;
  lever: Lever;
  type: string;
  kind: string | null;
  state: "open" | "need" | "hold" | "frozen" | "done" | "skipped" | "later" | "na";
  set: StepSet | null;
  from: Record<string, number | null>;
  stop: Record<string, number>;
  failed: string | null;
  need: string | null;
  to?: number;
  tried?: StepSet;
  none?: boolean;
  missing?: string[];
}

export interface PlanResult {
  revert: { failed: string | undefined; to: string | null | undefined; set: StepSet | null } | null;
  rows: PlanRow[];
  next: string | null;
  work: number | null;
}

// ====================================================================================================
// MEM_PLAN and the sibling kits (mem-plan block): the order and step sizes are the web tool's own method; sourced numbers carry sources
// ====================================================================================================

export interface Lever {
  id: string;
  type: string;
  kind: string | null;
  name: string;
  src: string[];
  what: string;
  keys?: string[];
  step?: number;
  stepNs?: number;
  stopNs?: number;
  stopFrac?: number;
  dieStop?: Record<string, number>;
  key?: string;
  rungs?: number[];
  to?: Record<string, number>;
  atRate?: number;
  minV?: number;
}

export const MEM_PLAN = {
  tol: 0.015,
  bad: ["post", "whea", "memerr", "crash"],
  warn: 50,
  rateTop: 6000,
  rungs: [4800, 5200, 5600, 6000],
  fclkAt: { 6000: 2000 } as Record<number, number>,
  levers: [
    { id: "volt", type: "volt", kind: "voltage", name: "Working voltage and heat check", src: [],
      what: "Set DRAM VDD and VDDQ to the voltage the rest of the set will be tested at, and leave the kit's own timings alone. Run the memory test and note the hottest DIMM reading. If it reaches the warning line, sort out the airflow first: every later step would be judged on warm sticks." },
    { id: "rate", type: "rate", kind: "frequency", name: "Data rate", src: ["igor9000", "ocin3", "webpc"],
      what: "One rung up with the controller kept at 1:1 and every time-based timing carried over, so it lasts the same time in ns as before. That makes this boot a test of frequency alone. CL is rounded up to an even number, like every profile in the sources. If it won't train or throws errors, go back to the lower rate. It could be the sticks or the processor's memory controller, and this boot alone can't say which." },
    { id: "cl", type: "walk", kind: "primaries", name: "tCL", keys: ["cl"], step: 2, stopNs: 10, src: ["munder", "igor9000"],
      what: "Down two clocks per boot, the step guides use for CL. Stop at the first error and go back one step. The stop line of 10 ns is CL30 at 6000, the tightest CL the sources show at 1.35 V." },
    { id: "rcd", type: "walk", kind: "primaries", name: "tRCD and tRP", keys: ["trcd", "trp"], step: 2, stopNs: 12, src: ["munder", "igor9000"],
      what: "Both together, down two clocks per boot, once tCL is settled. Stop at the first error and go back one step. The stop line of 12 ns is 36 at 6000, the tightest pair the sources show at 1.35 V." },
    { id: "ras", type: "sum", kind: "primaries", name: "tRAS and tRC", src: ["t4g", "munder"],
      what: "Once tCL, tRCD and tRP are settled: tRAS down to tCL plus tRCD, and tRC to tRAS plus tRP. Two guides use that rule and another calls every such rule false, so treat it as a tidy starting point. The gain is small." },
    { id: "rfc", type: "walk", kind: "refresh", name: "tRFC", keys: ["trfc"], stepNs: 30, stopFrac: 0.5, dieStop: { "hynix-m16": 160, "hynix-a16": 120 }, src: ["ddr5calc", "ocuk", "webpc"],
      what: "How long each refresh blocks the memory, and one guide's pick for the biggest cut in latency. Down about 30 ns per boot. Test it with the sticks at their normal working temperature, because a tRFC that is too short shows up warm. The stop line is the lowest figure a community sheet lists for the die, or half the starting value when the die isn't identified. The sheet's figures are not measurements, so the first error decides." },
    { id: "refi", type: "up", kind: "refresh", name: "tREFI", key: "trefi", rungs: [32768, 50000, 65535], src: ["micron16", "ocin4", "ocin5"],
      what: "The gap between refreshes. One measured system got its biggest single gain here. Longer gives time back and spends heat margin, so the tool only offers it while the sticks read under the warning line. Keep it only if the test also passes at the warmest the PC gets in real use. Of all the steps, this is the one most likely to be a perceived gain." },
    { id: "wr", type: "set", kind: "subtimings", name: "tWR and tRTP", to: { twr: 48, trtp: 12 }, src: ["ocin4", "ocuk", "t4g"],
      what: "Write recovery to 48 and read-to-precharge to 12. One measured system gained about 6% write speed going from tWR 96 to 48, and one guide says many AM5 boards won't go below 48." },
    { id: "rrd", type: "set", kind: "subtimings", name: "tRRD and tFAW", to: { trrds: 8, trrdl: 12, tfaw: 32 }, src: ["faceofit", "t4g"],
      what: "The gaps between opening rows, at one guide's safe values, with tFAW at four times tRRD_S. Single-rank kits in the sources ran 4, 8 and 16. Nothing sourced shows those on dual-rank sticks, so they aren't in this set." },
    { id: "wtr", type: "set", kind: "subtimings", name: "tWTR", to: { twtrs: 6, twtrl: 16 }, src: ["t4g"],
      what: "The wait between a write and a read. These are the values one measured kit settled on. Its author calls 4 the sweet spot for tWTR_S when it holds, which you can try by hand afterwards." },
    { id: "scl", type: "set", kind: "subtimings", name: "tRDRD_SCL and tWRWR_SCL", to: { trdrdscl: 8, twrwrscl: 8 }, src: [],
      what: "The gap between back-to-back reads and back-to-back writes. The target of 8 is this tool's own cautious first stop. Tighter values are in use, but no source the tool could read shows them on dual-rank sticks." },
    { id: "trim", type: "trim", kind: "voltage", name: "Voltage back down", step: 0.05, src: ["faceofit"],
      what: "With the timings settled, take DRAM VDD and VDDQ down 0.05 V per boot until an error, then go back up one step. Less voltage is less heat, and less heat is margin." },
    { id: "soak", type: "soak", kind: null, name: "Soak and promote", src: ["faceofit", "skat"],
      what: "The full memory test, three starts from a full power-off, then a few days of normal use with the error log checked. Promote the boot in the ledger, and turn Memory Context Restore on last." },
  ] as Lever[],
};

// Kits whose maker sells the same build at a higher data rate. That profile is a sourced first target, not a promise:
// the chips in the faster kit may be a better grade.
export const MEM_SIBLINGS: { part: RegExp; rank: string; after: string; lever: Lever }[] = [
  { part: /^KF556C40/i, rank: "dual", after: "rate",
    lever: { id: "sib", type: "set", kind: "primaries", name: "Sibling kit's 6000 profile", atRate: 6000, minV: 1.35, to: { cl: 40, trcd: 40, trp: 40 }, src: ["king60"],
      what: "Kingston sells this same build, dual-rank 32 GB sticks with sixteen 16 Gbit chips, as a 6000 kit at CL40-40-40 and 1.35 V. This step sets those clocks in one boot. The chips in that kit may be a better grade than these, so it is a first target and not a promise." } },
];

export function planCfg(m: { kit: Kit }) {
  const levers = MEM_PLAN.levers.slice();
  MEM_SIBLINGS.forEach((s) => {
    if (s.part.test(m.kit.part || "") && (!s.rank || m.kit.rank === s.rank)) levers.splice(levers.findIndex((L) => L.id === s.after) + 1, 0, s.lever);
  });
  return Object.assign({}, MEM_PLAN, { levers });
}

export const planOf = (m: MemState): PlanResult => MemRules.plan(m, planCfg(m));

export const MEM_PLAN_OUT: [string, string[]][] = [
  ["Left out on purpose: a fabric clock above 2000 MHz, which can fail without leaving anything in the error log", ["igor7000p2", "ocin4"]],
  ["; data rates above 6000, where the board halves the controller clock and one test measured 7200 about 1% slower than 6000", ["cb9950"]],
  ["; and DRAM voltage above the kit's maximum, which sits behind the damage notice in the voltage box. Each needs its own careful run, not a place in a routine set. The subtiming targets come from single-rank kits or from guides that don't name the rank. None was tested on dual-rank sticks in the sources, so they are first targets and the test decides.", []],
];

// ====================================================================================================
// Sources and limits (web tool data tables)
// ====================================================================================================

export interface Src {
  title: string;
  url: string;
  date: string;
  kind: string;
}

export const MEM_SRC: Record<string, Src> = {
  amd13: { title: "AMD statement on the Ryzen 7000 burn-outs, as quoted by Wccftech", url: "https://wccftech.com/amd-root-cause-ryzen-7000-burnout-issues-related-to-higher-cpu-voltages-official/", date: "2023-04-27", kind: "AMD, quoted by press" },
  asus13: { title: "ASUS: an important update for Ryzen 7000 on AM5 boards", url: "https://press.asus.com/news/statements/important-update-for-ryzen-700-series-processors-onasus-am5-platform-motherboard/", date: "2023-05-10", kind: "Board maker" },
  igor9000: { title: "igor'sLAB: Ryzen 9000 X3D RAM reference guide", url: "https://www.igorslab.de/en/amd-ryzen-9000-x3d-ram-reference-guide-8200-21-vs-6400-11-2r-vs-1r-optimized-vs-expo-vs-jedec-in-synthetics-and-gaming/", date: "2025-05-07", kind: "Guide" },
  igor7000s: { title: "igor'sLAB: Ryzen 7000 memory and OC tuning guide, summary page", url: "https://www.igorslab.de/en/ryzen-7000-tuning-guide-infinity-fabric-expo-dual-rank-samsung-and-hynix-ddr5-in-practice-test-with-benchmarks-recommendations/10/", date: "2022-09-27, revised 2023", kind: "Guide" },
  igor7000p5: { title: "igor'sLAB: Ryzen 7000 memory and OC tuning guide, page 5", url: "https://www.igorslab.de/en/ryzen-7000-tuning-guide-infinity-fabric-expo-dual-rank-samsung-and-hynix-ddr5-in-practice-test-with-benchmarks-recommendations/5/", date: "2022-09-27", kind: "Guide, one kit" },
  igor7000p2: { title: "igor'sLAB: Ryzen 7000 RAM und OC Tuning Guide, Seite 2 (German)", url: "https://www.igorslab.de/amd-ryzen-7000-tuning-guide-infinity-fabric-expo-dual-rank-samsung-und-hynix-ddr5-im-praxistest-mit-benchmarks-und-empfehlungen/2/", date: "2022-09-27", kind: "Guide" },
  skat: { title: "SkatterBencher: Raphael overclocking, what's new", url: "https://skatterbencher.com/2022/09/26/raphael-overclocking-whats-new/", date: "2022-09-26, updated 2024", kind: "Guide" },
  samsung16: { title: "Samsung K4RAH165VB 16 Gbit DDR5 datasheet, rev 1.6", url: "https://wmsc.lcsc.com/wmsc/upload/file/pdf/v2/lcsc/2309191604_Samsung-K4RAH165VB-BCQK_C5359119.pdf", date: "2022-12", kind: "Chip maker datasheet" },
  micron16: { title: "Micron 16 Gbit DDR5 SDRAM addendum, die revision D", url: "https://mm.digikey.com/Volume0/opasdata/d220001/medias/docus/7969/16gb-ddr5-sdram-dierevd.pdf", date: "2024-04", kind: "Chip maker datasheet" },
  igorhub: { title: "igor'sLAB: How hot does DDR5 memory really get? SPD hub against a real measurement", url: "https://www.igorslab.de/en/how-hot-is-ddr5-memory-really-reading-value-from-spd-stroke-vs-real-measurement-at-module-investigative/2/", date: "2021-11-30", kind: "Measured" },
  igorexpo: { title: "igor'sLAB: Benchmark preview of AMD EXPO 1.2, page 3", url: "https://www.igorslab.de/en/no-brainer-questionable-communication-and-a-missed-opportunity-benchmark-preview-of-amd-expo-1-2-and-ultra-low-latency-mode/3/", date: "2026-06-24", kind: "Measured" },
  faceofit: { title: "FaceofIT: guide to stable DDR5 overclocking", url: "https://www.faceofit.com/guide-to-stable-ddr5-overclocking/", date: "2025-08-17", kind: "Guide" },
  webpc: { title: "WebPCDesigns: DDR5 overclocking guide", url: "https://webpcdesigns.com/blog/ddr5-overclocking-guide", date: "2026-08-13", kind: "Guide" },
  ocin3: { title: "ocinside: Ryzen 7000/9000 DDR5 RAM OC guide, part 3", url: "https://www.ocinside.de/workshop_en/amd_ryzen_7000_9000_ddr5_oc_guide/3/", date: "", kind: "Guide" },
  ocin4: { title: "ocinside: Ryzen 7000/9000 DDR5 RAM OC guide, part 4", url: "https://www.ocinside.de/workshop_en/amd_ryzen_7000_9000_ddr5_oc_guide/4/", date: "", kind: "Guide" },
  ocin5: { title: "ocinside: Ryzen 7000/9000 DDR5 RAM OC guide, part 5", url: "https://www.ocinside.de/workshop_en/amd_ryzen_7000_9000_ddr5_oc_guide/5/", date: "", kind: "Measured, one system" },
  cb9950: { title: "ComputerBase: Ryzen 9 9950X and 9900X, memory scaling to DDR5-8000 (German)", url: "https://www.computerbase.de/artikel/prozessoren/ryzen-9-9950x-ryzen-9-9900x-gaming-benchmark-test.89110/seite-3", date: "2024-08-14", kind: "Measured" },
  munder: { title: "munder-sa: DDR5 OC guide", url: "https://github.com/munder-sa/DDR5-OC-Guide", date: "", kind: "Guide" },
  tm5: { title: "TestMem5, CoolCmd's maintained build", url: "https://github.com/CoolCmd/TestMem5", date: "2024", kind: "Tool author" },
  tm5dev: { title: "TestMem5 issue 8: what do the testing errors mean?", url: "https://github.com/CoolCmd/TestMem5/issues/8", date: "2024-12-09", kind: "Tool author" },
  ddr5calc: { title: "DDR5 Timing Calculator for AMD, by RedF and Wolf87 (community sheet)", url: "https://docs.google.com/spreadsheets/d/1n8qPm8yQoi5jFPINwQy2JATPk5DdSh0xIPpLqTG-Xl8/edit", date: "", kind: "Community sheet, not measured" },
  ocuk: { title: "Overclockers UK: optimising DDR5 memory timings", url: "https://www.overclockers.co.uk/blog/optimising-ddr5-memory-timings-for-maximum-performance/", date: "2026-06-22", kind: "Guide" },
  king60: { title: "Kingston datasheet KF560C40BB-32", url: "https://www.kingston.com/datasheets/KF560C40BB-32.pdf", date: "", kind: "Kit maker datasheet" },
  t4g: { title: "Tech4Gamers: everything you need to know about RAM overclocking", url: "https://tech4gamers.com/everything-you-need-to-know-about-ram-overclocking", date: "2025-04-23", kind: "Measured, one kit" },
};

export const MEM_TOL = 0.015; // a rail set to 1.25 V reads about 1.26 V on the sensor
export const MEM_DRAM = { nominal: 1.1, absMax: 1.4, topProfile: 1.45, highMode: 1.435 };

export interface Rail {
  k: string;
  name: string;
  short: string;
  dimm?: boolean;
  advised?: number | null;
  ceiling?: number | null;
  src?: string[];
  what: string;
  why?: string;
}

export const MEM_RAILS: Rail[] = [
  { k: "vsoc", name: "VSOC", short: "VSOC", advised: 1.25, ceiling: 1.3, src: ["amd13", "asus13", "igor9000"],
    what: "Feeds the memory controller inside the processor.",
    why: "AMD capped this rail at 1.30 V in 2023 after Ryzen 7000X3D chips burned out, and guides say to stay below that day to day. The 1.25 V advised line is this tool's own margin, not a published rule." },
  { k: "vddio", name: "CPU VDDIO / MC", short: "VDDIO", advised: null, ceiling: 1.4, src: ["igor7000p5"],
    what: "The processor's side of the memory bus. Boards usually set it equal to DRAM VDD.",
    why: "No AMD or board-maker limit was found for this rail. 1.40 V is the highest value a board set by itself in the sources, so the tool stops there. The evidence is thin." },
  { k: "misc", name: "VDD_MISC", short: "MISC", advised: 1.1, ceiling: 1.3, src: ["skat", "igor7000s"],
    what: "Feeds the internal links between the parts of the processor.",
    why: "Stock is 1.10 V. One guide's revised summary gives 1.30 V as the limit for this group of rails. Single source." },
  { k: "vdd", name: "DRAM VDD", short: "VDD", dimm: true, what: "Supply for the memory chips." },
  { k: "vddq", name: "DRAM VDDQ", short: "VDDQ", dimm: true, what: "Supply for the chips' data pins." },
  { k: "vpp", name: "DRAM VPP", short: "VPP", dimm: true, advised: null, ceiling: 1.908, src: ["samsung16"],
    what: "Pump supply inside the chips. Standard is 1.80 V, and no source showed a gain from raising it.",
    why: "The chips' operating range ends at 1.908 V and the absolute maximum is 2.10 V." },
];

// DIMM temperature, read from the sensor on the module (SPD hub). These lines are the web tool's reading of the sources.
export const MEM_TEMP = { warn: 50, stop: 60, src: ["faceofit", "igorhub", "igorexpo"] };

export const MEM_TEXT = {
  testStep: "Memory stress test: TestMem5 with the Extreme @ anta777 config for three cycles, or y-cruncher's VT3, N63 and FFTv4 tests for two hours. Check the System log for WHEA events during and after it, because some errors are corrected silently and never fail the test.",
  temp: "From the sensor on the module's circuit board, which one thermal-camera test found 12 to 17 °C cooler than the chips. Tuned memory tends to start throwing errors from about 55 °C on this sensor, so the tool warns at 50 °C and treats 60 °C as a hard ceiling. These are the tool's own lines, from tuning experience and a guide that puts errors at 50 to 55 °C. They are cautious: the chips are rated to 85 °C and some tuned kits have passed tests at 58 to 64 °C. A setting that only holds while the sticks are cool is a perceived gain, not a real one.",
  highMode: "Above 1.435 V the board needs its high DRAM voltage mode and sticks whose power chip allows it. Without both, the delivered voltage is lower than asked, so read it back.",
  socRule: "VSOC should stay lower than CPU VDDIO plus 0.10 V. This is one guide's rule.",
  vddqRule: "VDD and VDDQ should stay within 0.066 V of each other. That is the chip makers' operating condition.",
};

/** Timing key, label, kind, what it is. */
export const MT: [string, string, string, string][] = [
  ["cl", "tCL", "primaries", "Wait between a read command and the first data. The headline latency."],
  ["trcd", "tRCD", "primaries", "Wait between opening a row and reading or writing in it."],
  ["trp", "tRP", "primaries", "Time to close a row before another can open."],
  ["tras", "tRAS", "primaries", "Shortest time a row stays open."],
  ["trc", "tRC", "primaries", "Shortest time between opening two rows in the same bank."],
  ["trfc", "tRFC", "refresh", "How long one refresh command blocks the memory."],
  ["trefi", "tREFI", "refresh", "Gap between refresh commands. Longer means fewer refreshes and less margin when the sticks are hot."],
  ["tcwl", "tCWL", "subtimings", "Wait between a write command and its data."],
  ["trrds", "tRRD_S", "subtimings", "Gap between opening rows in different bank groups."],
  ["trrdl", "tRRD_L", "subtimings", "Gap between opening rows in the same bank group."],
  ["tfaw", "tFAW", "subtimings", "Window in which at most four rows may be opened."],
  ["twr", "tWR", "subtimings", "Recovery time after a write before the row can close."],
  ["twtrs", "tWTR_S", "subtimings", "Wait between a write and a read in a different bank group."],
  ["twtrl", "tWTR_L", "subtimings", "Wait between a write and a read in the same bank group."],
  ["trtp", "tRTP", "subtimings", "Wait between a read and closing the row."],
  ["trdrdscl", "tRDRD_SCL", "subtimings", "Gap between back-to-back reads in the same bank group."],
  ["twrwrscl", "tWRWR_SCL", "subtimings", "Gap between back-to-back writes in the same bank group."],
];
export const TLAB: Record<string, string> = Object.fromEntries(MT.map((x) => [x[0], x[1]]));

export const MEM_KIND: Record<string, string> = { frequency: "Frequency and fabric clock", primaries: "Primary timings", refresh: "tRFC and tREFI", subtimings: "Subtimings", voltage: "Voltage" };
export const MEM_EV: Record<string, [string, "ok" | "bad" | "dim"]> = {
  pass: ["Memory test passed", "ok"], soak: ["Idle soak clean", "ok"], score: ["Bench result", "dim"], post: ["Failed POST or training", "bad"],
  whea: ["Corrected error (WHEA)", "bad"], memerr: ["Memory test error", "bad"], crash: ["Crash or freeze", "bad"], note: ["Note", "dim"],
};
export const MEM_BAD = ["post", "whea", "memerr", "crash"];
export const MEM_GOOD = ["pass", "soak"];
export const PLAN_ST: Record<PlanRow["state"], [string, string]> = {
  open: ["Open", "dim"], need: ["Needs a value", "warn"], hold: ["On hold", "warn"], frozen: ["Frozen", "ice"], done: ["Done", "ok"], skipped: ["Skipped", "dim"], later: ["Later", "dim"], na: ["Not at this rate", "dim"],
};

// ====================================================================================================
// Text helpers (railLimit, stepLines, planSay, memLine)
// ====================================================================================================

export const ns = (clocks: number | null | undefined, rate: number | null | undefined): number | null => (clocks == null || !rate ? null : MemRules.toNs(clocks, rate));
export const nsText = (v: number | null): string => (v == null ? "—" : v >= 1000 ? (v / 1000).toFixed(2) + " µs" : v.toFixed(2) + " ns");
export const volt = (v: number | null | undefined): string => (v == null ? "—" : v.toFixed(3).replace(/0$/, "") + " V");

export interface RailLimit {
  advised: number | null | undefined;
  ceiling: number | null | undefined;
  tol: number;
  why?: string;
  src?: string[];
}

// Limits for one rail. The DIMM supply rails depend on the sticks: the ceiling is the kit's maximum profile voltage,
// or the voltage of the rated profile when no maximum is entered.
export function railLimit(r: Rail, m: { kit: Kit }): RailLimit {
  if (!r.dimm || r.k === "vpp") return { advised: r.advised, ceiling: r.ceiling, tol: MEM_TOL, why: r.why, src: r.src };
  const rated = m.kit.pvolt ?? null,
    top = m.kit.pmax == null ? null : Math.max(m.kit.pmax, rated || 0),
    src = ["samsung16"];
  const tail = " Chip makers give " + volt(MEM_DRAM.absMax) + " as the absolute maximum for DDR5, and no source gives a safe everyday figure per die, so anything above the ceiling is at your own risk.";
  if (rated == null && top == null)
    return { advised: MEM_DRAM.nominal, ceiling: MEM_DRAM.absMax, tol: MEM_TOL, src,
      why: "Enter the kit's rated voltage or its maximum to get its own ceiling. Until then the ceiling is " + volt(MEM_DRAM.absMax) + ", the absolute maximum memory chip makers give for DDR5." };
  if (top != null)
    return { advised: Math.min(rated == null ? top : rated, MEM_DRAM.absMax), ceiling: top, tol: MEM_TOL, src,
      why: "The ceiling is this kit's maximum of " + volt(top) + ", the highest voltage on any profile its maker stored on the sticks." + (rated != null && rated < top ? " The advised line is the " + volt(rated) + " of the rated profile." : "") + tail };
  return { advised: Math.min(rated as number, MEM_DRAM.absMax), ceiling: rated, tol: MEM_TOL, src,
    why: "The ceiling is this kit's rated " + volt(rated) + ". If the sticks carry a profile with a higher voltage, enter it as Kit max." + tail };
}

export interface RailCheck {
  r: Rail;
  lim: RailLimit;
  v: number | null;
  acked: number | null;
  st: RailState;
}

/** Each rail's state for a set of values (the planned boot, or what was read back). */
export function railStates(m: { kit: Kit; ack?: MemState["ack"] }, v: Record<string, number | null | undefined>): RailCheck[] {
  return MEM_RAILS.map((r) => {
    const lim = railLimit(r, m),
      x = v[r.k] ?? null,
      a = m.ack?.[r.k] ? m.ack[r.k].v : null;
    return { r, lim, v: x, acked: a, st: MemRules.rail(x, lim, a) };
  });
}

export const planName = (L: Lever): string => (L.type === "rate" ? "Data rate to " + MEM_PLAN.rateTop : L.name);

// The values of one step as lines of text: what is running now, what to set, and the time each timing lasts.
export function stepLines(set: StepSet | null | undefined, c: Boot): string[] {
  const out: string[] = [];
  if (!set) return out;
  const r2 = set.rate || c.rate;
  const ct = c.t || {},
    cv = c.v || {};
  if (set.rate) out.push("Data rate " + c.rate + " → " + set.rate + " MT/s · controller 1:1" + (set.fclk ? " · fabric clock " + set.fclk + " MHz" : ""));
  MT.forEach(([k, lab]) => {
    if (!set.t || set.t[k] == null) return;
    const a = ct[k],
      b = set.t[k],
      timed = MemRules.TIMED.includes(k);
    out.push(lab + " " + (a == null ? "—" : a) + " → " + b + (timed ? " · " + (a == null ? "—" : nsText(ns(a, c.rate))) + " → " + nsText(ns(b, r2)) : ""));
  });
  if (set.v && set.v.vdd != null) out.push("DRAM VDD and VDDQ " + volt(cv.vdd) + " → " + volt(set.v.vdd));
  return out;
}

export function planSay(r: PlanRow, L: Lever, m: MemState): string {
  const c = m.cur,
    ct = c.t || {},
    cv = c.v || {};
  const stopText = () =>
    Object.keys(r.stop || {})
      .map((k) => TLAB[k] + " " + r.stop[k] + (MemRules.TIMED.includes(k) ? " (" + nsText(ns(r.stop[k], c.rate)) + ")" : ""))
      .join(" · ");
  switch (r.state) {
    case "skipped":
      return "Skipped. It stays as it is.";
    case "later":
      return "Opens when every row above it is done, frozen or skipped.";
    case "na":
      return "Applies at " + L.atRate + " MT/s. The PC is at " + (c.rate || "an unknown rate") + ".";
    case "hold":
      return "Not now: the sticks read " + c.temp + " °C. Get them under " + MEM_TEMP.warn + " °C first.";
    case "frozen":
      return "Frozen where it is. The next step (" + stepLines(r.tried, c).join("; ") + ") goes at least as far as what failed in " + r.failed + ".";
    case "need":
      return (
        ({
          kitvolt: "Enter the kit's rated voltage in the Kit card.",
          vdd: "No DRAM VDD in the last boot. Record a boot with HWiNFO running, or enter it by hand.",
          rate: "No data rate in the last boot. Record a boot with HWiNFO running.",
          profile: "The PC is running below the kit's rated " + m.kit.prate + " MT/s. Turn the kit's profile on first: that is the baseline.",
          temp: "No DIMM temperature in the last boot.",
          minv: "This profile is sold at " + volt(L.minV) + " and the sticks are at " + volt(cv.vdd) + ". Enter " + volt(L.minV) + " as Kit max and do the working-voltage step first, or skip this row.",
          timing:
            "Not recorded yet. Enter what is running now for " +
            (L.keys || (L.to ? Object.keys(L.to) : L.key ? [L.key] : ["tras", "trcd", "trp"])).map((k) => TLAB[k] || k).join(", ") +
            " when you record the next boot. HWiNFO doesn't show these: take them from the BIOS or from ZenTimings.",
        } as Record<string, string>)[r.need ?? ""] || "A value is missing."
      );
    case "done":
      if (L.type === "volt")
        return m.kit.pmax == null || m.kit.pmax <= (m.kit.pvolt || 0)
          ? "The working voltage is the kit's rated " + volt(r.to) + ", which is already in the ledger. To test at a higher one, enter it as Kit max."
          : "Reached " + volt(r.to) + " in the ledger.";
      if (L.type === "rate") return "At " + c.rate + " MT/s. This set stops at " + MEM_PLAN.rateTop + ", the highest rate boards keep 1:1 without being told to.";
      if (L.type === "trim") return r.none ? "Nothing to trim: the working voltage is the kit's rated voltage." : "Back at the kit's rated " + volt(m.kit.pvolt) + ".";
      if (L.type === "soak") return "Promoted as " + m.known + ".";
      return "At the stop line: " + stopText() + ".";
    default: {
      const s = stopText();
      void ct;
      if (L.type === "volt") return "Target " + volt(r.to) + ", the kit's maximum.";
      if (L.type === "trim") return "Not below the kit's rated " + volt(r.to) + ".";
      if (L.type === "soak") return "Everything above is closed. This is the last step.";
      if (L.type === "up") return "Rungs: " + (L.rungs || []).join(", ") + " clocks.";
      return s ? (L.type === "set" || L.type === "sum" ? "Target: " : "Stop line: ") + s + "." : "";
    }
  }
}

export function memLine(b: Boot): string {
  const t = b.t || {},
    v = b.v || {},
    p: string[] = [];
  if (b.rate) p.push(b.rate + " MT/s");
  p.push((b.div || 1) === 1 ? "1:1" : "1:2");
  if (b.fclk) p.push("FCLK " + b.fclk);
  if (t.cl != null) p.push([t.cl, t.trcd, t.trp, t.tras].map((x) => (x == null ? "?" : x)).join("-"));
  if (t.trfc != null) p.push("tRFC " + t.trfc);
  if (t.trefi != null) p.push("tREFI " + t.trefi);
  MEM_RAILS.forEach((r) => {
    if (v[r.k] != null) p.push(r.short + " " + v[r.k]);
  });
  if (b.temp != null) p.push("DIMM " + b.temp + " °C");
  return p.join("  ·  ");
}
