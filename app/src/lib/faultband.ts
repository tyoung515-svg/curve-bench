// Fault band: where on the Curve Shaper's frequency axis a WHEA or crash happened, and what that suggests.
//
// The Curve Shaper is global per frequency band and temperature (rows Min / Low / Med / High / Max, columns low / mid / high temperature).
// A fault at idle or light load points at the low rows, which props the voltage up there for every core: raise the Shaper in that band. A
// fault under heavy all-core load points at the core's own CO: back that core's CO off by one step.
//
// THIS IS A HEURISTIC and the UI says so. AMD does not publish where the band boundaries are, so they are the named constants below, picked
// from what this CPU does (a 9950X idles at 0.5-1.5 GHz effective and boosts to 5.0-5.8 GHz); change them when a better boundary is known.
// The band is guessed from the busiest core's effective clock and load around the time of the event:
//
//  1. The sensor samples around the event time (the app's history ring: about the last ten minutes, one sample a second). For each sample
//     the busiest core (highest usage) is classified by its effective clock and usage; the majority over the window gives the band.
//  2. When the ring has nothing (an older event, or an event of a previous boot) and the event was inside a run the ledger knows: the run's
//     last crumb step when it was cut short (the crumb log's `phase=idle|full|burst|tick|rest|load|heavy` rides in the ledger row as
//     `detail.last_step`), or the kind of test (a heavy soak or a probe loads a core flat out; a low probe is capped).
//  3. Otherwise "unknown", and the advice says the data cannot tell the Shaper from the CO.
//
// The helper's crumb files themselves are not readable from the app (no method serves them); what the ledger carries of them is what is used.

import { epoch } from "./format";
import type { History } from "./history";
import type { LedgerRow } from "./types";

export const BAND = {
  /** The busiest core's effective clock under this (MHz) is the low band (Curve Shaper Min / Low rows). */
  lowMaxMhz: 3000,
  /** From this effective clock on (MHz), with a heavy load, it is the High / Max band. Between the two is the mid band (Med row). */
  highMinMhz: 4500,
  /** Usage (%) of the busiest core from which a high clock counts as heavy load (a core boosting for a moment at light load does not). */
  heavyLoadPct: 60,
  /** Samples from this long before the event to this long after it count (ms): event times are logged late, and the cause comes before. */
  beforeMs: 8000,
  afterMs: 2000,
  /** A run row matches an event when the event falls inside the run (ms of slack at both ends), or a crash and its reboot are this close. */
  slackMs: 60_000,
  crashMatchMs: 10 * 60_000,
} as const;

export type BandKind = "low" | "mid" | "high" | "unknown";

export interface FaultBand {
  kind: BandKind;
  /** "idle/low band", "mid band", "heavy load / High-Max band" or "unknown". */
  label: string;
  source: "samples" | "run" | "none";
  /** One sentence on what it was guessed from. */
  detail: string;
  /** How many sensor samples the guess is from (0 unless `source` is "samples"). */
  samples: number;
  busiest: { core: number; effMhz: number; usagePct: number } | null;
}

export const BAND_LABEL: Record<BandKind, string> = { low: "idle/low band", mid: "mid band", high: "heavy load / High-Max band", unknown: "unknown" };
export const BAND_NOTE = `A guess: the Curve Shaper's band boundaries are not public. The band comes from the busiest core's effective clock and load around the event (under ${BAND.lowMaxMhz / 1000} GHz = low, ${BAND.highMinMhz / 1000} GHz and ${BAND.heavyLoadPct} % busy or more = heavy). Check it before acting on it.`;

const ghz = (mhz: number): string => `${(mhz / 1000).toFixed(2)} GHz`;
const none = (detail: string): FaultBand => ({ kind: "unknown", label: BAND_LABEL.unknown, source: "none", detail, samples: 0, busiest: null });

/** The band of one sample of the busiest core. */
export function classifyBusiest(effMhz: number, usagePct: number): Exclude<BandKind, "unknown"> {
  if (effMhz < BAND.lowMaxMhz) return "low";
  if (effMhz >= BAND.highMinMhz && usagePct >= BAND.heavyLoadPct) return "high";
  return "mid";
}

