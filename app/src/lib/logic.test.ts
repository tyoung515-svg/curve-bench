import { describe, expect, it } from "vitest";
import { dayTime, ghz, gib, newestFirst, signed } from "./format";
import { clockGapPct, coreNumbers, dimmSlots, fanKeys, indexReadings, isStretching, statText } from "./sensors";
import { markValue, shaperText } from "./tune";
import { clockScale, CLOCK_AXIS_MHZ, niceTicks } from "../components/Chart";

const r = (id: string, unit = "C") => ({ id, label: "", group: "x", unit, value: 1 });
const snap = {
  ts: "2026-11-30T22:19:00+07:00",
  readings: [
    r("cpu.core.10.clock", "MHz"),
    r("cpu.core.2.clock", "MHz"),
    r("cpu.core.2.usage", "%"),
    r("mem.dimm.B2.temp"),
    r("mem.dimm.A2.temp"),
    r("fan.sys2.rpm", "rpm"),
    r("fan.pump.rpm", "rpm"),
    r("fan.cpu.rpm", "rpm"),
    r("fan.sys1.rpm", "rpm"),
  ],
};

describe("format", () => {
  it("converts units the way the mockup shows them", () => {
    expect(gib(67753000000).toFixed(1)).toBe("63.1");
    expect(gib(17179869184).toFixed(1)).toBe("16.0");
    expect(ghz(5450)).toBe("5.45");
    expect(signed(-26)).toBe("-26");
    expect(signed(20)).toBe("+20");
    expect(signed(0)).toBe("0");
  });
  it("orders rows by real time, not by string, when offsets differ", () => {
    const rows = [
      { ts: "2026-11-30T22:18:48+07:00", id: "a" },
      { ts: "2026-11-30T17:15:33Z", id: "b" },
      { ts: "garbage", id: "c" },
    ];
    expect(newestFirst(rows).map((r) => r.id)).toEqual(["b", "a", "c"]);
  });
  it("does not throw on bad timestamps", () => {
    expect(dayTime("nonsense")).toBe("unknown time");
    expect(dayTime(null)).toBe("unknown time");
  });
});

describe("sensors", () => {
  const ix = indexReadings(snap);
  it("enumerates cores numerically, not alphabetically", () => {
    expect(coreNumbers(ix)).toEqual([2, 10]);
  });
  it("orders DIMM slots and fans", () => {
    expect(dimmSlots(ix)).toEqual(["A2", "B2"]);
    expect(fanKeys(ix)).toEqual(["cpu", "pump", "sys1", "sys2"]);
  });
  it("judges stretching only with both threads at 95 % usage (usage_min) and a gap of 2 % or more", () => {
    expect(isStretching(100, 5.5)).toBe(true);
    expect(isStretching(100, 2)).toBe(true);
    expect(isStretching(100, 1.9)).toBe(false);
    expect(isStretching(94, 30)).toBe(false);
    expect(isStretching(95, 2.0)).toBe(true);
    expect(clockGapPct(5000, 4725)).toBeCloseTo(5.5, 5);
    expect(clockGapPct(0, 0)).toBe(0);
  });
  it("prints min / avg / max, or dashes before data", () => {
    expect(statText({ min: 44.1, avg: 51.2, max: 60.3, n: 3600 }, 1)).toBe("44.1 / 51.2 / 60.3");
    expect(statText(undefined, 1)).toBe("– / – / –");
    expect(statText({ min: 0, avg: 0, max: 0, n: 0 }, 1)).toBe("– / – / –");
  });
});

describe("tune marking states", () => {
  it("live = BIOS is plain", () => {
    expect(markValue(-26, -26)).toMatchObject({ mark: "plain", value: -26, biosParen: null });
  });
  it("a difference we did not write is flagged amber", () => {
    expect(markValue(-22, -24)).toMatchObject({ mark: "mism", value: -22, biosParen: -24 });
  });
  it("unreadable live values fall back to the BIOS value, never zero", () => {
    expect(markValue(null, -26)).toMatchObject({ mark: "plain", value: -26, source: "bios" });
    expect(markValue(undefined, undefined)).toMatchObject({ value: null, source: "none" });
    expect(markValue(-3, null)).toMatchObject({ value: -3, source: "live" });
  });
  it("our own writes: live, unverifiable and pending", () => {
    expect(markValue(-27, -26, { value: -27, verifiable: true, pendingBios: false })).toMatchObject({ mark: "live", biosParen: -26 });
    expect(markValue(null, -4, { value: -6, verifiable: false, pendingBios: false })).toMatchObject({ mark: "unver", value: -6, biosParen: -4 });
    expect(markValue(-27, -26, { value: -27, verifiable: true, pendingBios: true })).toMatchObject({ mark: "pend" });
  });
  it("shaper cells print states, not zeros", () => {
    expect(shaperText({ state: "auto" })).toBe("Auto");
    expect(shaperText({ state: "disabled" })).toBe("Off");
    expect(shaperText({ state: "enabled", value: 0 })).toBe("0");
    expect(shaperText({ state: "enabled", value: 18 })).toBe("+18");
    expect(shaperText(undefined)).toBe("n/a");
  });
});

describe("CPU clock axis", () => {
  it("is 0..7000 MHz whatever the data, with ticks that fit it", () => {
    expect(CLOCK_AXIS_MHZ).toBe(7000);
    const s = clockScale([[5700, 5725, null], [200, 5800]]);
    expect(s.domain).toEqual({ lo: 0, hi: 7000 });
    expect(s.ticks).toEqual([0, 2000, 4000, 6000]);
    expect(clockScale([[300, 400]]).domain).toEqual({ lo: 0, hi: 7000 }); // a quiet core is not zoomed in
    expect(clockScale([]).domain).toEqual({ lo: 0, hi: 7000 });
  });
  it("grows only when a value goes above 7000, to the next 1000", () => {
    expect(clockScale([[7000]]).domain.hi).toBe(7000);
    expect(clockScale([[7001]]).domain.hi).toBe(8000);
    expect(clockScale([[7650, 7100]]).domain).toEqual({ lo: 0, hi: 8000 });
    expect(clockScale([[7650]]).ticks).toEqual([0, 2000, 4000, 6000, 8000]);
  });
  it("the generic nice-ticks scale would have overshot a 7000 MHz range, which is why clock charts pass their own ticks", () => {
    expect(niceTicks(0, 7000, 3).hi).toBe(10000);
  });
});
