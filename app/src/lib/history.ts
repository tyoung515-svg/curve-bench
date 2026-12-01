// Sensor history: a bounded buffer of every reading's value on one shared time axis.
//
// Immutable on purpose. pushSnapshot returns a new History and never touches the old one, so the
// store can hand `state.history` to React as an existing reference (see the note at the top of
// store.ts) and a component re-renders exactly when a new sample arrived.
//
// Memory is bounded twice: at most HISTORY_CAP samples per series, and a series whose samples have
// all fallen out (or never existed) is dropped, so ids that vanish do not pile up.

import type { Snapshot } from "./types";

/** ~10 minutes at the 1 Hz the app subscribes with. */
export const HISTORY_CAP = 600;

/** A gap longer than this between two samples breaks a drawn line (the helper was away). */
export const GAP_MS = 5000;

export interface History {
  /** Sample times in ms since the epoch, strictly increasing. */
  ts: number[];
  /** reading id -> values aligned with ts; null where that reading was absent in that sample. */
  series: Record<string, (number | null)[]>;
}

export const emptyHistory = (): History => ({ ts: [], series: {} });

/** Time of a snapshot in ms. Falls back to "one second after the last sample" when ts does not parse. */
function sampleTime(snapTs: string, last: number | undefined): number {
  let t = Date.parse(snapTs);
  if (!Number.isFinite(t)) t = last !== undefined ? last + 1000 : Date.now();
  // Two snapshots can carry the same second (the first read and the first notification).
  if (last !== undefined && t <= last) t = last + 1;
  return t;
}

export function pushSnapshot(h: History, snap: Snapshot, cap: number = HISTORY_CAP): History {
  const last = h.ts.length ? h.ts[h.ts.length - 1] : undefined;
  const t = sampleTime(snap.ts, last);
  const drop = Math.max(0, h.ts.length + 1 - cap);
  const ts = h.ts.slice(drop);
  ts.push(t);

  const present: Record<string, number> = {};
  for (const r of snap.readings) if (Number.isFinite(r.value)) present[r.id] = r.value;

  const series: Record<string, (number | null)[]> = {};
  for (const id of Object.keys(h.series)) {
    const arr = h.series[id].slice(drop);
    const v = id in present ? present[id] : null;
    arr.push(v);
    if (v === null && arr.every((x) => x === null)) continue;
    series[id] = arr;
  }
  for (const id of Object.keys(present)) {
    if (id in h.series) continue;
    const arr: (number | null)[] = new Array(ts.length - 1).fill(null);
    arr.push(present[id]);
    series[id] = arr;
  }
  return { ts, series };
}

/** A window onto a History: the samples of the last `rangeMs` (all of them when null). */
export interface HistoryView {
  ts: number[];
  /** Values of one reading over the window, or undefined when the reading has no sample in it. */
  values(id: string): (number | null)[] | undefined;
  /** Ids with at least one sample in the window, matching the pattern, ordered by the number in group 1. */
  ids(re: RegExp): string[];
}

export function viewOf(h: History, rangeMs: number | null): HistoryView {
  let from = 0;
  if (rangeMs !== null && h.ts.length) {
    const cut = h.ts[h.ts.length - 1] - rangeMs;
    while (from < h.ts.length - 1 && h.ts[from] < cut) from++;
  }
  const ts = from === 0 ? h.ts : h.ts.slice(from);
  const cache = new Map<string, (number | null)[] | undefined>();
  const values = (id: string): (number | null)[] | undefined => {
    if (cache.has(id)) return cache.get(id);
    const full = h.series[id];
    const v = full ? (from === 0 ? full : full.slice(from)) : undefined;
    const out = v && v.some((x) => x !== null) ? v : undefined;
    cache.set(id, out);
    return out;
  };
  const ids = (re: RegExp): string[] => {
    const hit: { id: string; n: number }[] = [];
    for (const id of Object.keys(h.series)) {
      const m = re.exec(id);
      if (m && values(id)) hit.push({ id, n: m[1] !== undefined && /^\d+$/.test(m[1]) ? Number(m[1]) : 0 });
    }
    return hit.sort((a, b) => a.n - b.n || a.id.localeCompare(b.id, undefined, { numeric: true })).map((x) => x.id);
  };
  return { ts, values, ids };
}

export interface SeriesSummary {
  min: number;
  max: number;
  last: number | null;
}

/** min / max over the non-null values and the newest value (null when the series ends in a gap). */
export function summarize(values: (number | null)[]): SeriesSummary | null {
  let min = Infinity;
  let max = -Infinity;
  for (const v of values) {
    if (v === null) continue;
    if (v < min) min = v;
    if (v > max) max = v;
  }
  if (min === Infinity) return null;
  return { min, max, last: values.length ? values[values.length - 1] : null };
}
