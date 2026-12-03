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

/** A core's effective clock is only a fair test of clock stretching when BOTH of its threads are busy. */
export const STRETCH_USAGE_MIN_PCT = 95;
/** The gap (reported minus effective, % of reported) from which a fully loaded core counts as stretching. */
export const STRETCH_GAP_PCT = 2;

/**
 * Clock stretching is only judged on a core whose less busy thread is at 95 % or more (`usage_min`): LibreHardwareMonitor's effective clock
 * is the average of the core's two threads, so a core with one busy thread looks about 50 % "stretched" when it is not. With no `usage_min`
 * (an older helper, or a probe from before the fix) nothing can be said, so nothing is flagged.
 */
export function isStretching(usageMinPct: number | undefined, gapPct: number): boolean {
  return usageMinPct !== undefined && usageMinPct >= STRETCH_USAGE_MIN_PCT && gapPct >= STRETCH_GAP_PCT;
}

const SOURCE_NAMES = new Map([["hwinfo", "HWiNFO"], ["lhm", "LHM"], ["msr", "MSR"], ["pm_table", "SMU"]]);

/** "HWiNFO" / "LHM" / "MSR" (the helper's own APERF read) / "SMU" (the PM table) for a reading's `source`, or null when it has none. */
export function sourceName(source: string | undefined): string | null {
  return (source !== undefined && SOURCE_NAMES.get(source)) || null;
}

/** The source of the first of these readings that has one, e.g. all the per-core VIDs (they come from the same place). */
export function sourceOf(ix: Index, ids: string[]): string | null {
  for (const id of ids) {
    const s = sourceName(ix[id]?.source);
    if (s) return s;
  }
  return null;
}

export function fanName(ix: Index, key: string): string {
  const label = ix[`fan.${key}.rpm`]?.label ?? ix[`fan.${key}.duty`]?.label;
  if (label) return label.replace(/\s+duty$/i, "");
  return key === "cpu" ? "CPU fan" : key === "pump" ? "Pump" : key.replace(/^sys(\d+)$/, "Sys fan $1");
}

// ---------- 0.2: device names, GPUs, drives ----------

/** "AMD Ryzen 9 9950X 16-Core Processor" -> "Ryzen 9 9950X". Returns the input when nothing is left. */
export function cpuShortName(name: string | null | undefined): string {
  if (!name) return "";
  const out = name
    .replace(/\((?:R|TM)\)|[®™]/gi, "")
    .replace(/\s+\d+-Core\s+Processor/i, "")
    .replace(/\s+(?:w\/|with)\s+Radeon\s+Graphics/i, "")
    .replace(/\bProcessor\b/i, "")
    .replace(/^\s*AMD\s+/i, "")
    .replace(/\s+/g, " ")
    .trim();
  return out || name.trim();
}

/** CPU name for a tile label: the helper's system.info first, else the device name on a cpu reading. */
export function cpuLabel(sysName: string | null | undefined, ix: Index): string {
  const dev = ix["cpu.tctl"]?.device ?? Object.values(ix).find((r) => r.id.startsWith("cpu.") && r.device)?.device;
  return cpuShortName(sysName || dev);
}

export interface GpuInfo {
  i: number;
  name: string;
  integrated: boolean;
}

/** One entry per gpu.<i>; the name is the readings' device, the GPU is integrated when any of its readings says so. */
export function gpuList(ix: Index): GpuInfo[] {
  const byIndex = new Map<number, GpuInfo>();
  for (const r of Object.values(ix)) {
    const m = /^gpu\.(\d+)\./.exec(r.id);
    if (!m) continue;
    const i = Number(m[1]);
    const g = byIndex.get(i) ?? { i, name: "", integrated: false };
    if (r.device && !g.name) g.name = r.device;
    if (r.integrated === true) g.integrated = true;
    byIndex.set(i, g);
  }
  return [...byIndex.values()].sort((a, b) => a.i - b.i).map((g) => ({ ...g, name: g.name || `GPU ${g.i}` }));
}

