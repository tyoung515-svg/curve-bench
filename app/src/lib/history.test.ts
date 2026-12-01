import { describe, expect, it } from "vitest";
import { emptyHistory, GAP_MS, HISTORY_CAP, pushSnapshot, summarize, viewOf } from "./history";
import type { Reading, Snapshot } from "./types";

const r = (id: string, value: number): Reading => ({ id, label: id, group: "g", unit: "C", value });
const snap = (sec: number, readings: Reading[]): Snapshot => ({ ts: new Date(Date.UTC(2026, 11, 1, 10, 0, sec)).toISOString(), readings });

describe("sensor history buffer", () => {
  it("keeps every reading on one shared time axis", () => {
    let h = emptyHistory();
    h = pushSnapshot(h, snap(0, [r("a", 1), r("b", 10)]));
    h = pushSnapshot(h, snap(1, [r("a", 2), r("b", 20)]));
    expect(h.ts).toHaveLength(2);
    expect(h.ts[1] - h.ts[0]).toBe(1000);
    expect(h.series.a).toEqual([1, 2]);
    expect(h.series.b).toEqual([10, 20]);
  });

  it("pads a reading that appears later with nulls, and marks a missing sample null", () => {
    let h = pushSnapshot(emptyHistory(), snap(0, [r("a", 1)]));
    h = pushSnapshot(h, snap(1, [r("a", 2), r("late", 5)]));
    h = pushSnapshot(h, snap(2, [r("late", 6)]));
    expect(h.series.late).toEqual([null, 5, 6]);
    expect(h.series.a).toEqual([1, 2, null]);
  });

  it("never stores a non-finite value (an unknown sensor is a gap, not a zero)", () => {
    const h = pushSnapshot(emptyHistory(), snap(0, [r("a", NaN), r("b", 3)]));
    expect(h.series.a).toBeUndefined();
    expect(h.series.b).toEqual([3]);
  });

  it("is bounded: at most the cap, oldest dropped, every series the same length", () => {
    let h = emptyHistory();
    for (let i = 0; i < HISTORY_CAP + 50; i++) h = pushSnapshot(h, snap(i, [r("a", i), r("b", -i)]));
    expect(h.ts).toHaveLength(HISTORY_CAP);
    expect(h.series.a).toHaveLength(HISTORY_CAP);
    expect(h.series.b).toHaveLength(HISTORY_CAP);
    expect(h.series.a[0]).toBe(50);
    expect(h.series.a.at(-1)).toBe(HISTORY_CAP + 49);
    expect(HISTORY_CAP).toBe(600);
  });

  it("drops a series once all of its samples have scrolled out", () => {
    let h = pushSnapshot(emptyHistory(), snap(0, [r("gone", 1), r("stays", 1)]), 3);
    for (let i = 1; i < 5; i++) h = pushSnapshot(h, snap(i, [r("stays", i)]), 3);
    expect(h.series.gone).toBeUndefined();
    expect(h.series.stays).toHaveLength(3);
  });

  it("does not touch the previous history object (selectors hand out stable references)", () => {
    const h0 = pushSnapshot(emptyHistory(), snap(0, [r("a", 1)]));
    const copy = JSON.stringify(h0);
    pushSnapshot(h0, snap(1, [r("a", 2)]));
    expect(JSON.stringify(h0)).toBe(copy);
  });

  it("keeps time strictly increasing, also for equal or unparsable timestamps", () => {
    let h = pushSnapshot(emptyHistory(), snap(0, [r("a", 1)]));
    h = pushSnapshot(h, snap(0, [r("a", 2)]));
    h = pushSnapshot(h, { ts: "not a time", readings: [r("a", 3)] });
    expect(h.ts[1]).toBeGreaterThan(h.ts[0]);
    expect(h.ts[2]).toBeGreaterThan(h.ts[1]);
    expect(h.series.a).toEqual([1, 2, 3]);
  });
});

describe("history window", () => {
  const build = () => {
    let h = emptyHistory();
    for (let i = 0; i < 100; i++) h = pushSnapshot(h, snap(i, [r("cpu.core.10.clock", i), r("cpu.core.2.clock", i), r("only.early", i < 10 ? 1 : NaN)]));
    return h;
  };
  it("slices to the last N milliseconds", () => {
    const v = viewOf(build(), 30_000);
    expect(v.ts).toHaveLength(31);
    expect(v.values("cpu.core.2.clock")?.[0]).toBe(69);
  });
  it("lists ids with data in the window, in numeric order", () => {
    const v = viewOf(build(), null);
    expect(v.ids(/^cpu\.core\.(\d+)\.clock$/)).toEqual(["cpu.core.2.clock", "cpu.core.10.clock"]);
  });
  it("hides a series that has no sample inside the window", () => {
    const h = build();
    expect(viewOf(h, null).values("only.early")).toBeDefined();
    expect(viewOf(h, 20_000).values("only.early")).toBeUndefined();
    expect(viewOf(h, 20_000).ids(/^(only)\.early$/)).toEqual([]);
  });
  it("summarizes min, max and the newest value", () => {
    expect(summarize([null, 3, 1, 2])).toEqual({ min: 1, max: 3, last: 2 });
    expect(summarize([1, null])).toEqual({ min: 1, max: 1, last: null });
    expect(summarize([null, null])).toBeNull();
  });
  it("exports the gap threshold used to break lines", () => {
    expect(GAP_MS).toBeGreaterThan(1000);
  });
});
