import type { Pbo, ShaperCell, ShaperGrid } from "./types";
import { signed } from "./format";

/** The five marking states, as in the mockup legend. */
export type Mark = "plain" | "live" | "unver" | "mism" | "pend";

/**
 * What Curve Bench itself last wrote for a value. v1 has no writes, so callers pass nothing;
 * the states exist so the page does not change shape when writes arrive.
 */
export interface Written {
  value: number;
  /** The write could not be read back (e.g. Curve Shaper on firmware without a read). */
  verifiable: boolean;
  /** Planned for the next BIOS entry, not entered yet. */
  pendingBios: boolean;
}

export interface Marked {
  /** The value to show: live if readable, else the BIOS value. */
  value: number | null;
  mark: Mark;
  /** The BIOS value to show in brackets when it differs from `value`. */
  biosParen: number | null;
  source: "live" | "bios" | "none";
}

export const MARK_TAG: Record<Mark, string | null> = {
  plain: null,
  live: "live, last entered",
  unver: "sent, not verifiable",
  mism: "differs, not written by us",
  pend: "pending BIOS",
};

export function markValue(live: number | null | undefined, bios: number | null | undefined, written?: Written): Marked {
  const l = live ?? null;
  const b = bios ?? null;
  if (written) {
    const biosParen = written.value !== b ? b : null;
    if (written.pendingBios) return { value: written.value, mark: "pend", biosParen, source: "live" };
    if (!written.verifiable) return { value: written.value, mark: "unver", biosParen, source: "live" };
    if (l !== null && l === written.value && l !== b) return { value: l, mark: "live", biosParen: b, source: "live" };
  }
  if (l === null && b === null) return { value: null, mark: "plain", biosParen: null, source: "none" };
  if (l === null) return { value: b, mark: "plain", biosParen: null, source: "bios" };
  if (b === null) return { value: l, mark: "plain", biosParen: null, source: "live" };
  if (l === b) return { value: l, mark: "plain", biosParen: null, source: "live" };
  return { value: l, mark: "mism", biosParen: b, source: "live" };
}

export const shaperText = (c: ShaperCell | undefined): string => {
  if (!c) return "n/a";
  if (c.state === "auto") return "Auto";
  if (c.state === "disabled") return "Off";
  return c.value === undefined ? "n/a" : signed(c.value);
};

/** Numeric view of a cell for comparing; Auto and Off have none. */
export const shaperNumber = (c: ShaperCell | undefined): number | null =>
  c && c.state === "enabled" && c.value !== undefined ? c.value : null;

export interface PboRow {
  key: keyof Pbo;
  name: string;
  format: (n: number) => string;
}

export const PBO_ROWS: PboRow[] = [
  { key: "ppt_w", name: "PPT", format: (n) => `${n} W` },
  { key: "tdc_a", name: "TDC", format: (n) => `${n} A` },
  { key: "edc_a", name: "EDC", format: (n) => `${n} A` },
  { key: "scalar", name: "Scalar", format: (n) => `${n}×` },
  { key: "tctl_max_c", name: "Temperature limit", format: (n) => `${n} °C` },
  { key: "boost_override_mhz", name: "Boost override", format: (n) => `${n >= 0 ? "+" : ""}${n} MHz` },
];

export const SHAPER_ROWS = ["Min", "Low", "Med", "High", "Max"];
export const SHAPER_COLS = ["Low temp", "Med temp", "High temp"];

/** One row of a core's idle offset: the Curve Shaper's value and the CO plus it. */
export interface IdleOffset {
  shaper: number;
  total: number;
}

/**
 * A core's effective offset at idle and light load: its CO plus the Curve Shaper's Min and Low rows (the low-temperature column, which is
 * where an idle PC sits). The Shaper is global, so a deeper CO can be paid for there: raising Min and Low by the same number of steps
 * leaves the idle offset where it was and costs almost nothing at light load. A row that is Auto, Off or not readable has no number.
 */
export function idleOffsets(co: number | null | undefined, grid: ShaperGrid | null | undefined): { min: IdleOffset | null; low: IdleOffset | null } {
  const at = (row: number): IdleOffset | null => {
    const v = shaperNumber(grid?.[row]?.[0]);
    return co === null || co === undefined || v === null ? null : { shaper: v, total: co + v };
  };
  return { min: at(0), low: at(1) };
}
