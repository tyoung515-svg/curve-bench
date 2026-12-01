import { describe, expect, it } from "vitest";
import { BAND, BAND_LABEL, BAND_NOTE, bandFromHistory, bandFromRuns, classifyBusiest, faultAdvice, faultBand, isFaultKind } from "./faultband";
import type { History } from "./history";
import type { LedgerRow } from "./types";

const T0 = Date.parse("2026-12-02T03:00:00+07:00");

/** A ring of one-second samples from T0: `load(sec)` says what the busiest core (core 3; the others idle at 1 %) is doing. */
function ring(secs: number, load: (sec: number) => { usage: number; eff: number }): History {
  const ts: number[] = [];
  const series: History["series"] = {};
  const put = (id: string, v: number) => (series[id] ??= []).push(v);
  for (let s = 0; s < secs; s++) {
    ts.push(T0 + s * 1000);
    const b = load(s);
    for (let c = 0; c < 4; c++) {
      put(`cpu.core.${c}.usage`, c === 3 ? b.usage : 1);
      put(`cpu.core.${c}.eff_clock`, c === 3 ? b.eff : 400);
    }
  }
  return { ts, series };
}
const at = (sec: number): string => new Date(T0 + sec * 1000).toISOString();

describe("which band a sample is in", () => {
  it("is low under the low limit whatever the load (a capped probe at 100 % is still the low rows), high from the high limit with a heavy load", () => {
    expect(classifyBusiest(1200, 3)).toBe("low");
    expect(classifyBusiest(BAND.lowMaxMhz - 1, 100)).toBe("low");
    expect(classifyBusiest(5050, 98)).toBe("high");
    expect(classifyBusiest(BAND.highMinMhz, BAND.heavyLoadPct)).toBe("high");
    // a core that boosts for a moment at light load, or is mid-clock under load: neither
    expect(classifyBusiest(4800, 15)).toBe("mid");
    expect(classifyBusiest(BAND.lowMaxMhz, 100)).toBe("mid");
    expect(classifyBusiest(BAND.highMinMhz - 1, 100)).toBe("mid");
  });
  it("the limits are named constants with sane order", () => {
    expect(BAND.lowMaxMhz).toBeLessThan(BAND.highMinMhz);
    expect(BAND_NOTE).toMatch(/not public/);
    expect(BAND_LABEL).toEqual({ low: "idle/low band", mid: "mid band", high: "heavy load / High-Max band", unknown: "unknown" });
  });
});

describe("from the history ring", () => {
  it("labels an idle fault from the busiest core's clock and load", () => {
    const h = ring(60, () => ({ usage: 12, eff: 1400 }));
    const b = bandFromHistory(h, T0 + 30_000)!;
    expect(b).toMatchObject({ kind: "low", label: "idle/low band", source: "samples", busiest: { core: 3, effMhz: 1400, usagePct: 12 } });
    expect(b.samples).toBe(11); // 8 s before, 2 s after, one sample a second, both ends included
    expect(b.detail).toMatch(/11 samples from 8 s before to 2 s after the event \(11 low, 0 mid, 0 heavy\); the closest one has the busiest core, C3, at 12 % busy and 1\.40 GHz effective/);
  });

  it("labels a fault under heavy load as the High/Max band", () => {
    const h = ring(60, () => ({ usage: 98, eff: 5050 }));
    expect(bandFromHistory(h, T0 + 30_000)).toMatchObject({ kind: "high", label: "heavy load / High-Max band" });
  });

  it("only looks at the window around the event: a heavy burst a minute earlier does not count", () => {
    const h = ring(120, (s) => (s < 60 ? { usage: 99, eff: 5100 } : { usage: 5, eff: 900 }));
    expect(bandFromHistory(h, T0 + 100_000)!.kind).toBe("low");
    expect(bandFromHistory(h, T0 + 30_000)!.kind).toBe("high");
    // the load went away 2 s before the event: 8 s before to 2 s after is still mostly the load, by majority
    expect(bandFromHistory(h, T0 + 62_000)!.kind).toBe("high");
    expect(bandFromHistory(h, T0 + 69_000)!.kind).toBe("low");
  });

  it("goes by the majority of the samples, and a tie is the mid band (the data does not say)", () => {
    const split = ring(60, (s) => (s < 30 ? { usage: 99, eff: 5100 } : { usage: 5, eff: 900 }));
    // event at 30 s: the window is 22..32 s, 8 heavy samples (22-29) and 3 idle ones (30-32)
    const b = bandFromHistory(split, T0 + 30_000)!;
    expect([b.kind, b.samples]).toEqual(["high", 11]);
    expect(b.detail).toMatch(/(3 low, 0 mid, 8 heavy)/);
    // ten samples, five heavy and five idle: it could be either
    const alt = ring(10, (s) => (s % 2 ? { usage: 99, eff: 5100 } : { usage: 5, eff: 900 }));
    const tied = bandFromHistory(alt, T0 + 7_000)!;
    expect([tied.kind, tied.samples]).toEqual(["mid", 10]);
    expect(tied.label).toBe("mid band");
  });

  it("a core boosting at light load, or sitting mid-clock, is the mid band", () => {
    expect(bandFromHistory(ring(60, () => ({ usage: 15, eff: 4800 })), T0 + 30_000)!.kind).toBe("mid");
  });

  it("is null without a sample in the window or without per-core readings", () => {
    expect(bandFromHistory(ring(60, () => ({ usage: 5, eff: 900 })), T0 + 600_000)).toBeNull();
    expect(bandFromHistory({ ts: [T0], series: { "cpu.tctl": [50] } }, T0)).toBeNull();
    expect(bandFromHistory({ ts: [], series: {} }, T0)).toBeNull();
  });
});

