// Probe compare: this probe against the previous one, per core, so a CO change can be read off the sensors.
//
// For each core: the change in VID (mV), the change in CO (read from the ledger's profile rows, `data.co`, of the two probes' profiles), the
// VID dropped per CO step (mV per step), the change in power, and whether clock stretching appeared. A core whose VID barely drops per step
// is flagged "near the end of CO": more negative counts there no longer lower the voltage the core asks for, and the next steps are where
// instability is likely to come from.
//
// Only probes of the SAME load kind are compared (a low-load VID and a spin VID are different measurements). The previous probe is the next
// older one of that kind, whatever its profile; a probe of the same profile is a repeat (no CO change, so no mV per step) and shows how much
// a probe repeats by. Pure logic: the store's ledger rows in, rows out.

import { epoch } from "./format";
import { loadKindOf, median, probeStretch, vidMv, type LoadKind, type ProbePick, parseProbe, scorableProbe } from "./score";
import type { LedgerRow, ProbeCore } from "./types";

/** A core whose VID drops by less than this many mV per CO step (going deeper) is near the end of its CO ... */
export const NEAR_END_MV_PER_STEP = 1.5;
/** ... and so is one that drops by less than this fraction of what the median core drops per step. */
export const NEAR_END_FRACTION = 0.4;
/** The median needs this many cores with a value to be worth comparing with. */
export const NEAR_END_MIN_PEERS = 3;

export type StretchChange = "appeared" | "cleared" | "both" | "none" | "unjudged";

export interface CompareRow {
  core: number;
  coPrev: number | null;
  coCur: number | null;
  /** CO now minus CO before (negative: deeper). */
  dCo: number | null;
  vidPrev: number | null;
  vidCur: number | null;
  /** VID now minus VID before, whole mV (negative: it dropped). */
  dVidMv: number | null;
  /** mV the VID dropped per CO step deeper (negative: it rose). Null when the CO did not change or a number is missing. */
  mvPerStep: number | null;
  dPowerW: number | null;
  stretch: StretchChange;
  /** The VID barely drops per step: near the end of CO. */
  nearEnd: boolean;
}

export interface ProbeRef {
  /** The ledger row id. */
  id: string;
  ts: string;
  profile: string | null;
  kind: LoadKind;
}

export interface Comparison {
  cur: ProbeRef;
  prev: ProbeRef;
  kind: LoadKind;
  /** Both probes are of the same profile: no CO change, so this is a repeat. */
  sameProfile: boolean;
  /** Both CO lists were found. */
  coKnown: boolean;
  rows: CompareRow[];
  /** Median mV per step over the cores that have one. */
  medianMvPerStep: number | null;
  nearEnd: number[];
  stretchAppeared: number[];
  notes: string[];
}

const isNum = (x: unknown): x is number => typeof x === "number" && Number.isFinite(x);

/** The CO list of a profile from the ledger's profile rows (`id` or `profile` equal to the name; the newest row of that name). */
export function profileCo(profiles: LedgerRow[], name: string | null | undefined): number[] | null {
  if (!name) return null;
  let best: LedgerRow | null = null;
  for (const r of profiles) {
    if (r.kind !== "profile" || (r.id !== name && r.profile !== name)) continue;
    if (!Array.isArray(r.data?.co)) continue;
    if (!best || epoch(r.ts) > epoch(best.ts)) best = r;
  }
  const co = best?.data.co as unknown[] | undefined;
  return co && co.every(isNum) ? (co as number[]) : null;
}

export const refOf = (p: ProbePick): ProbeRef => ({ id: p.row.id, ts: p.row.ts, profile: p.row.profile ?? p.probe.profile ?? null, kind: loadKindOf(p.probe) });

/**
 * The probes older than `cur`, newest first, of the same load kind (any profile): what "the previous probe" can be. The first is the default.
 * `runs` are the ledger's run rows; rows without a probe are skipped.
 */
export function previousProbes(runs: LedgerRow[], cur: ProbePick): ProbePick[] {
  const kind = loadKindOf(cur.probe);
  const t = epoch(cur.row.ts);
  const out: ProbePick[] = [];
  for (const row of runs) {
    if (row.kind !== "run" || row.id === cur.row.id || !scorableProbe(row)) continue;
    const probe = parseProbe(row.data?.probe);
    if (!probe || loadKindOf(probe) !== kind) continue;
    if (epoch(row.ts) >= t) continue;
    out.push({ row, probe });
  }
  return out.sort((a, b) => epoch(b.row.ts) - epoch(a.row.ts));
}

