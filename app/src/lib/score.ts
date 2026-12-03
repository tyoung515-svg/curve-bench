// Core headroom (score v2): which cores have VID room for a deeper Curve Optimizer, and which are already near their floor.
//
// This is an ESTIMATE that points at where to test next. It is not proof of stability, and a high score is never "safe". Everything here is
// a pure function of its inputs, every rule is a named constant below, and every label comes with the reasons that produced it.
//
// What the probe measures. Every core alone under the same load on both of its SMT threads, at the clock it boosts to. On the owner's 9950X
// every core sat at its Fmax with no stretching, so the probe says how much VOLTAGE a core asks for at that clock. It does not say which core
// is stable: the cores that look best by their clock are all the same. So the old rule (low VID = good core = candidate) is gone. It was
// backwards: a core that already asks for the lowest VID on its CCD is the one closest to its floor (C1 threw WHEA at the chip's lowest VID).
//
// The basis is the VID MARGIN above the CCD floor, in mV, at the same clock:
//
//  * The floor of a CCD is its lowest VID (cores that did not run at the same clock as the CCD, or stretched, do not set it). When a core of
//    the CCD has error history (WHEA or a failed test) the floor is that core's VID instead: a fault is the only evidence of where the edge
//    really is, the lowest VID anybody ran is just the lowest anybody ran. With more than one such core, the lowest of them.
//  * margin = this core's VID minus the floor. Near the floor (under STEP1_MV) = hold. A big margin = candidate for a deeper CO:
//        margin >= STEP2_MV  -> 2 steps       margin >= STEP1_MV -> 1 step       else hold
//    The margin is rounded to MARGIN_ROUND_MV before it meets those lines (VID is an average of readings; 1 or 2 mV is noise), and the
//    reason says when the rounding made the difference. Set MARGIN_ROUND_MV to 1 to switch it off.
//  * Error history ALWAYS wins: a WHEA (or a failed test) on a core makes it hold whatever its margin says, and the reason says so.
//  * Clock stretching (both threads busy and the effective clock 2 % under the reported one) is a hold: the voltage of a stretched core
//    was not asked at Fmax.
//  * The deepest CO of the CCD no longer decides "hold" by itself. It sets the pace: a suggestion never ends more than PAST_DEEPEST_STEPS
//    deeper than the deepest CO the CCD already runs, so the core that is already deepest gets one step at a time.
//  * No VID in the probe (Zen 5 without HWiNFO): the score says so ("VID not available ...") and there is no label, because without the VID
//    nothing ranks the cores (clock and power are the same on all of them). Error history and stretching still hold.
//
// Cores are only compared with the other cores of the SAME CCD (CCDs differ in silicon quality and clock), and a probe is only compared with
// probes of the same load kind (see lib/compare.ts). A CCD needs MIN_PEERS cores with a VID, or it has no floor and no suggestions.
//
// score (0..100) = 100 * (WEIGHT.margin * min(1, margin / SCORE_FULL_MV) + WEIGHT.eff * clock term + WEIGHT.power * power term). The clock and
// power terms are 0.5 at the CCD median, and only nudge it. The margin in mV and the suggested steps are what the UI leads with; the score is
// the one number that sorts the cores. Temperature is shown but not scored: the probe measures cores one after another.

import { epoch, dayTime, signed } from "./format";
import { clockGapPct, isStretching } from "./sensors";
import type { CbEvent, LedgerRow, ProbeCore, ProbeResult } from "./types";

