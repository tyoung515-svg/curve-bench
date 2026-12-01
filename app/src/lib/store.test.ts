import { describe, expect, it } from "vitest";
import { applyEvent, applyProgress, applySnapshot, applyStatus, DEFAULT_LAYOUT, defaultParams, getState, mergeLayout, parsePrefs, refreshGpuMem, refreshStatus, setState, worstLevel } from "./store";
import type { CbEvent, StatusComponent, TestDef } from "./types";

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

describe("status lamps in the store", () => {
  const comp = (id: string, state: StatusComponent["state"]): StatusComponent => ({ id, label: id, state, detail: "d", optional: false });
  it("a status.update replaces the whole list and clears an earlier error", () => {
    setState({ status: null, statusError: "old error" });
    applyStatus({ components: [comp("bridge", "ok"), comp("smu", "warn")] });
    expect(getState().status?.map((c) => c.id)).toEqual(["bridge", "smu"]);
    expect(getState().statusError).toBeNull();
    applyStatus({ components: [comp("bridge", "fail")] });
    expect(getState().status).toHaveLength(1);
    expect(getState().status?.[0].state).toBe("fail");
  });
  it("ignores a notification that is not a component list", () => {
    applyStatus({ components: [comp("bridge", "ok")] });
    applyStatus(undefined as never);
    applyStatus({ components: "nope" } as never);
    expect(getState().status).toHaveLength(1);
  });
  it("a helper without the status methods leaves the list empty and says why, instead of throwing", async () => {
    setState({ status: null, statusError: null });
    const got = await refreshStatus(true);
    expect(got).toBeNull();
    expect(getState().status).toBeNull();
    expect(getState().statusError).toMatch(/Not running inside the Curve Bench app/);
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
  it("scales the per-core bars by the CPU's own clocks: a GPU memory clock (10 GHz) does not stretch them", () => {
    const before = getState().clockMax;
    applySnapshot({ ts: "t", readings: [{ id: "gpu.0.mem_clock", label: "", group: "gpu", unit: "MHz", value: 10501 }, { id: "gpu.0.core_clock", label: "", group: "gpu", unit: "MHz", value: 2800 }] });
    expect(getState().clockMax).toBe(before);
    applySnapshot({ ts: "t", readings: [{ id: "cpu.core.3.eff_clock", label: "", group: "cores", unit: "MHz", value: before + 100 }] });
    expect(getState().clockMax).toBeGreaterThan(before);
    expect(getState().clockMax).toBeLessThan(before + 400);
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

describe("sensor history in the store", () => {
  it("records every reading, bounded at 600 samples, and hands out a stable reference between samples", () => {
    for (let i = 0; i < 650; i++) {
      applySnapshot({ ts: new Date(Date.UTC(2026, 11, 1, 9, 0, 0) + i * 1000).toISOString(), readings: [{ id: "cpu.tctl", label: "", group: "cpu", unit: "C", value: i }, { id: "drive.0.temp", label: "", group: "d", unit: "C", value: 40, device: "X" }] });
    }
    const h = getState().history;
    expect(h.ts).toHaveLength(600);
    expect(h.series["cpu.tctl"]).toHaveLength(600);
    expect(h.series["cpu.tctl"].at(-1)).toBe(649);
    expect(getState().history).toBe(h);
    applySnapshot({ ts: "2026-12-01T10:00:00Z", readings: [{ id: "cpu.tctl", label: "", group: "cpu", unit: "C", value: 1 }] });
    expect(getState().history).not.toBe(h);
    expect(getState().history.series["drive.0.temp"].at(-1)).toBeNull();
  });
});

describe("0.2 layout and prefs", () => {
  it("adds the Core headroom tile to a saved layout that predates it", () => {
    const l = mergeLayout({ order: ["gpu", "cpu"], spans: {}, hidden: {} });
    expect(l.order).toContain("headroom");
    expect(l.spans.headroom).toBe(12);
    expect(DEFAULT_LAYOUT.order).toContain("headroom");
  });
  it("keeps the integrated-GPU toggle off unless saved on", () => {
    expect(parsePrefs(null).showIgpu).toBe(false);
    expect(parsePrefs({ showIgpu: "yes" }).showIgpu).toBe(false);
    expect(parsePrefs({ showIgpu: true }).showIgpu).toBe(true);
  });
});

describe("GPU memory in the store", () => {
  it("a helper without gpu.memory (or no app core) leaves the process list empty and says why, instead of throwing", async () => {
    setState({ gpuMem: { data: null, error: null, loaded: false } });
    await refreshGpuMem();
    const g = getState().gpuMem;
    expect(g.data).toBeNull();
    expect(g.error).toBeTruthy();
    expect(g.loaded).toBe(true);
  });
  it("keeps the last answer when a later call fails", async () => {
    const data = { ts: "2026-12-01T10:00:00+07:00", adapters: [], note: "Shared memory counts under each process." };
    setState({ gpuMem: { data, error: null, loaded: true } });
    await refreshGpuMem();
    expect(getState().gpuMem.data).toBe(data);
    expect(getState().gpuMem.error).toBeTruthy();
  });
});
