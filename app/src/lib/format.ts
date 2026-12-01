export const fx = (x: number, d: number): string => x.toFixed(d);

const GIB = 1024 * 1024 * 1024;
/** Bytes as GiB (the UI labels this "GB", as the mockup does: 63.1 for 64 GB of RAM). */
export const gib = (bytes: number): number => bytes / GIB;

export const signed = (n: number): string => (n > 0 ? "+" : "") + String(n);

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const p2 = (n: number): string => String(n).padStart(2, "0");

function parse(ts: string | null | undefined): Date | null {
  if (!ts) return null;
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? null : d;
}

/** HH:MM:SS in local time. */
export function clockTime(ts: string | null | undefined): string {
  const d = parse(ts);
  return d ? `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}` : "unknown time";
}

/** HH:MM in local time. */
export function shortTime(ts: string | null | undefined): string {
  const d = parse(ts);
  return d ? `${p2(d.getHours())}:${p2(d.getMinutes())}` : "unknown time";
}

/** "30 Nov 22:18" in local time. */
export function dayTime(ts: string | null | undefined): string {
  const d = parse(ts);
  return d ? `${d.getDate()} ${MONTHS[d.getMonth()]} ${p2(d.getHours())}:${p2(d.getMinutes())}` : "unknown time";
}

/** Milliseconds since the epoch for an RFC 3339 string; 0 when it cannot be parsed. */
export const epoch = (ts: string | null | undefined): number => {
  const t = ts ? Date.parse(ts) : NaN;
  return Number.isNaN(t) ? 0 : t;
};

/** Newest first. Compares real times: offsets differ between rows, so string order is wrong. */
export function newestFirst<T extends { ts: string }>(rows: T[]): T[] {
  return [...rows].sort((a, b) => epoch(b.ts) - epoch(a.ts));
}

/** MHz to a GHz string with 2 decimals. */
export const ghz = (mhz: number): string => (mhz / 1000).toFixed(2);

const MIB = 1024 * 1024;
const TIB = GIB * 1024;

/** Unit for a throughput axis: pick it from the largest value so the tick labels stay short. */
export function rateUnit(maxBytesPerSec: number): { div: number; unit: string } {
  if (maxBytesPerSec >= GIB) return { div: GIB, unit: "GB/s" };
  if (maxBytesPerSec >= MIB) return { div: MIB, unit: "MB/s" };
  return { div: 1024, unit: "KB/s" };
}

/** "412 MB/s", "1.20 GB/s", "35 KB/s", "0 KB/s". Same 1024 base the UI uses for GB elsewhere. */
export function rateText(bytesPerSec: number): string {
  if (bytesPerSec >= GIB) return `${(bytesPerSec / GIB).toFixed(2)} GB/s`;
  if (bytesPerSec >= 100 * MIB) return `${Math.round(bytesPerSec / MIB)} MB/s`;
  if (bytesPerSec >= MIB) return `${(bytesPerSec / MIB).toFixed(1)} MB/s`;
  return `${Math.round(bytesPerSec / 1024)} KB/s`;
}

/** Lifetime totals: "812 GB", "31.2 TB". */
export function bytesText(bytes: number): string {
  if (bytes >= TIB) return `${(bytes / TIB).toFixed(bytes >= 10 * TIB ? 1 : 2)} TB`;
  if (bytes >= GIB) return `${Math.round(bytes / GIB)} GB`;
  return `${Math.round(bytes / MIB)} MB`;
}

/** Axis label for "this long before the newest sample": now, -30 s, -2 min. */
export function agoText(ms: number): string {
  const s = Math.round(Math.abs(ms) / 1000);
  if (s === 0) return "now";
  if (s < 60) return `-${s} s`;
  if (s % 60 === 0) return `-${s / 60} min`;
  return `-${Math.floor(s / 60)}:${p2(s % 60)}`;
}