/** The GPU that gets the VRAM row in the memory tile: the first discrete one, else the first. */
export function mainGpu(gpus: GpuInfo[]): GpuInfo | undefined {
  return gpus.find((g) => !g.integrated) ?? gpus[0];
}

export interface DriveInfo {
  /** drive.<i> (LibreHardwareMonitor storage: temperature, SMART totals) */
  i: number;
  name: string | null;
  label: string;
}
export interface DiskInfo {
  /** disk.<n> (Windows PhysicalDisk counters: rates, busy) */
  n: number;
  name: string | null;
  label: string;
}

export function driveList(ix: Index): DriveInfo[] {
  const set = new Set<string>([...collect(ix, /^drive\.(\d+)\./)]);
  return [...set].sort(numeric).map((s) => {
    const r = Object.values(ix).find((x) => x.id.startsWith(`drive.${s}.`) && x.device) ?? ix[`drive.${s}.temp`];
    const i = Number(s);
    return { i, name: r?.device ?? null, label: r?.device || ix[`drive.${s}.temp`]?.label || `Drive ${i}` };
  });
}

export function diskList(ix: Index): DiskInfo[] {
  const set = new Set<string>([...collect(ix, /^disk\.(\d+)\./)]);
  return [...set].sort(numeric).map((s) => {
    const r = Object.values(ix).find((x) => x.id.startsWith(`disk.${s}.`) && x.device);
    const n = Number(s);
    const any = ix[`disk.${s}.read_rate`] ?? ix[`disk.${s}.write_rate`] ?? ix[`disk.${s}.busy`];
    return { n, name: r?.device ?? null, label: r?.device || any?.label || `Disk ${n}` };
  });
}

export interface StorageEntry {
  key: string;
  name: string;
  drive: number | null;
  disk: number | null;
  /** The name is shared by several drives or disks, so the two numberings cannot be matched. */
  ambiguous: boolean;
}

/**
 * Pairs drive.<i> (temperatures, SMART totals) with disk.<n> (rates, busy) by the device NAME only,
 * never by index: the two numberings are not guaranteed to match (contract, 0.2). A name that is
 * carried by more than one drive or more than one disk cannot be paired, so those stay apart and
 * are flagged. Entries without a name stay apart as well.
 */
export function storageEntries(drives: DriveInfo[], disks: DiskInfo[]): StorageEntry[] {
  const count = (names: (string | null)[], n: string) => names.filter((x) => x === n).length;
  const dn = drives.map((d) => d.name);
  const kn = disks.map((d) => d.name);
  const out: StorageEntry[] = [];
  const usedDisk = new Set<number>();
  for (const d of drives) {
    const named = d.name !== null;
    const pair = named && count(dn, d.name!) === 1 && count(kn, d.name!) === 1 ? disks.find((k) => k.name === d.name) : undefined;
    if (pair) usedDisk.add(pair.n);
    const ambiguous = named && (count(dn, d.name!) > 1 || count(kn, d.name!) > 1);
    out.push({ key: `drive.${d.i}`, name: d.label, drive: d.i, disk: pair ? pair.n : null, ambiguous });
  }
  for (const k of disks) {
    if (usedDisk.has(k.n)) continue;
    const named = k.name !== null;
    out.push({ key: `disk.${k.n}`, name: k.label, drive: null, disk: k.n, ambiguous: named && (count(kn, k.name!) > 1 || count(dn, k.name!) > 0) });
  }
  return out;
}

/** Labels for rows that would otherwise read the same: appends the index only when a name repeats. */
export function distinctNames<T extends { label: string }>(items: T[], tag: (t: T) => string): string[] {
  return items.map((t) => (items.filter((o) => o.label === t.label).length > 1 ? `${t.label} (${tag(t)})` : t.label));
}