describe("from the ledger's runs", () => {
  const run = (id: string, ts: string, data: Record<string, unknown>): LedgerRow => ({ id, kind: "run", ts, profile: "C10", data });

  it("a WHEA during a heavy soak or a probe is under a flat-out load", () => {
    const rows = [run("heavy", "2026-12-02T09:00:00+07:00", { test: "soak_heavy", bench: "Overnight heavy soak", started: "2026-12-02T03:00:00+07:00", ended: "2026-12-02T09:00:00+07:00" })];
    const b = bandFromRuns(rows, Date.parse("2026-12-02T04:30:00+07:00"))!;
    expect(b).toMatchObject({ kind: "high", source: "run" });
    expect(b.detail).toMatch(/during Overnight heavy soak/);
    expect(bandFromRuns(rows, Date.parse("2026-12-02T12:00:00+07:00"))).toBeNull();
    const probe = [run("p", "2026-12-01T14:50:00+07:00", { test: "probe", started: "2026-12-01T14:41:00+07:00", ended: "2026-12-01T14:50:00+07:00" })];
    expect(bandFromRuns(probe, Date.parse("2026-12-01T14:45:00+07:00"))!.kind).toBe("high");
  });

  it("a capped probe is the low band", () => {
    const capped = [run("p", "2026-12-01T14:50:00+07:00", { test: "probe", started: "2026-12-01T14:41:00+07:00", ended: "2026-12-01T14:50:00+07:00", probe: { load_kind: "low" } })];
    expect(bandFromRuns(capped, Date.parse("2026-12-01T14:45:00+07:00"))!.kind).toBe("low");
    // a failed low probe has no probe numbers, but its result says the cap was on
    const failed = [run("p", "2026-12-01T14:50:00+07:00", { test: "probe", started: "2026-12-01T14:41:00+07:00", ended: "2026-12-01T14:50:00+07:00", detail: { power_cap: { asked_pct: 50 } } })];
    expect(bandFromRuns(failed, Date.parse("2026-12-01T14:45:00+07:00"))!.kind).toBe("low");
  });

  it("a test with mixed phases (catch, a light soak) says nothing about the band", () => {
    const rows = [run("l", "2026-12-02T09:00:00+07:00", { test: "soak_light", started: "2026-12-02T03:00:00+07:00", ended: "2026-12-02T09:00:00+07:00" })];
    expect(bandFromRuns(rows, Date.parse("2026-12-02T04:30:00+07:00"))).toBeNull();
  });

  it("a crash in a run the freeze cut short is the step the crumb log ended in", () => {
    const cut = (phase: string) => [
      run("c", "2026-12-01T03:07:00+07:00", {
        test: "soak_light", bench: "Overnight light soak", started: "2026-12-01T03:07:00+07:00", ended: null, interrupted: true,
        last_crumb_at: "2026-12-01T05:41:00+07:00", unclean_shutdown_at: "2026-12-01T05:44:00+07:00", detail: { last_step: { phase, core: null, cycle: 3, sec: 1431 } },
      }),
    ];
    const t = Date.parse("2026-12-01T05:44:00+07:00");
    expect(bandFromRuns(cut("idle"), t, "unclean_shutdown")).toMatchObject({ kind: "low", source: "run" });
    expect(bandFromRuns(cut("idle"), t, "unclean_shutdown")!.detail).toMatch(/cut short in its "idle" step/);
    expect(bandFromRuns(cut("full"), t, "unclean_shutdown")!.kind).toBe("high");
    expect(bandFromRuns(cut("burst"), t, "unclean_shutdown")!.kind).toBe("mid");
    // another night's crash is not this run's
    expect(bandFromRuns(cut("idle"), Date.parse("2026-12-05T05:44:00+07:00"), "unclean_shutdown")).toBeNull();
    // and a crash is never matched with the finished-run rule
    expect(bandFromRuns([run("h", "2026-12-02T09:00:00+07:00", { test: "soak_heavy", started: "2026-12-02T03:00:00+07:00", ended: "2026-12-02T09:00:00+07:00" })], Date.parse("2026-12-02T04:30:00+07:00"), "unclean_shutdown")).toBeNull();
  });
});

