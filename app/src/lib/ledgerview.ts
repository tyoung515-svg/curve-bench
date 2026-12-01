// Reading the ledger the way benchd does (crates/ledger/src/lib.rs, docs/CONTRACTS.md "Profile timeline", "Memory boots",
// "Retag corrections"): which profile row is in effect when, which memory boot is, and the corrections that retag a run.
// Pure functions, so the Ledger tab, the Memory tab and the top bar agree with the helper.

import { epoch } from "./format";
import type { LedgerRow } from "./types";

/** Profile statuses that mean "written down, never entered in BIOS". */
export const NOT_IN_EFFECT = ["draft", "planned"];

export const isMemory = (r: LedgerRow): boolean => r.data?.domain === "memory";

const str = (x: unknown): string | null => (typeof x === "string" && x.trim() ? x : null);

/** The name a profile row stands for: `profile`, else `data.name`, else the row id ("C12-r2" is a revision of "C12"). */
export function profileName(r: LedgerRow): string {
  return str(r.profile) ?? str(r.data?.name) ?? r.id;
}

/** When a profile row took effect (ms): `data.public.when_ts`, else `data.enteredAt`, else the row's ts. NaN when none parses. */
export function effectiveAt(r: LedgerRow): number {
  const pub = r.data?.public as Record<string, unknown> | undefined;
  for (const x of [pub?.when_ts, r.data?.enteredAt, r.ts]) {
    const s = str(x);
    if (s) {
      const t = epoch(s);
      if (Number.isFinite(t) && t > 0) return t;
    }
  }
  return Number.NaN;
}

const notInEffect = (r: LedgerRow): boolean => NOT_IN_EFFECT.includes(String(r.data?.status ?? ""));

export interface TimelineEntry {
  at: number;
  name: string;
  row: LedgerRow;
}

function timeline(rows: LedgerRow[], memory: boolean): TimelineEntry[] {
  const out: TimelineEntry[] = [];
  for (const r of rows) {
    if (r.kind !== "profile" || notInEffect(r) || isMemory(r) !== memory) continue;
    const at = effectiveAt(r);
    if (Number.isFinite(at)) out.push({ at, name: profileName(r), row: r });
  }
  return out.sort((a, b) => a.at - b.at);
}

/** CPU profiles in effect, oldest first: no drafts, no planned rows, no memory boots. */
export const cpuTimeline = (rows: LedgerRow[]): TimelineEntry[] => timeline(rows, false);
/** Memory boots (M0, M1...), oldest first. */
export const memoryTimeline = (rows: LedgerRow[]): TimelineEntry[] => timeline(rows, true);

/** The entry in effect at `t` (ms): the newest one that took effect at or before it. */
export function inEffectAt(tl: TimelineEntry[], t: number): TimelineEntry | null {
  let best: TimelineEntry | null = null;
  for (const e of tl) if (e.at <= t && (!best || e.at >= best.at)) best = e;
  return best;
}

export interface Retag {
  to: string;
  from: string | null;
  reason: string;
  row: LedgerRow;
}

export const isRetag = (r: LedgerRow): boolean => r.kind === "event" && r.data?.correction === "retag";

/** Run id -> its newest retag correction (by ts; for equal ts the later one in `rows` order wins). */
export function retagsOf(rows: LedgerRow[]): Map<string, Retag> {
  const out = new Map<string, Retag>();
  const list = rows.filter(isRetag).sort((a, b) => epoch(a.ts) - epoch(b.ts));
  for (const r of list) {
    const target = str(r.data.target);
    const to = str(r.data.to);
    if (target && to) out.set(target, { to, from: str(r.data.from), reason: str(r.data.reason) ?? "", row: r });
  }
  return out;
}

/** The profile a row is tagged with once corrections are applied. */
export function taggedProfile(r: LedgerRow, retags: Map<string, Retag>): string | null {
  return retags.get(r.id)?.to ?? r.profile ?? null;
}
