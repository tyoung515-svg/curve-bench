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
