// The overnight soaks on the Bench page: stop-time math, the params the form sends, and the readable parts of a summary.
// Pure functions (no React, no store), so they are tested in soak.test.ts. The helper does the same time math (crates/bench/src/soak.rs)
// and is the one that decides; this only shows the owner the answer before they press Run.

import type { LedgerRow, RunProgress, SoakLive, SoakSummary, TestDef } from "./types";

/** The longest soak and the shortest stop time the helper accepts (contract "Overnight soaks"). */
export const SOAK_MAX_HOURS = 16;
export const SOAK_MIN_MINUTES = 10;

/** "HH:MM" (24 h) to hour and minute, or null. */
export function parseHhmm(s: string): { h: number; m: number } | null {
  const mt = /^\s*(\d{1,2}):(\d{2})\s*$/.exec(s);
  if (!mt) return null;
  const h = Number(mt[1]);
  const m = Number(mt[2]);
  return h < 24 && m < 60 ? { h, m } : null;
}

export interface SoakEnd {
  /** When the soak stops. */
  end: Date;
  /** Seconds from `now` to `end`. */
  seconds: number;
}

/** The next time the wall clock reads `h:m`, strictly after `now`. */
export function nextClockTime(now: Date, h: number, m: number): Date {
  const t = new Date(now.getFullYear(), now.getMonth(), now.getDate(), h, m, 0, 0);
  if (t.getTime() <= now.getTime()) t.setDate(t.getDate() + 1);
  return t;
}

/** The end of a soak started `now`: at the stop time when one is given (it wins, like in the helper), else `hours` later. */
export function soakEnd(now: Date, until: string | null, hours: number): SoakEnd {
  if (until !== null) {
    const p = parseHhmm(until);
    if (p) {
      const end = nextClockTime(now, p.h, p.m);
      return { end, seconds: Math.round((end.getTime() - now.getTime()) / 1000) };
    }
  }
  return { end: new Date(now.getTime() + hours * 3600_000), seconds: Math.round(hours * 3600) };
}

/** What is wrong with the time part of the form, in words; null when it is fine. */
export function timeProblem(now: Date, until: string | null, hours: number): string | null {
  if (until !== null) {
    if (!parseHhmm(until)) return "Enter the stop time as hours and minutes, like 07:30.";
    const { seconds } = soakEnd(now, until, hours);
    if (seconds < SOAK_MIN_MINUTES * 60) return `That stop time is only ${Math.floor(seconds / 60)} min away; a soak needs at least ${SOAK_MIN_MINUTES} minutes.`;
    if (seconds > SOAK_MAX_HOURS * 3600) return `That stop time is ${(seconds / 3600).toFixed(1)} hours away; a soak runs at most ${SOAK_MAX_HOURS} hours.`;
    return null;
  }
  if (!Number.isInteger(hours) || hours < 1 || hours > SOAK_MAX_HOURS) return `Hours must be a whole number from 1 to ${SOAK_MAX_HOURS}.`;
  return null;
}

const p2 = (n: number): string => String(n).padStart(2, "0");

/** "09:00", "09:00 tomorrow" or "Thu 09:00" relative to `now`. */
export function endText(end: Date, now: Date): string {
  const hhmm = `${p2(end.getHours())}:${p2(end.getMinutes())}`;
  const day = (d: Date): number => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const diff = Math.round((day(end) - day(now)) / 86_400_000);
  if (diff <= 0) return hhmm;
  if (diff === 1) return `${hhmm} tomorrow`;
  return `${["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][end.getDay()]} ${hhmm}`;
}