/** Margin (mV over the CCD floor) from which two CO steps are suggested. */
export const STEP2_MV = 30;
/** Margin (mV over the CCD floor) from which one CO step is suggested; under it the core is near its floor: hold. */
export const STEP1_MV = 10;
/** Margins are rounded to this many mV before they meet the two lines above (1 = no rounding). */
export const MARGIN_ROUND_MV = 5;
/** A suggestion never ends more than this many steps deeper than the deepest CO the CCD already has. */
export const PAST_DEEPEST_STEPS = 1;
/** The margin that fills the margin part of the 0..100 score. */
export const SCORE_FULL_MV = 60;
export const WEIGHT = { margin: 0.8, eff: 0.1, power: 0.1 } as const;
/** Distance to the CCD median that moves the clock / power term of the score all the way (+-). */
export const SCALE = { effMhz: 100, powerW: 1.0 } as const;
/** A core whose effective clock is more than this under the CCD median did not run at the same clock: its VID is not compared. */
export const SAME_CLOCK_MHZ = 100;
/** Usage of the core's LESS busy thread from which its clock gap is judged. */
export const STRETCH_USAGE_PCT = 95;
/** The sentence the UI shows when the probe has no per-core VID. */
export const VID_MISSING_TEXT = "VID not available (per-core VID comes from the SMU on supported CPUs, otherwise from HWiNFO with shared memory on)";
export const MIN_PEERS = 3;
export const MAX_REASONS = 3;

export type HeadroomLabel = "candidate" | "hold" | "nodata";
export type ReasonTone = "good" | "bad" | "info";
export type Steps = 0 | 1 | 2;

export interface Reason {
  tone: ReasonTone;
  text: string;
  /** Sort key: rule reasons (errors, stretching, the margin, the suggestion) before the small ones. */
  rank: number;
}

export interface CoreError {
  core: number;
  kind: "whea" | "test_fail";
  ts: string;
  profile: string | null;
}

/** The lowest VID of a CCD, or the VID of its core with error history. */
export interface CcdFloor {
  ccd: number;
  vid: number;
  core: number;
  /** True when a fault (WHEA or a failed test) on `core` made it the floor: the known edge. */
  edge: boolean;
}

export interface CoreScore {
  core: number;
  ccd: number;
  label: HeadroomLabel;
  /** 0..100, or null without a VID, a floor to compare with, or a comparable clock. */
  score: number | null;
  /** VID minus the CCD floor, whole mV (negative: under a known edge); null when there is nothing to compare. */
  marginMv: number | null;
  floor: CcdFloor | null;
  /** The CO steps suggested (0 = hold or no data). */
  steps: Steps;
  /** CO now minus `steps`; null when there is no suggestion or the CO now is not readable. */
  suggestedCo: number | null;
  /** The margin asked for more steps than the pace allows, and the suggestion was cut to what the pace allows. */
  paced: boolean;
  /** The probe has no VID for this core. */
  vidMissing: boolean;
  /** The reasons shown (at most MAX_REASONS). */
  reasons: Reason[];
  /** What could not be judged or scored for this core and why (no VID, a thread idle, ...), however many reasons there are. */
  notes: string[];
  errors: { count: number; whea: number; testFail: number; last: CoreError | null };
  co: number | null;
  stretching: boolean;
  /** The probe's own numbers for this core, for display. */
  probe: ProbeCore | null;
  gapPct: number | null;
}

export interface ScoreInput {
  probe: ProbeResult | null;
  /** Physical cores; raised to cover the probe and the CO list when those are longer. */
  coreCount: number;
  ccdCount: number;
  co: number[] | null;
  errors: CoreError[];
  /** The profile now in force, to say when an error was recorded under another one. */
  profile: string | null;
}

// ---------- helpers ----------

const clamp = (x: number, lo: number, hi: number): number => Math.max(lo, Math.min(hi, x));

export function median(xs: number[]): number {
  const s = [...xs].sort((a, b) => a - b);
  const m = s.length >> 1;
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
}

/** CCD of a core, assuming the cores are split evenly over the CCDs in order (8+8 on a 9950X). */
export function ccdOf(core: number, coreCount: number, ccdCount: number): number {
  const ccds = Math.max(1, ccdCount);
  const per = Math.max(1, Math.ceil(coreCount / ccds));
  return Math.min(ccds - 1, Math.floor(core / per));
}

const isNum = (x: unknown): x is number => typeof x === "number" && Number.isFinite(x);
const f0 = (x: number): string => String(Math.round(x));
const f3 = (x: number): string => x.toFixed(3);
const mv = (x: number): string => (x > 0 ? `+${x}` : String(x));