/** Only these event kinds are faults the band applies to (a crash is an unclean shutdown). */
export const isFaultKind = (kind: string | undefined): boolean => kind === "whea_corrected" || kind === "whea_fatal" || kind === "unclean_shutdown";

/** From the history ring: the sensor samples around `tsMs`. `null` when the ring has no sample in the window or no per-core readings. */
export function bandFromHistory(h: History, tsMs: number): FaultBand | null {
  const idx: number[] = [];
  h.ts.forEach((t, i) => {
    if (t >= tsMs - BAND.beforeMs && t <= tsMs + BAND.afterMs) idx.push(i);
  });
  if (!idx.length) return null;
  const cores = Object.keys(h.series)
    .map((id) => /^cpu\.core\.(\d+)\.usage$/.exec(id))
    .filter((m): m is RegExpExecArray => m !== null)
    .map((m) => Number(m[1]));
  if (!cores.length) return null;

  const votes: Record<"low" | "mid" | "high", { core: number; effMhz: number; usagePct: number; dt: number }[]> = { low: [], mid: [], high: [] };
  for (const i of idx) {
    let best: { core: number; effMhz: number; usagePct: number } | null = null;
    for (const core of cores) {
      const u = h.series[`cpu.core.${core}.usage`]?.[i];
      const e = h.series[`cpu.core.${core}.eff_clock`]?.[i];
      if (typeof u !== "number" || typeof e !== "number") continue;
      if (!best || u > best.usagePct || (u === best.usagePct && e > best.effMhz)) best = { core, effMhz: e, usagePct: u };
    }
    if (best) votes[classifyBusiest(best.effMhz, best.usagePct)].push({ ...best, dt: Math.abs(h.ts[i] - tsMs) });
  }
  const n = votes.low.length + votes.mid.length + votes.high.length;
  if (!n) return null;
  // the majority; a tie is the mid band: the data does not say
  const order = (["low", "mid", "high"] as const).slice().sort((a, b) => votes[b].length - votes[a].length);
  const kind = votes[order[0]].length === votes[order[1]].length && votes[order[0]].length > 0 ? "mid" : order[0];
  const pool = votes[kind].length ? votes[kind] : votes[order[0]];
  const rep = pool.slice().sort((a, b) => a.dt - b.dt)[0];
  const busiest = { core: rep.core, effMhz: rep.effMhz, usagePct: rep.usagePct };
  return {
    kind,
    label: BAND_LABEL[kind],
    source: "samples",
    samples: n,
    busiest,
    detail: `${n} sample${n === 1 ? "" : "s"} from ${BAND.beforeMs / 1000} s before to ${BAND.afterMs / 1000} s after the event (${votes.low.length} low, ${votes.mid.length} mid, ${votes.high.length} heavy); the closest one has the busiest core, C${busiest.core}, at ${Math.round(busiest.usagePct)} % busy and ${ghz(busiest.effMhz)} effective`,
  };
}

/** What a crumb phase says about the load: idle, rest and the 5 % tick are the low rows; the full 100 % phase, a probe's load and a heavy recipe are the high ones. */
const PHASE_BAND: Record<string, BandKind> = { idle: "low", rest: "low", tick: "low", burst: "mid", full: "high", load: "high", heavy: "high", check: "high" };

/** Tests that load a core (or all of them) flat out for their whole length. */
const FLAT_OUT_TESTS = new Set(["soak_heavy", "probe", "screen"]);

const asString = (x: unknown): string | null => (typeof x === "string" && x ? x : null);

