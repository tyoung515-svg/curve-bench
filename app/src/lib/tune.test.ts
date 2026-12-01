import { describe, expect, it } from "vitest";
import { idleOffsets } from "./tune";
import type { ShaperGrid } from "./types";

/** The owner's Shaper (C9): Min +20 +20 +10, Low +20 +20 +5, Med +20 +5 +3, High +18 0 -2, Max +18 -2 -4 (low, mid, high temperature). */
const grid: ShaperGrid = [
  [20, 20, 10],
  [20, 20, 5],
  [20, 5, 3],
  [18, 0, -2],
  [18, -2, -4],
].map((row) => row.map((value) => ({ state: "enabled" as const, value })));

describe("idle offset: CO plus the Curve Shaper's Min and Low rows", () => {
  it("is the CO plus the low-temperature cell of each row", () => {
    expect(idleOffsets(-26, grid)).toEqual({ min: { shaper: 20, total: -6 }, low: { shaper: 20, total: -6 } });
    expect(idleOffsets(-28, grid).min).toEqual({ shaper: 20, total: -8 });
  });
  it("a deeper CO is paid for by raising the rows by the same number of steps", () => {
    const raised: ShaperGrid = grid.map((row, i) => (i < 2 ? row.map((c) => ({ ...c, value: c.value! + 2 })) : row));
    expect(idleOffsets(-28, raised).low?.total).toBe(idleOffsets(-26, grid).low?.total);
  });
  it("has no number for a row that is Auto or Off, or without the CO or the Shaper", () => {
    const auto: ShaperGrid = [[{ state: "auto" }, { state: "auto" }, { state: "auto" }], grid[1], grid[2], grid[3], grid[4]];
    expect(idleOffsets(-26, auto)).toEqual({ min: null, low: { shaper: 20, total: -6 } });
    expect(idleOffsets(null, grid)).toEqual({ min: null, low: null });
    expect(idleOffsets(-26, null)).toEqual({ min: null, low: null });
    expect(idleOffsets(undefined, undefined)).toEqual({ min: null, low: null });
  });
});