/** mV between two VIDs (volts), whole millivolts. */
export const vidMv = (a: number, b: number): number => Math.round((a - b) * 1000);

const roundTo = (x: number, step: number): number => (step <= 1 ? x : Math.round(x / step) * step);

/** The CO steps a margin asks for, before the pace of the CCD limits them. */
export function stepsForMargin(marginMv: number): Steps {
  const m = roundTo(marginMv, MARGIN_ROUND_MV);
  return m >= STEP2_MV ? 2 : m >= STEP1_MV ? 1 : 0;
}

/** Is a core stretching its clock in this probe row? Needs both threads busy (usage_min); without it nothing is judged. */
export function probeStretch(pc: ProbeCore): { gapPct: number | null; judged: boolean; stretching: boolean } {
  if (!isNum(pc.clock_mhz) || !isNum(pc.eff_mhz)) return { gapPct: null, judged: false, stretching: false };
  const gapPct = clockGapPct(pc.clock_mhz, pc.eff_mhz);
  const judged = isNum(pc.usage_min_pct) && pc.usage_min_pct >= STRETCH_USAGE_PCT;
  return { gapPct, judged, stretching: judged && isStretching(pc.usage_min_pct, gapPct) };
}

// ---------- load kinds ----------

export type LoadKind = "spin" | "heavy" | "low";
export const LOAD_KINDS: readonly LoadKind[] = ["spin", "heavy", "low"];
export const LOAD_KIND_TEXT: Record<LoadKind, string> = { spin: "Spin", heavy: "Heavy (AVX2/FMA)", low: "Low (processor state capped)" };

/** The load kind of a stored probe: `load_kind`, else what the `load` text says (a probe from before the options existed is a spin). */
export function loadKindOf(p: { load_kind?: string; load?: string }): LoadKind {
  if (p.load_kind === "heavy" || p.load_kind === "low" || p.load_kind === "spin") return p.load_kind;
  const t = (p.load ?? "").toLowerCase();
  if (t.includes("heavy")) return "heavy";
  if (t.includes("max processor state")) return "low";
  return "spin";
}

// ---------- reading the stored data defensively ----------

export function parseProbe(x: unknown): ProbeResult | null {
  if (!x || typeof x !== "object") return null;
  const o = x as Record<string, unknown>;
  if (!Array.isArray(o.cores)) return null;
  const cores: ProbeCore[] = [];
  for (const c of o.cores) {
    if (!c || typeof c !== "object" || !isNum((c as ProbeCore).core)) continue;
    cores.push(c as ProbeCore);
  }
  if (!cores.length) return null;
  return {
    secs_per_core: isNum(o.secs_per_core) ? o.secs_per_core : 0,
    load: typeof o.load === "string" ? o.load : "",
    profile: typeof o.profile === "string" ? o.profile : null,
    ...(typeof o.load_kind === "string" ? { load_kind: o.load_kind } : {}),
    ...(typeof o.kernel === "string" ? { kernel: o.kernel } : {}),
    ...(isNum(o.max_cpu_state_pct) ? { max_cpu_state_pct: o.max_cpu_state_pct } : {}),
    cores,
  };
}

export interface ProbePick {
  row: LedgerRow;
  probe: ProbeResult;
}

/**
 * The newest ledger run that carries a probe for the current profile (of load kind `kind` when given, else of any kind). `runs` must be
 * newest first (the store sorts them). With no current profile the newest probe of any profile counts. `others` lists the other profiles that
 * have probes, for the empty state; `kinds` the load kinds the profile has probes of, newest first.
 */
/**
 * Whether a run row's probe may be scored or compared: a probe that passed. Since 0.2 a probe that a WHEA failed (or that was
 * stopped) keeps its per-core lines in `data.probe` too; those are evidence for the Ledger tab, not a measurement to score. Rows without a
 * `result` (imported from the old ledgers) count as before.
 */
