import { describe, expect, it } from "vitest";
import { applyEvent, applyProgress, applySnapshot, DEFAULT_LAYOUT, defaultParams, getState, mergeLayout, parsePrefs, worstLevel } from "./store";
import type { CbEvent, TestDef } from "./types";

const ev = (id: string, level: CbEvent["level"]): CbEvent => ({ id, ts: "2026-11-30T21:14:07+07:00", level, kind: "whea_corrected", title: id, detail: "", profile: null, source: "t" });

describe("layout and prefs from the saved config", () => {
  it("falls back to the default layout when nothing is saved", () => {
    expect(mergeLayout(undefined)).toEqual(DEFAULT_LAYOUT);
    expect(parsePrefs(null).mode).toBe("auto");
  });
  it("keeps a saved order, drops unknown tiles, appends new ones", () => {
    const l = mergeLayout({ order: ["gpu", "bogus", "cpu"], spans: { gpu: 6, cpu: 99 }, hidden: { cpu: true, bogus: true } });
    expect(l.order.slice(0, 2)).toEqual(["gpu", "cpu"]);
    expect(l.order).toHaveLength(DEFAULT_LAYOUT.order.length);
    expect(l.spans.gpu).toBe(6);
    expect(l.spans.cpu).toBe(DEFAULT_LAYOUT.spans.cpu);
    expect(l.hidden).toEqual({ cpu: true });
  });
  it("ignores junk in the saved prefs", () => {
    const p = parsePrefs({ mode: "root", coreView: 5, showStats: "yes", layout: "x" });
    expect(p.mode).toBe("auto");
    expect(p.coreView).toBe("gap");
    expect(p.showStats).toBe(true);
    expect(p.layout).toEqual(DEFAULT_LAYOUT);
    expect(parsePrefs({ mode: "yolo", coreView: "eff", showStats: false }).mode).toBe("yolo");
  });
});

describe("error lamp", () => {
  it("shows the worst level of this boot", () => {
    expect(worstLevel([])).toBe("ok");
    expect(worstLevel([ev("a", "ok")])).toBe("ok");
    expect(worstLevel([ev("a", "warn"), ev("b", "ok")])).toBe("warn");
    expect(worstLevel([ev("a", "warn"), ev("b", "fail")])).toBe("fail");
  });
});

describe("notifications", () => {
  it("de-duplicates events that arrive both in the list and as a notification", () => {
    applyEvent(ev("same", "warn"));
    applyEvent(ev("same", "warn"));
    expect(getState().eventsCur.filter((e) => e.id === "same")).toHaveLength(1);
  });
  it("keeps a stable 60-sample CPU history and a monotonic clock scale", () => {
    for (let i = 0; i < 75; i++) {
      applySnapshot({ ts: "t", readings: [{ id: "cpu.tctl", label: "", group: "cpu", unit: "C", value: 40 + i }] });
    }
    expect(getState().tctlHist).toHaveLength(60);
    expect(getState().tctlHist.at(-1)).toBe(114);
    applySnapshot({ ts: "t", readings: [{ id: "cpu.core.0.clock", label: "", group: "cores", unit: "MHz", value: 6010 }] });
    expect(getState().clockMax).toBe(6250);
    applySnapshot({ ts: "t", readings: [{ id: "cpu.core.0.clock", label: "", group: "cores", unit: "MHz", value: 3000 }] });
    expect(getState().clockMax).toBe(6250);
  });
  it("tracks bench progress by run id", () => {
    applyProgress({ run_id: "r1", test: "catch", state: "running", pct: 10, crumb: "c", started: "t", ended: null, result: null });
    applyProgress({ run_id: "r1", test: "catch", state: "running", pct: 20, crumb: "c", started: "t", ended: null, result: null });
    expect(getState().progress.r1.pct).toBe(20);
  });
});

describe("bench params", () => {
  it("builds the params object from the defaults a test declares", () => {
    const def: TestDef = {
      id: "catch",
      name: "Catch test",
      kind: "builtin",
      params: { rounds: { type: "int", default: 4, min: 1, max: 48 }, cores: { type: "int_list", default: "all" }, extra: { type: "int" } },
      destructive: false,
    };
    expect(defaultParams(def)).toEqual({ rounds: 4, cores: "all" });
    expect(defaultParams(undefined)).toEqual({});
  });
});
