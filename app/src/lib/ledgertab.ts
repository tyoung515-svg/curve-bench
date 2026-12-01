// The Ledger tab's reading of the rows: filters, one-line summaries, the WHEA lines that belong to a run, export. Pure (ledgertab.test.ts).

import { epoch } from "./format";
import { isMemory, isRetag, profileName, taggedProfile, type Retag } from "./ledgerview";
import type { LedgerRow } from "./types";

export interface LedgerFilter {
  kind: "" | "run" | "event" | "profile";
  /** A profile name ("C14", "M1"); a retagged run counts under its corrected profile. Empty = all. */
  profile: string;
  domain: "" | "cpu" | "memory";
  /** Local dates, YYYY-MM-DD, inclusive. Empty = open. */
  from: string;
  to: string;
}

export const NO_FILTER: LedgerFilter = { kind: "", profile: "", domain: "", from: "", to: "" };

const dayStart = (d: string): number => new Date(`${d}T00:00:00`).getTime();

/** The profile a row belongs to for filtering: a profile row's name, a run's corrected tag, otherwise the row's own tag. */
export function rowProfile(r: LedgerRow, retags: Map<string, Retag>): string | null {
  if (r.kind === "profile") return profileName(r);
  return taggedProfile(r, retags);
}

export function filterRows(rows: LedgerRow[], f: LedgerFilter, retags: Map<string, Retag>): LedgerRow[] {
  const lo = f.from ? dayStart(f.from) : -Infinity;
  const hi = f.to ? dayStart(f.to) + 86_400_000 : Infinity;
  return rows
    .filter((r) => {
      if (f.kind && r.kind !== f.kind) return false;
      if (f.domain === "memory" && !isMemory(r)) return false;
      if (f.domain === "cpu" && isMemory(r)) return false;
      if (f.profile && rowProfile(r, retags) !== f.profile) return false;
      const t = epoch(r.ts);
      return t >= lo && t < hi;
    })
    .sort((a, b) => epoch(b.ts) - epoch(a.ts));
}

/** Profile names seen in the rows, for the filter's list: CPU names first, then memory boots, each in natural order. */
export function profileNames(rows: LedgerRow[], retags: Map<string, Retag>): string[] {
  const set = new Set<string>();
  for (const r of rows) {
    const p = rowProfile(r, retags);
    if (p) set.add(p);
  }
  const nat = (a: string, b: string) => a.localeCompare(b, undefined, { numeric: true });
  const all = [...set];
  return [...all.filter((p) => !/^M\d+$/.test(p)).sort(nat), ...all.filter((p) => /^M\d+$/.test(p)).sort(nat)];
}

const s = (x: unknown): string => (typeof x === "string" ? x : x == null ? "" : String(x));

/** WHEA events that fall in a run's window (started..ended, plus a minute after: the event log can lag). */
export function wheaFor(run: LedgerRow, events: LedgerRow[]): LedgerRow[] {
  if (run.kind !== "run") return [];
  const start = epoch(s(run.data.started));
  const end = epoch(s(run.data.ended)) || epoch(run.ts);
  if (!start || !end) return [];
  return events.filter((e) => {
    const k = s(e.data.kind);
    if (e.kind !== "event" || !k.startsWith("whea")) return false;
    const t = epoch(s(e.data.ts) || e.ts);
    return t >= start && t <= end + 60_000;
  });
}

export interface Summary {
  title: string;
  sub: string;
  /** ok | warn | fail | "" */
  level: string;
}

/** One line per row: what it is and how it ended. */
export function summarize(r: LedgerRow): Summary {
  const d = r.data;
  if (isRetag(r)) return { title: `Retag ${s(d.target)}`, sub: `${s(d.from) || "untagged"} → ${s(d.to)}${d.reason ? `: ${s(d.reason)}` : ""}`, level: "warn" };
  if (r.kind === "profile") {
    if (isMemory(r)) {
      const t = (d.t ?? {}) as Record<string, number>;
      const v = (d.v ?? {}) as Record<string, number>;
      const mm = Array.isArray(d.mismatch) ? d.mismatch.length : 0;
      return {
        title: `Memory boot ${profileName(r)}`,
        sub: `${s(d.rate)} MT/s · CL${s(t.cl)}-${s(t.trcd)}-${s(t.trp)}-${s(t.tras)} · VDD ${s(v.vdd)} V${mm ? ` · ${mm} differ from the plan` : ""}`,
        level: mm ? "warn" : "",
      };
    }
    const st = s(d.status);
    return { title: `Profile ${profileName(r)}${r.id !== profileName(r) ? ` (${r.id})` : ""}`, sub: [st, s(d.note ?? d.summary)].filter(Boolean).join(" · "), level: st === "planned" || st === "draft" ? "dim" : "" };
  }
  if (r.kind === "run") {
    const res = s(d.result);
    const lvl = res === "pass" ? "ok" : res === "fail" ? "fail" : "";
    if (isMemory(r)) {
      const pk = Object.values((d.dimm_peak_c ?? {}) as Record<string, number>);
      return {
        title: `${s(d.bench) || "Memory test"} on ${s(r.profile)}`,
        sub: `${res || "?"}${d.errors ? ` · ${s(d.errors)} error(s)` : ""}${d.minutes != null ? ` · ${s(d.minutes)} min` : ""}${pk.length ? ` · DIMM peak ${Math.max(...pk)} °C` : ""}`,
        level: lvl,
      };
    }
    const co = (d.co_check ?? null) as { status?: string } | null;
    const extra = co?.status === "differs" ? " · live CO differs from the profile" : "";
    return { title: `${s(d.bench) || s(d.test) || "Run"}`, sub: `${res || s(d.state) || "?"}${d.note ? ` · ${s(d.note)}` : ""}${extra}`, level: co?.status === "differs" && lvl !== "fail" ? "warn" : lvl };
  }
  // events: contract events (kind/level/title) or the web tool's boot events (t/text)
  if (d.title || d.kind) return { title: s(d.title) || s(d.kind), sub: s(d.detail), level: s(d.level) === "info" ? "" : s(d.level) };
  if (isMemory(r) && d.t === "kit") return { title: "Memory kit", sub: s((d.kit as Record<string, unknown> | undefined)?.part), level: "" };
  return { title: `${s(d.t) || "event"}${d.boot ? ` on ${s(d.boot)}` : ""}`, sub: s(d.text), level: ["whea", "crash", "fail", "memerr", "post"].includes(s(d.t)) ? "fail" : d.t === "pass" ? "ok" : "" };
}

/** The filtered rows as an export: the rows themselves plus what was filtered. */
export function exportJson(rows: LedgerRow[], f: LedgerFilter, at: string): string {
  return JSON.stringify({ exported_at: at, filter: f, count: rows.length, rows }, null, 2);
}
