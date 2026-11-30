import type { Reading, Snapshot, Stat } from "./types";

export type Index = Record<string, Reading>;

export function indexReadings(s: Snapshot | null | undefined): Index {
  const ix: Index = {};
  if (s) for (const r of s.readings) ix[r.id] = r;
  return ix;
}

export const val = (ix: Index, id: string): number | undefined => ix[id]?.value;

function collect(ix: Index, re: RegExp): string[] {
  const out: string[] = [];
  for (const id of Object.keys(ix)) {
    const m = re.exec(id);
    if (m) out.push(m[1]);
  }
  return out;
}

const numeric = (a: string, b: string): number => Number(a) - Number(b);

/** Core numbers that report a clock or a usage, ascending. */
export function coreNumbers(ix: Index): number[] {
  const set = new Set<string>([...collect(ix, /^cpu\.core\.(\d+)\.clock$/), ...collect(ix, /^cpu\.core\.(\d+)\.usage$/)]);
  return [...set].sort(numeric).map(Number);
}
export const ccdNumbers = (ix: Index): number[] => collect(ix, /^cpu\.ccd(\d+)\.temp$/).sort(numeric).map(Number);
export const gpuNumbers = (ix: Index): number[] => {
  const set = new Set<string>(collect(ix, /^gpu\.(\d+)\./));
  return [...set].sort(numeric).map(Number);
};
export const driveNumbers = (ix: Index): number[] => collect(ix, /^drive\.(\d+)\.temp$/).sort(numeric).map(Number);
export const dimmSlots = (ix: Index): string[] => collect(ix, /^mem\.dimm\.([^.]+)\.temp$/).sort();
export const fanKeys = (ix: Index): string[] => {
  const set = new Set<string>([...collect(ix, /^fan\.([^.]+)\.rpm$/), ...collect(ix, /^fan\.([^.]+)\.duty$/)]);
  // CPU fan and pump first, then the rest in natural order
  const order = ["cpu", "pump"];
  return [...set].sort((a, b) => {
    const ia = order.indexOf(a);
    const ib = order.indexOf(b);
    if (ia !== -1 || ib !== -1) return (ia === -1 ? 99 : ia) - (ib === -1 ? 99 : ib);
    return a.localeCompare(b, undefined, { numeric: true });
  });
};

/** "min / avg / max" for a stat, or dashes while nothing was collected. */
export function statText(st: Stat | undefined, digits: number, divisor = 1): string {
  if (!st || !st.n) return "– / – / –";
  return `${(st.min / divisor).toFixed(digits)} / ${(st.avg / divisor).toFixed(digits)} / ${(st.max / divisor).toFixed(digits)}`;
}

/** How far the effective clock is below the reported clock, in percent. */
export function clockGapPct(clockMhz: number, effMhz: number): number {
  return clockMhz > 0 ? ((clockMhz - effMhz) / clockMhz) * 100 : 0;
}

/** Clock stretching is only judged at full load: at light load the gap is idle time. */
export function isStretching(usagePct: number, gapPct: number): boolean {
  return usagePct >= 95 && gapPct >= 2;
}

export function fanName(ix: Index, key: string): string {
  const label = ix[`fan.${key}.rpm`]?.label ?? ix[`fan.${key}.duty`]?.label;
  if (label) return label.replace(/\s+duty$/i, "");
  return key === "cpu" ? "CPU fan" : key === "pump" ? "Pump" : key.replace(/^sys(\d+)$/, "Sys fan $1");
}