/** "5 h 53 min", "40 min", "45 s". */
export function durationText(totalSeconds: number): string {
  const s = Math.max(0, Math.round(totalSeconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (h > 0) return m > 0 ? `${h} h ${m} min` : `${h} h`;
  if (m > 0) return `${m} min`;
  return `${s} s`;
}

/** "5:53:20" for a ticking elapsed / remaining display. */
export function clockDuration(totalSeconds: number): string {
  const s = Math.max(0, Math.round(totalSeconds));
  return `${Math.floor(s / 3600)}:${p2(Math.floor((s % 3600) / 60))}:${p2(s % 60)}`;
}

export const isSoak = (def: Pick<TestDef, "id" | "group">): boolean => def.group === "soak" || def.id.startsWith("soak_");

export interface Groups {
  quick: TestDef[];
  soak: TestDef[];
  memory: TestDef[];
}

/** Split the helper's test list into the Bench page's groups. A test with no group (an older helper) is a quick test. */
export function groupTests(defs: TestDef[]): Groups {
  const g: Groups = { quick: [], soak: [], memory: [] };
  for (const d of defs) {
    if (d.group === "soak") g.soak.push(d);
    else if (d.group === "memory") g.memory.push(d);
    else g.quick.push(d);
  }
  return g;
}

/** The form's state for one soak card. */
export interface SoakForm {
  /** "until": stop at a clock time; "hours": run for N hours. */
  mode: "until" | "hours";
  until: string;
  hours: number;
  /** Catch rounds (soak_light) or idle-transition rounds (soak_idle) per cycle. */
  rounds: number;
  idleMin: number;
  stopOnWhea: boolean;
  /** soak_heavy: the id of the recipe. */
  recipe: string;
}

/** The form's starting values, from the test's own defaults. */
export function defaultForm(def: TestDef): SoakForm {
  const p = def.params ?? {};
  const num = (k: string, d: number): number => (typeof p[k]?.default === "number" ? (p[k].default as number) : d);
  return {
    mode: "until",
    until: "07:00",
    hours: num("hours", 6),
    rounds: num("catch_rounds", num("rounds", 1)),
    idleMin: num("idle_min", 40),
    stopOnWhea: p.stop_on_whea?.default === true,
    recipe: "",
  };
}

/** The form when the card first shows: the usual overnight stop time (07:00) when that is a valid one from `now`, else a plain 6 hours. */
export function initialForm(def: TestDef, now: Date): SoakForm {
  const f = defaultForm(def);
  return timeProblem(now, f.until, f.hours) === null ? f : { ...f, mode: "hours" };
}

/** Which of the form's fields this test has (the helper refuses params a test does not know). */
export function formFields(def: TestDef): { rounds: "catch_rounds" | "rounds" | null; idle: boolean; recipe: boolean } {
  const p = def.params ?? {};
  return { rounds: p.catch_rounds ? "catch_rounds" : p.rounds ? "rounds" : null, idle: Boolean(p.idle_min), recipe: Boolean(p.recipe) };
}

/** What a field's limits are, from the test's own definition, with the contract's as fallback. */
export function limitsOf(def: TestDef, key: string, fallback: { min: number; max: number }): { min: number; max: number } {
  const s = def.params?.[key];
  return { min: typeof s?.min === "number" ? s.min : fallback.min, max: typeof s?.max === "number" ? s.max : fallback.max };
}

/** The first problem with the whole form, or null: the Run button stays off while there is one. */
export function formProblem(def: TestDef, f: SoakForm, now: Date): string | null {
  const t = timeProblem(now, f.mode === "until" ? f.until : null, f.hours);
  if (t) return t;
  const fields = formFields(def);
  const bad = (v: number, lim: { min: number; max: number }): boolean => !Number.isInteger(v) || v < lim.min || v > lim.max;
  if (fields.rounds) {
    const lim = limitsOf(def, fields.rounds, { min: 1, max: 8 });
    if (bad(f.rounds, lim)) return `Rounds per cycle must be a whole number from ${lim.min} to ${lim.max}.`;
  }
  if (fields.idle) {
    const lim = limitsOf(def, "idle_min", { min: 5, max: 120 });
    if (bad(f.idleMin, lim)) return `Idle between cycles must be a whole number of minutes from ${lim.min} to ${lim.max}.`;
  }
  if (fields.recipe && !f.recipe) return "Pick an approved recipe to repeat.";
  return null;
}

/** The params object `bench.run` gets: only what this test knows, only the time field in use. */
export function soakParams(def: TestDef, f: SoakForm): Record<string, unknown> {
  const out: Record<string, unknown> = f.mode === "until" ? { until: f.until.trim() } : { hours: f.hours };
  const fields = formFields(def);
  if (fields.rounds) out[fields.rounds] = f.rounds;
  if (fields.idle) out.idle_min = f.idleMin;
  if (fields.recipe) out.recipe = f.recipe;
  if (f.stopOnWhea) out.stop_on_whea = true;
  return out;
}

/** `result.live` of a running soak, or null (not a soak, or the first report has not arrived). */
export function liveOf(p: RunProgress | undefined | null): SoakLive | null {
  const r = p?.result as { live?: unknown } | null | undefined;
  const l = r?.live as Partial<SoakLive> | undefined;
  if (!l || typeof l.cycle !== "number" || typeof l.elapsed_s !== "number" || typeof l.remaining_s !== "number") return null;
  return {
    kind: String(l.kind ?? ""),
    cycle: l.cycle,
    phase: String(l.phase ?? ""),
    detail: String(l.detail ?? ""),
    elapsed_s: l.elapsed_s,
    remaining_s: l.remaining_s,
    ends_at: String(l.ends_at ?? ""),
    cycles_done: typeof l.cycles_done === "number" ? l.cycles_done : 0,
    whea: typeof l.whea === "number" ? l.whea : 0,
  };
}

const PHASE_NAMES: Record<string, string> = { catch: "Catch", "idle-transition": "Idle transition", idle: "Idle", heavy: "Heavy" };
export const phaseName = (phase: string): string => PHASE_NAMES[phase] ?? phase;

/** The summary a soak's ledger row carries (`data.summary`), or null for any other row. */
export function summaryOf(row: LedgerRow | undefined): SoakSummary | null {
  const s = row?.data?.summary as Partial<SoakSummary> | undefined;
  if (!s || typeof s !== "object" || typeof s.kind !== "string" || typeof s.text !== "string") return null;
  return s as SoakSummary;
}

/** The lines the Bench page shows under a finished or interrupted soak. */
export function summaryLines(s: SoakSummary): string[] {
  const out: string[] = [s.text];
  const peaks: string[] = [];
  if (typeof s.tctl_peak_c === "number") peaks.push(`Tctl ${s.tctl_peak_c} C`);
  for (const [k, v] of Object.entries(s.ccd_peak_c ?? {})) peaks.push(`CCD${k} ${v} C`);
  for (const [k, v] of Object.entries(s.dimm_peak_c ?? {})) peaks.push(`DIMM ${k} ${v} C`);
  if (peaks.length) out.push(`Peak temperatures: ${peaks.join(", ")}`);
  const cores = Object.entries(s.whea?.by_core ?? {});
  if (s.whea?.total) out.push(`WHEA: ${s.whea.total}${cores.length ? ` (${cores.map(([c, n]) => `core ${c}${n > 1 ? ` x${n}` : ""}`).join(", ")})` : ""}`);
  if (s.unclean_shutdowns > 0) out.push(`Unclean shutdowns during the run: ${s.unclean_shutdowns}`);
  if (s.keep_awake !== "held" && !s.interrupted) out.push(`Keep-awake: ${s.keep_awake.replace(/^not_held: |^not_available: /, "not held, ")}`);
  if (s.power?.note) out.push(`Power plan${s.power.plan ? ` "${s.power.plan}"` : ""}: sleeps after ${s.power.ac_sleep_min ?? "?"} min on AC; ${s.power.note}.`);
  return out;
}