/** From the ledger: the run the event happened in (see the file header). `null` when no run says anything. */
export function bandFromRuns(runs: LedgerRow[], tsMs: number, kind?: string): FaultBand | null {
  const crash = kind === "unclean_shutdown";
  for (const row of runs) {
    if (row.kind !== "run") continue;
    const d = row.data ?? {};
    const test = asString(d.test) ?? "";
    const started = epoch(asString(d.started) ?? row.ts);
    const interrupted = d.interrupted === true;
    const ended = epoch(asString(d.ended)) || epoch(asString(d.last_crumb_at)) || (interrupted ? 0 : epoch(row.ts));

    // a run a freeze cut short: its last crumb step is what was running when the machine stopped
    if (crash && interrupted) {
      const at = epoch(asString(d.unclean_shutdown_at)) || epoch(asString(d.last_crumb_at));
      const matches = at > 0 && Math.abs(at - tsMs) <= BAND.crashMatchMs;
      const step = (d.detail as { last_step?: { phase?: unknown; core?: unknown; cycle?: unknown } } | undefined)?.last_step;
      const phase = asString(step?.phase);
      if (matches && phase && PHASE_BAND[phase]) {
        const k = PHASE_BAND[phase];
        return { kind: k, label: BAND_LABEL[k], source: "run", samples: 0, busiest: null, detail: `the run ${asString(d.bench) ?? test} was cut short in its "${phase}" step${typeof step?.core === "number" ? ` on core ${step.core}` : ""} (the helper's crumb log, from the ledger)` };
      }
      continue;
    }
    if (crash || ended === 0 || tsMs < started - BAND.slackMs || tsMs > ended + BAND.slackMs) continue;

    // the event is inside a finished run
    if (test === "probe") {
      const lowProbe = (d.probe as { load_kind?: unknown } | undefined)?.load_kind === "low" || (d.detail as { power_cap?: unknown } | undefined)?.power_cap !== undefined;
      const k: BandKind = lowProbe ? "low" : "high";
      return { kind: k, label: BAND_LABEL[k], source: "run", samples: 0, busiest: null, detail: lowProbe ? "during a low-load core probe (processor state capped)" : "during a core probe (one core flat out)" };
    }
    if (FLAT_OUT_TESTS.has(test)) {
      return { kind: "high", label: BAND_LABEL.high, source: "run", samples: 0, busiest: null, detail: `during ${asString(d.bench) ?? test}, which loads the cores flat out` };
    }
  }
  return null;
}

/** The band of an event at `ts`: samples first, then the ledger's runs, then unknown. */
export function faultBand(ts: string, h: History, runs: LedgerRow[], kind?: string): FaultBand {
  const t = epoch(ts);
  if (!t) return none("the event has no usable time");
  if (kind !== "unclean_shutdown") {
    // a crash is stamped when the helper found it at the next boot: the ring cannot have the moment of the crash
    const s = bandFromHistory(h, t);
    if (s) return s;
  }
  return bandFromRuns(runs, t, kind) ?? none(kind === "unclean_shutdown" ? "a crash is logged at the next boot and no cut-short run in the ledger says what was running" : "no sensor samples near this time (the history keeps about ten minutes) and no run in the ledger covers it");
}

export interface AdviceInput {
  /** The core the event names, when it does. */
  core?: number | null;
  /** That core's CO now, when readable. */
  co?: number | null;
}

/** What the band suggests, in a sentence or two. Always ends in the caveat that it is a guess. */
export function faultAdvice(band: FaultBand, input: AdviceInput = {}): string {
  const core = input.core !== undefined && input.core !== null ? `core ${input.core}` : "the core";
  const co = input.co !== undefined && input.co !== null ? input.co : null;
  switch (band.kind) {
    case "low":
      return `Idle / light load: raise the Curve Shaper in the Min and Low rows by one step (it is global, so it props up every core at low clocks) rather than backing off ${core}'s CO. A deeper CO and a higher Shaper there cancel at idle.`;
    case "high":
      return `Heavy load: back off ${core}'s CO by one step${co !== null ? ` (${co > 0 ? "+" : ""}${co} to ${co + 1 > 0 ? "+" : ""}${co + 1})` : ""}. The Curve Shaper's low rows are not what this fault points at.`;
    case "mid":
      return `Mid band: the busiest core was neither idle nor flat out, so it could be the Shaper's Med row or ${core}'s CO. Repeat at idle and under heavy load before changing either.`;
    default:
      return `Cannot tell the Curve Shaper (idle / light load) from ${core}'s CO (heavy load): there is no sample of what the PC was doing. Note the load next time.`;
  }
}