describe("the band of an event", () => {
  it("prefers the samples, then the runs, then says unknown", () => {
    const h = ring(60, () => ({ usage: 12, eff: 1400 }));
    const heavyRun: LedgerRow = { id: "r", kind: "run", ts: at(100), profile: "C10", data: { test: "soak_heavy", started: at(-3600), ended: at(100) } };
    expect(faultBand(at(30), h, [heavyRun], "whea_corrected").source).toBe("samples");
    expect(faultBand(at(90), h, [heavyRun], "whea_corrected")).toMatchObject({ source: "run", kind: "high" });
    const u = faultBand(at(5000), h, [], "whea_corrected");
    expect(u).toMatchObject({ kind: "unknown", label: "unknown", source: "none", samples: 0, busiest: null });
    expect(u.detail).toMatch(/no sensor samples near this time/);
  });

  it("never reads a crash off the ring: the event is stamped when the helper found it, at the next boot", () => {
    const h = ring(60, () => ({ usage: 12, eff: 1400 }));
    const b = faultBand(at(30), h, [], "unclean_shutdown");
    expect(b.kind).toBe("unknown");
    expect(b.detail).toMatch(/logged at the next boot/);
  });

  it("an event with no usable time is unknown", () => {
    expect(faultBand("not a time", ring(5, () => ({ usage: 1, eff: 500 })), []).kind).toBe("unknown");
  });

  it("knows which event kinds are faults", () => {
    expect(["whea_corrected", "whea_fatal", "unclean_shutdown"].every(isFaultKind)).toBe(true);
    expect(["test_fail", "temp_warn", "bridge_down", undefined].some((k) => isFaultKind(k))).toBe(false);
  });
});

describe("the advice", () => {
  const band = (kind: "low" | "mid" | "high" | "unknown") => ({ kind, label: BAND_LABEL[kind], source: "samples" as const, detail: "", samples: 3, busiest: null });
  it("idle / light load: the Shaper's Min and Low rows, not the CO", () => {
    const a = faultAdvice(band("low"), { core: 1, co: -25 });
    expect(a).toMatch(/raise the Curve Shaper in the Min and Low rows by one step/);
    expect(a).toMatch(/rather than backing off core 1's CO/);
  });
  it("heavy load: back that core's CO off by one step, and say where it goes", () => {
    expect(faultAdvice(band("high"), { core: 6, co: -25 })).toMatch(/back off core 6's CO by one step \(-25 to -24\)/);
    expect(faultAdvice(band("high"), { core: 6, co: null })).toMatch(/back off core 6's CO by one step\./);
    expect(faultAdvice(band("high"), { core: 6, co: 0 })).toMatch(/\(0 to \+1\)/);
    expect(faultAdvice(band("high"))).toMatch(/back off the core's CO/);
  });
  it("mid and unknown do not pretend to know", () => {
    expect(faultAdvice(band("mid"), { core: 2 })).toMatch(/Repeat at idle and under heavy load before changing either/);
    expect(faultAdvice(band("unknown"), { core: 2 })).toMatch(/Cannot tell the Curve Shaper .* from core 2's CO/);
  });
});