function stretchChange(prev: ProbeCore | undefined, cur: ProbeCore | undefined): StretchChange {
  if (!prev || !cur) return "unjudged";
  const a = probeStretch(prev);
  const b = probeStretch(cur);
  if (!a.judged || !b.judged) return "unjudged";
  if (a.stretching && b.stretching) return "both";
  if (b.stretching) return "appeared";
  if (a.stretching) return "cleared";
  return "none";
}

export function compareProbes(cur: ProbePick, prev: ProbePick, curCo: number[] | null, prevCo: number[] | null): Comparison {
  const curRef = refOf(cur);
  const prevRef = refOf(prev);
  const notes: string[] = [];
  const sameProfile = curRef.profile !== null && curRef.profile === prevRef.profile;
  const coKnown = curCo !== null && prevCo !== null;
  if (curRef.kind !== prevRef.kind) notes.push(`These probes ran different loads (${prevRef.kind} and ${curRef.kind}): their numbers do not compare`);
  if (sameProfile) notes.push(`Both probes are on ${curRef.profile}: no CO changed, so this shows how much a probe repeats, not what a CO step does`);
  else if (!coKnown) notes.push(`The CO of ${[!curCo ? curRef.profile ?? "the new probe's profile" : null, !prevCo ? prevRef.profile ?? "the old probe's profile" : null].filter(Boolean).join(" and ")} is not in the ledger: no mV per step`);

  const byCore = (p: ProbePick) => new Map(p.probe.cores.filter((c) => c.samples === undefined || c.samples > 0).map((c) => [c.core, c] as const));
  const a = byCore(prev);
  const b = byCore(cur);
  const cores = [...new Set([...a.keys(), ...b.keys()])].sort((x, y) => x - y);

  const rows: CompareRow[] = cores.map((core) => {
    const pc = a.get(core);
    const cc = b.get(core);
    const coPrev = prevCo && isNum(prevCo[core]) ? prevCo[core] : null;
    const coCur = curCo && isNum(curCo[core]) ? curCo[core] : null;
    const dCo = coPrev !== null && coCur !== null ? coCur - coPrev : null;
    const vidPrev = pc && isNum(pc.vid_v) ? pc.vid_v : null;
    const vidCur = cc && isNum(cc.vid_v) ? cc.vid_v : null;
    const dVidMv = vidPrev !== null && vidCur !== null ? vidMv(vidCur, vidPrev) : null;
    // both go the same way when a deeper CO lowers the voltage (VID -8 mV over -2 steps = 4 mV per step); a VID that ROSE over deeper steps is negative
    const mvPerStep = dVidMv !== null && dCo !== null && dCo !== 0 ? dVidMv / dCo : null;
    const dPowerW = pc && cc && isNum(pc.power_w) && isNum(cc.power_w) ? Math.round((cc.power_w - pc.power_w) * 10) / 10 : null;
    return { core, coPrev, coCur, dCo, vidPrev, vidCur, dVidMv, mvPerStep, dPowerW, stretch: stretchChange(pc, cc), nearEnd: false };
  });

  // "near the end of CO": only cores that went deeper and have a number; against the absolute line and the median of the deeper ones
  const deeper = rows.filter((r) => r.mvPerStep !== null && r.dCo !== null && r.dCo < 0);
  const med = deeper.length >= NEAR_END_MIN_PEERS ? median(deeper.map((r) => r.mvPerStep!)) : null;
  const line = Math.max(NEAR_END_MV_PER_STEP, med !== null && med > 0 ? NEAR_END_FRACTION * med : 0);
  for (const r of deeper) r.nearEnd = r.mvPerStep! < line;
  if (deeper.length && med !== null && med < NEAR_END_MV_PER_STEP * 2) notes.push(`The median core drops only ${med.toFixed(1)} mV per CO step: the whole chip may be near the end of CO, or the VID readings are too coarse to see single steps`);

  const allPer = rows.filter((r) => r.mvPerStep !== null).map((r) => r.mvPerStep!);
  return {
    cur: curRef,
    prev: prevRef,
    kind: curRef.kind,
    sameProfile,
    coKnown,
    rows,
    medianMvPerStep: allPer.length >= NEAR_END_MIN_PEERS ? median(allPer) : null,
    nearEnd: rows.filter((r) => r.nearEnd).map((r) => r.core),
    stretchAppeared: rows.filter((r) => r.stretch === "appeared").map((r) => r.core),
    notes,
  };
}

/** "−2" / "+1" / "0" with a true minus sign for the table. */
export const stepText = (n: number | null): string => (n === null ? "–" : n === 0 ? "0" : n < 0 ? `−${-n}` : `+${n}`);