export function scorableProbe(row: LedgerRow): boolean {
  const r = row.data?.result;
  return r === undefined || r === null || r === "pass";
}

export function pickProbe(runs: LedgerRow[], profile: string | null, kind: LoadKind | null = null): { pick: ProbePick | null; others: string[]; kinds: LoadKind[] } {
  const others: string[] = [];
  const kinds: LoadKind[] = [];
  let pick: ProbePick | null = null;
  for (const row of runs) {
    if (row.kind !== "run" || !scorableProbe(row)) continue;
    const probe = parseProbe(row.data?.probe);
    if (!probe) continue;
    if (profile === null || row.profile === profile) {
      const k = loadKindOf(probe);
      if (!kinds.includes(k)) kinds.push(k);
      if (!pick && (kind === null || k === kind)) pick = { row, probe };
    } else if (row.profile && !others.includes(row.profile)) others.push(row.profile);
  }
  return { pick, others, kinds };
}

const isWheaText = (s: unknown): boolean => typeof s === "string" && /whea/i.test(s);

/** WHEA and failed-test events that name a core, from this boot, the last boot and the ledger, each counted once. */
export function collectErrors(cur: CbEvent[], prev: CbEvent[], ledger: LedgerRow[]): CoreError[] {
  const seen = new Set<string>();
  const out: CoreError[] = [];
  const add = (core: unknown, kind: CoreError["kind"] | null, ts: string, profile: string | null) => {
    if (!isNum(core) || !kind) return;
    const key = `${core}|${kind}|${Math.round(epoch(ts) / 1000)}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ core, kind, ts, profile });
  };
  for (const e of [...cur, ...prev]) {
    const kind = e.kind === "whea_corrected" || e.kind === "whea_fatal" ? "whea" : e.kind === "test_fail" ? "test_fail" : null;
    add(e.core, kind, e.ts, e.profile);
  }
  for (const row of ledger) {
    if (row.kind !== "event") continue;
    const d = row.data ?? {};
    const k = typeof d.kind === "string" ? d.kind : "";
    const kind = k.startsWith("whea") || (!k && (isWheaText(d.title) || isWheaText(d.detail))) ? "whea" : k === "test_fail" ? "test_fail" : null;
    const ts = typeof d.ts === "string" ? d.ts : row.ts;
    add(d.core, kind, ts, typeof d.profile === "string" ? d.profile : row.profile);
  }
  return out.sort((a, b) => epoch(a.ts) - epoch(b.ts));
}

// ---------- the score ----------

/** The text of a core's suggestion, for the card and the detail: "2 steps: CO -25 to -27". */
export function suggestionText(c: Pick<CoreScore, "steps" | "co" | "suggestedCo">): string {
  const n = `${c.steps} step${c.steps === 1 ? "" : "s"}`;
  return c.co !== null && c.suggestedCo !== null ? `${n}: CO ${signed(c.co)} to ${signed(c.suggestedCo)}` : n;
}

export function scoreCores(input: ScoreInput): CoreScore[] {
  const { probe, co, errors, profile } = input;
  const probeCores = new Map<number, ProbeCore>();
  for (const c of probe?.cores ?? []) if (c.samples === undefined || c.samples > 0) probeCores.set(c.core, c);
  const count = Math.max(input.coreCount, co?.length ?? 0, ...[...probeCores.keys()].map((k) => k + 1), 0);
  const ccdCount = Math.max(1, input.ccdCount);
  const ccd = (core: number) => ccdOf(core, count, ccdCount);
  const errorsOf = (core: number) => errors.filter((e) => e.core === core);

  // per CCD: the median effective clock (to tell which cores ran at the same clock), the floor, and the deepest CO
  const medianEff = new Map<number, number>();
  const floors = new Map<number, CcdFloor>();
  const medianOf = (pick: (c: ProbeCore) => number | undefined, k: number): number | null => {
    const xs: number[] = [];
    for (const [core, c] of probeCores) {
      const v = pick(c);
      if (ccd(core) === k && isNum(v)) xs.push(v);
    }
    return xs.length >= MIN_PEERS ? median(xs) : null;
  };
  /** Did this core run at the clock of its CCD (and not stretch)? Only such cores set the floor. */
  const comparable = (core: number, pc: ProbeCore): boolean => {
    const m = medianEff.get(ccd(core));
    if (m !== undefined && isNum(pc.eff_mhz) && m - pc.eff_mhz > SAME_CLOCK_MHZ) return false;
    return !probeStretch(pc).stretching;
  };
  for (let k = 0; k < ccdCount; k++) {
    const m = medianOf((c) => c.eff_mhz, k);
    if (m !== null) medianEff.set(k, m);
  }
  for (let k = 0; k < ccdCount; k++) {
    const withVid = [...probeCores].filter(([core, c]) => ccd(core) === k && isNum(c.vid_v)) as [number, ProbeCore][];
    if (withVid.length < MIN_PEERS) continue;
    const edge = withVid.filter(([core]) => errorsOf(core).length > 0).sort((a, b) => a[1].vid_v! - b[1].vid_v!)[0];
    if (edge) {
      floors.set(k, { ccd: k, vid: edge[1].vid_v!, core: edge[0], edge: true });
      continue;
    }
    const low = withVid.filter(([core, c]) => comparable(core, c)).sort((a, b) => a[1].vid_v! - b[1].vid_v!)[0];
    if (low) floors.set(k, { ccd: k, vid: low[1].vid_v!, core: low[0], edge: false });
  }

  // Deepest (most negative) CO of each CCD.
  const deepest = new Map<number, number>();
  if (co) co.forEach((v, core) => isNum(v) && deepest.set(ccd(core), Math.min(deepest.get(ccd(core)) ?? Infinity, v)));

  const out: CoreScore[] = [];
  for (let core = 0; core < count; core++) {
    const k = ccd(core);
    const pc = probeCores.get(core) ?? null;
    const coV = co && isNum(co[core]) ? co[core] : null;
    const mine = errorsOf(core);
    const lastErr = mine.length ? mine[mine.length - 1] : null;
    const whea = mine.filter((e) => e.kind === "whea").length;
    const testFail = mine.length - whea;
    const floor = floors.get(k) ?? null;

    const reasons: Reason[] = [];
    const notes: Reason[] = [];
    let gapPct: number | null = null;
    let stretching = false;
    let marginMv: number | null = null;
    let notComparable = false;
    let wantSteps: Steps = 0;
    let steps: Steps = 0;
    let suggestedCo: number | null = null;
    let paced = false;
    let score: number | null = null;
    const vid = pc && isNum(pc.vid_v) ? pc.vid_v : null;
    const vidMissing = pc !== null && vid === null;

    if (pc) {
      const st = probeStretch(pc);
      gapPct = st.gapPct;
      stretching = st.stretching;
      if (st.stretching && st.gapPct !== null) {
        reasons.push({ tone: "bad", rank: 9, text: `Clock stretching: the effective clock is ${st.gapPct.toFixed(1)} % below the reported clock with both threads at ${f0(pc.usage_min_pct ?? 0)} % usage or more: its VID was not asked at Fmax` });
      } else if (st.gapPct !== null && !st.judged) {
        notes.push(
          isNum(pc.usage_min_pct)
            ? { tone: "info", rank: 0, text: `The less busy thread was at ${f0(pc.usage_min_pct)} % usage: the clock gap is only judged when both threads are at ${STRETCH_USAGE_PCT} % or more` }
            : { tone: "info", rank: 0.1, text: "Clock gap not judged: can't judge with one thread idle (this probe has no usage for the less busy thread; run it again)" },
        );
      }
      if (vidMissing) notes.push({ tone: "info", rank: 0.3, text: VID_MISSING_TEXT });
      notComparable = !stretching && !comparable(core, pc);
    }

    // the margin over the floor, and what it asks for
    if (pc && vid !== null && floor) {
      if (notComparable) {
        const m = medianEff.get(k);
        reasons.push({ tone: "bad", rank: 8, text: `Not at the same clock: ${f0(pc.eff_mhz!)} MHz against the CCD${k} median ${m === undefined ? "" : f0(m)} MHz. Its VID was asked at another clock and is not compared` });
      } else {
        marginMv = vidMv(vid, floor.vid);
        wantSteps = stepsForMargin(marginMv);
      }
    } else if (pc && vid !== null && !floor) {
      notes.push({ tone: "info", rank: 0.2, text: `Fewer than ${MIN_PEERS} cores of CCD${k} have a VID in this probe: no floor to compare with` });
    }

    // the pace: never more than PAST_DEEPEST_STEPS deeper than the CCD's deepest CO
    const dk = deepest.get(k);
    steps = wantSteps;
    if (coV !== null && dk !== undefined && wantSteps > 0) {
      const room = Math.max(0, coV - (dk - PAST_DEEPEST_STEPS));
      if (room < wantSteps) {
        steps = room as Steps;
        paced = true;
      }
    }

    // score
    if (marginMv !== null && pc) {
      const mEff = medianEff.get(k);
      const effAdv = isNum(pc.eff_mhz) && mEff !== undefined ? clamp((pc.eff_mhz - mEff) / SCALE.effMhz, -1, 1) : 0;
      const mPw = medianOf((c) => c.power_w, k);
      const pwAdv = isNum(pc.power_w) && mPw !== null ? clamp(-(pc.power_w - mPw) / SCALE.powerW, -1, 1) : 0;
      const marginTerm = clamp(marginMv / SCORE_FULL_MV, 0, 1);
      score = Math.round(clamp(100 * (WEIGHT.margin * marginTerm + WEIGHT.eff * (0.5 + 0.5 * effAdv) + WEIGHT.power * (0.5 + 0.5 * pwAdv)), 0, 100));
      if (isNum(pc.eff_mhz) && mEff !== undefined) {
        const d = pc.eff_mhz - mEff;
        reasons.push({ tone: "info", rank: 1, text: `Effective clock ${f0(pc.eff_mhz)} MHz, ${Math.abs(d) < 5 ? "level with" : `${f0(Math.abs(d))} MHz ${d >= 0 ? "above" : "below"}`} the CCD${k} median (${f0(mEff)})` });
      }
      if (isNum(pc.power_w) && mPw !== null) {
        const d = pc.power_w - mPw;
        reasons.push({ tone: "info", rank: 0.9, text: `Power ${pc.power_w.toFixed(1)} W, ${Math.abs(d) < 0.05 ? "level with" : `${Math.abs(d).toFixed(1)} W ${d <= 0 ? "below" : "above"}`} the CCD${k} median (${mPw.toFixed(1)} W)` });
      }
    }

    // the label
    let label: HeadroomLabel;
    if (mine.length) label = "hold";
    else if (stretching) label = "hold";
    else if (marginMv === null) label = "nodata";
    else label = wantSteps > 0 ? "candidate" : "hold";
    if (label !== "candidate") {
      steps = 0;
      suggestedCo = null;
    }
    if (label === "candidate" && coV !== null) suggestedCo = coV - steps;

    // reasons about the margin and the suggestion
    if (marginMv !== null && floor && vid !== null) {
      const edgeWhy = floor.edge ? `${errorsOf(floor.core).some((e) => e.kind === "whea") ? "WHEA history" : "a failed test"} on core ${floor.core}: the known edge` : `core ${floor.core}, the lowest VID of the CCD`;
      const where = `the CCD${k} floor (${f3(floor.vid)} V, ${edgeWhy})`;
      const roundedSteps = stepsForMargin(marginMv) !== (marginMv >= STEP2_MV ? 2 : marginMv >= STEP1_MV ? 1 : 0);
      const counts = roundedSteps ? ` (counts as ${roundTo(marginMv, MARGIN_ROUND_MV)} mV: margins are rounded to ${MARGIN_ROUND_MV} mV)` : "";
      let text: string;
      let tone: ReasonTone;
      if (core === floor.core) {
        text = `This core is the CCD${k} floor (${f3(vid)} V${floor.edge ? ", it has error history: the known edge" : ", the lowest VID of the CCD"}): it asks for the least voltage at this clock, so it is the closest to its edge`;
        tone = "bad";
      } else if (marginMv < 0) {
        text = `VID ${f3(vid)} V is ${-marginMv} mV UNDER ${where}: it already asks for less than the voltage a fault was seen at`;
        tone = "bad";
      } else {
        text = `VID ${f3(vid)} V is ${mv(marginMv)} mV over ${where}${counts}`;
        // a margin that error history or stretching overrules is not "in its favour"
        tone = wantSteps > 0 ? (mine.length || stretching ? "info" : "good") : "bad";
      }
      reasons.push({ tone, rank: 7, text });
    }
    if (label === "candidate") {
      let text = `Suggestion: ${suggestionText({ steps, co: coV, suggestedCo })}`;
      if (coV === null) text += " (the CO now is not readable)";
      if (paced && dk !== undefined) text += `. The margin asks for ${wantSteps}, but CCD${k}'s deepest CO is ${signed(dk)} and a suggestion stops ${PAST_DEEPEST_STEPS === 1 ? "one step" : `${PAST_DEEPEST_STEPS} steps`} past it`;
      reasons.push({ tone: "good", rank: 6, text });
    } else if (label === "hold" && !mine.length && !stretching && marginMv !== null && marginMv >= 0) {
      reasons.push({ tone: "bad", rank: 6, text: `Hold: under ${STEP1_MV} mV over the floor, so this core is already near the edge of its CCD` });
    }

    // error history: always wins
    if (mine.length) {
      const what = whea && testFail ? `${whea} WHEA and ${testFail} failed test(s)` : whea ? `${whea} WHEA error${whea > 1 ? "s" : ""}` : `${testFail} failed test${testFail > 1 ? "s" : ""}`;
      const lp = lastErr!.profile;
      const wherePro = !lp ? "" : profile && lp !== profile ? ` on ${lp}, not the current profile (${profile}): still counted, re-test to clear it` : ` on ${lp}`;
      reasons.push({ tone: "bad", rank: 10, text: `${what} on this core, last ${dayTime(lastErr!.ts)}${wherePro}: hold, whatever the margin says` });
    }

    if (label === "nodata") {
      reasons.push({
        tone: "info",
        rank: 1.5,
        text: !pc ? (probe ? "This core is not in the probe" : "No probe yet") : vidMissing ? "Without a VID nothing ranks the cores: the clock and power read the same on every core at Fmax" : "Too few usable numbers in the probe for this core",
      });
    }
    reasons.push(...notes);

    reasons.sort((a, b) => b.rank - a.rank);
    out.push({
      core,
      ccd: k,
      label,
      score,
      marginMv,
      floor,
      steps,
      suggestedCo,
      paced,
      vidMissing,
      reasons: reasons.slice(0, MAX_REASONS),
      notes: notes.map((n) => n.text),
      errors: { count: mine.length, whea, testFail, last: lastErr },
      co: coV,
      stretching,
      probe: pc,
      gapPct,
    });
  }
  return out;
}

export const LABEL_TEXT: Record<HeadroomLabel, string> = { candidate: "candidate", hold: "hold", nodata: "no data" };

/** The margin as the core card shows it: "+40 mV over floor", "at the floor", "12 mV under the edge", "no VID". */
export function marginText(c: Pick<CoreScore, "core" | "marginMv" | "floor" | "vidMissing" | "probe">): string {
  if (c.marginMv === null) return c.vidMissing ? "no VID" : c.probe ? "not compared" : "no data";
  if (c.floor && c.floor.core === c.core) return "the floor";
  if (c.marginMv < 0) return `${-c.marginMv} mV under the edge`;
  return `${mv(c.marginMv)} mV over floor`;
}
