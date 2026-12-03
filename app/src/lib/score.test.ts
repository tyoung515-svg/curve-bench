import { describe, expect, it } from "vitest";
import {
  ccdOf,
  collectErrors,
  loadKindOf,
  MARGIN_ROUND_MV,
  marginText,
  MAX_REASONS,
  median,
  MIN_PEERS,
  parseProbe,
  pickProbe,
  scoreCores,
  stepsForMargin,
  STEP1_MV,
  STEP2_MV,
  suggestionText,
  VID_MISSING_TEXT,
  type CoreError,
  type CoreScore,
  type ScoreInput,
} from "./score";
import { probeRow, realProbe, REAL_CO_C10, REAL_ERRORS } from "./realprobe";
import type { CbEvent, LedgerRow, ProbeCore, ProbeResult } from "./types";

const input = (over: Partial<ScoreInput> = {}): ScoreInput => ({ probe: realProbe(), coreCount: 16, ccdCount: 2, co: REAL_CO_C10, errors: REAL_ERRORS, profile: "C10", ...over });
const err = (core: number, over: Partial<CoreError> = {}): CoreError => ({ core, kind: "whea", ts: "2026-11-29T18:40:00+07:00", profile: "C9", ...over });
const text = (c: CoreScore): string => c.reasons.map((r) => r.text).join(" | ");
const cores = (s: CoreScore[], pick: (c: CoreScore) => boolean): number[] => s.filter(pick).map((c) => c.core);

describe("CCD of a core", () => {
  it("splits the cores evenly over the CCDs in order", () => {
    expect(ccdOf(0, 16, 2)).toBe(0);
    expect(ccdOf(7, 16, 2)).toBe(0);
    expect(ccdOf(8, 16, 2)).toBe(1);
    expect(ccdOf(15, 16, 2)).toBe(1);
    expect(ccdOf(5, 6, 1)).toBe(0);
    expect(ccdOf(11, 12, 2)).toBe(1);
  });
  it("median", () => {
    expect(median([3, 1, 2])).toBe(2);
    expect(median([4, 1, 3, 2])).toBe(2.5);
  });
});

describe("score v2 on the owner's real probe (9950X, C10)", () => {
  const s = scoreCores(input());

  it("holds C0, C1 and C12; two steps for C4-C7, C8, C14 and C15; one step for the rest", () => {
    expect(cores(s, (c) => c.label === "hold")).toEqual([0, 1, 12]);
    expect(cores(s, (c) => c.steps === 2)).toEqual([4, 5, 6, 7, 8, 14, 15]);
    expect(cores(s, (c) => c.steps === 1)).toEqual([2, 3, 9, 10, 11, 13]);
    expect(cores(s, (c) => c.label === "candidate")).toEqual([2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15]);
    expect(cores(s, (c) => c.label === "nodata")).toEqual([]);
  });

  it("the basis is the VID margin above the CCD floor, in mV", () => {
    expect(s.map((c) => c.marginMv)).toEqual([6, 0, 35, 38, 40, 47, 95, 84, 29, 12, 17, 15, 0, 10, 45, 33]);
    // the floors: CCD0 is the WHEA core (also its lowest VID), CCD1 its lowest VID (nobody there has a fault)
    expect(s[0].floor).toEqual({ ccd: 0, vid: 1.214, core: 1, edge: true });
    expect(s[12].floor).toEqual({ ccd: 1, vid: 1.236, core: 12, edge: false });
  });

  it("the old rule is gone: the lowest VIDs are NOT candidates, with or without the error history", () => {
    // C0 asks for 1.220 V (the second lowest of CCD0) and used to score best; C1 is the lowest
    expect(s[0].label).toBe("hold");
    expect(s[0].steps).toBe(0);
    const clean = scoreCores(input({ errors: [] }));
    expect(clean[0].label).toBe("hold"); // 6 mV over the floor (core 1, now only "the lowest VID")
    expect(clean[1].label).toBe("hold"); // the floor itself
    expect(clean[1].marginMv).toBe(0);
    expect(clean[1].floor?.edge).toBe(false);
    expect(clean[12].label).toBe("hold");
    // and the highest VIDs, which used to look worst, are the ones with room
    expect(clean[6].label).toBe("candidate");
    expect(clean[6].score!).toBeGreaterThan(clean[0].score!);
  });

  it("WHEA history forces hold, whatever the margin says, and the score is still shown", () => {
    // C1 (1.214 V) and C6 (1.309 V) both have a fault: the floor is the lower of them, and C6 asks for 95 mV more than it: a huge margin
    const withErr = scoreCores(input({ errors: [err(1), err(6)] }));
    expect(withErr[6].marginMv!).toBeGreaterThan(STEP2_MV);
    expect(withErr[6].label).toBe("hold");
    expect(withErr[6].steps).toBe(0);
    expect(withErr[6].suggestedCo).toBeNull();
    expect(withErr[6].score).not.toBeNull();
    expect(withErr[6].reasons[0].text).toMatch(/1 WHEA error on this core.*hold, whatever the margin says/);
    expect(withErr[6].reasons[0].text).toMatch(/on C9, not the current profile \(C10\)/);
    // the other cores are judged as before
    expect(withErr[4].steps).toBe(2);
  });

  it("the card text: the suggestion names the step count and the CO to try", () => {
    expect(suggestionText(s[4])).toBe("2 steps: CO -25 to -27");
    expect(suggestionText(s[9])).toBe("1 step: CO -22 to -23");
    expect(s[4].suggestedCo).toBe(-27);
    expect(s[8].suggestedCo).toBe(-23);
    expect(s[13].suggestedCo).toBe(-25);
    expect(s[0].suggestedCo).toBeNull();
  });

  it("the deepest CO of a CCD no longer decides hold, it sets the pace: one step at a time for the core already deepest", () => {
    // C2 and C3 are at -26, the deepest of CCD0, with 35 and 38 mV of margin: the margin asks for two, the pace allows one (-27)
    for (const i of [2, 3]) {
      expect(s[i].label).toBe("candidate");
      expect(s[i].steps).toBe(1);
      expect(s[i].paced).toBe(true);
      expect(s[i].suggestedCo).toBe(-27);
      expect(text(s[i])).toMatch(/margin asks for 2, but CCD0's deepest CO is -26 and a suggestion stops one step past it/);
    }
    // C4 is one step shallower than the deepest: two steps end at -27, one past it: allowed
    expect(s[4].paced).toBe(false);
    // C13 sits at CCD1's deepest (-24) with a small margin: one step is what it asks for anyway
    expect(s[13].paced).toBe(false);
    // without a CO nothing paces anything: C2 gets what its margin asks for
    const noCo = scoreCores(input({ co: null }));
    expect(noCo[2].steps).toBe(2);
    expect(noCo[2].suggestedCo).toBeNull();
    expect(text(noCo[2])).toMatch(/the CO now is not readable/);
  });

  it("each card says its margin and leads with the reasons that drove it (at most three)", () => {
    expect(s[4].reasons).toHaveLength(MAX_REASONS);
    expect(s[4].reasons[0].text).toBe("VID 1.254 V is +40 mV over the CCD0 floor (1.214 V, WHEA history on core 1: the known edge)");
    expect(s[4].reasons[1].text).toBe("Suggestion: 2 steps: CO -25 to -27");
    expect(s[9].reasons[0].text).toBe("VID 1.248 V is +12 mV over the CCD1 floor (1.236 V, core 12, the lowest VID of the CCD)");
    // the floor core itself, and the WHEA core: said plainly
    expect(s[12].reasons[0].text).toMatch(/^This core is the CCD1 floor \(1.236 V, the lowest VID of the CCD\)/);
    expect(s[1].reasons.map((r) => r.text).join(" | ")).toMatch(/12 WHEA errors on this core/);
    expect(s[1].reasons.map((r) => r.text).join(" | ")).toMatch(/This core is the CCD0 floor \(1.214 V, it has error history: the known edge\)/);
    expect(text(s[0])).toMatch(/Hold: under 10 mV over the floor/);
  });

  it("margins are rounded to 5 mV before they meet the lines, and the reason says when that made the difference", () => {
    expect(MARGIN_ROUND_MV).toBe(5);
    expect([STEP1_MV, STEP2_MV]).toEqual([10, 30]);
    // 29 mV (C8) counts as 30; 12 (C9) as 10; 6 (C0) as 5 (under the line)
    expect([stepsForMargin(29), stepsForMargin(12), stepsForMargin(6), stepsForMargin(7), stepsForMargin(8)]).toEqual([2, 1, 0, 0, 1]);
    expect([stepsForMargin(27), stepsForMargin(28), stepsForMargin(10), stepsForMargin(-5), stepsForMargin(95)]).toEqual([1, 2, 1, 0, 2]);
    expect(s[8].marginMv).toBe(29);
    expect(s[8].steps).toBe(2);
    expect(s[8].reasons[0].text).toMatch(/\+29 mV over .* \(counts as 30 mV: margins are rounded to 5 mV\)/);
    expect(s[9].reasons[0].text).not.toMatch(/counts as/); // 12 -> 10 changes nothing (still one step)
  });

  it("the score is a number from 0 to 100 that follows the margin", () => {
    const sc = s.map((c) => c.score!);
    for (const x of sc) {
      expect(x).toBeGreaterThanOrEqual(0);
      expect(x).toBeLessThanOrEqual(100);
    }
    expect(s[6].score!).toBeGreaterThan(s[4].score!);
    expect(s[4].score!).toBeGreaterThan(s[2].score!);
    expect(s[2].score!).toBeGreaterThan(s[0].score!);
    expect(s[12].score!).toBeLessThan(25);
    // the clock and power terms only nudge it: C4 is at the CCD0 median clock (0.05) and 0.05 W over its power median: 100 * (0.8 * 40/60 + 0.05 + 0.05)
    expect(s[4].score).toBe(63);
  });
});

describe("the floor", () => {
  it("is the VID of the core with a fault, even when another core asks for less: the fault is the only evidence of the edge", () => {
    // WHEA on C5 (1.261): the floor of CCD0 is 1.261, and the cores under it are under the known edge
    const s = scoreCores(input({ errors: [err(5)] }));
    expect(s[0].floor).toEqual({ ccd: 0, vid: 1.261, core: 5, edge: true });
    expect(s[2].marginMv).toBe(-12);
    expect(s[2].label).toBe("hold");
    expect(text(s[2])).toMatch(/12 mV UNDER the CCD0 floor \(1.261 V, WHEA history on core 5: the known edge\)/);
    expect(s[6].marginMv).toBe(48);
    expect(s[6].steps).toBe(2);
    expect(s[5].label).toBe("hold");
  });

  it("with several cores with a fault, the lowest of them; a failed test counts like a WHEA", () => {
    const s = scoreCores(input({ errors: [err(5), err(7, { kind: "test_fail" })] }));
    expect(s[0].floor).toMatchObject({ vid: 1.261, core: 5 });
    const onlyTest = scoreCores(input({ errors: [err(4, { kind: "test_fail" })] }));
    expect(onlyTest[0].floor).toMatchObject({ vid: 1.254, core: 4, edge: true });
    expect(text(onlyTest[5])).toMatch(/a failed test on core 4: the known edge/);
  });

  it("is a per-CCD thing: a faulty CCD0 does not move CCD1's floor", () => {
    const s = scoreCores(input({ errors: [err(1)] }));
    expect(s[8].floor).toMatchObject({ ccd: 1, core: 12, edge: false });
  });

  it("leaves out a core that did not run at the CCD's clock or stretched: its VID was asked at another clock", () => {
    // C13 asks for 1.20 V, but at 5200 MHz while the CCD ran 5450: it must not become the floor and is not compared
    const p = realProbe({}, (c) => (c.core === 13 ? { ...c, eff_mhz: 5200, clock_mhz: 5210, vid_v: 1.2 } : c));
    const s = scoreCores(input({ probe: p }));
    expect(s[8].floor).toMatchObject({ core: 12, vid: 1.236 });
    expect(s[13].label).toBe("nodata");
    expect(s[13].marginMv).toBeNull();
    expect(s[13].score).toBeNull();
    expect(text(s[13])).toMatch(/Not at the same clock: 5200 MHz against the CCD1 median 5450 MHz/);
    // clock stretching: both threads busy and the effective clock 2.5 % under the reported one
    const st = realProbe({}, (c) => (c.core === 10 ? { ...c, eff_mhz: 5300, clock_mhz: 5436, vid_v: 1.2 } : c));
    const t = scoreCores(input({ probe: st }));
    expect(t[10].stretching).toBe(true);
    expect(t[10].label).toBe("hold");
    expect(t[10].steps).toBe(0);
    expect(t[10].reasons[0].text).toMatch(/^Clock stretching: the effective clock is 2.5 % below the reported clock with both threads at 99 % usage or more/);
    expect(t[8].floor).toMatchObject({ core: 12 });
  });

  it("needs MIN_PEERS cores with a VID in the CCD, otherwise there is no floor and no suggestion", () => {
    const p = realProbe();
    p.cores = p.cores.filter((c) => c.core < 8 || c.core < 8 + (MIN_PEERS - 1));
    const s = scoreCores(input({ probe: p }));
    expect(s[8].label).toBe("nodata");
    expect(s[8].floor).toBeNull();
    expect(s[8].notes.join(" ")).toMatch(/Fewer than 3 cores of CCD1 have a VID/);
    expect(s[0].label).toBe("hold");
    expect(s[4].label).toBe("candidate");
  });
});

describe("without a VID", () => {
  const noVid = realProbe({}, (c) => {
    const { vid_v: _v, ...rest } = c;
    return rest;
  });

  it("says so and ranks nothing: no label, no score, no suggestion (the clock and power are the same on every core at Fmax)", () => {
    const s = scoreCores(input({ probe: noVid, errors: [] }));
    for (const c of s) {
      expect(c.label).toBe("nodata");
      expect(c.score).toBeNull();
      expect(c.marginMv).toBeNull();
      expect(c.steps).toBe(0);
      expect(c.vidMissing).toBe(true);
      expect(c.notes).toContain(VID_MISSING_TEXT);
      expect(c.reasons.map((r) => r.text)).toContain(VID_MISSING_TEXT);
    }
    expect(text(s[3])).toMatch(/Without a VID nothing ranks the cores/);
    expect(VID_MISSING_TEXT).toBe("VID not available (per-core VID comes from the SMU on supported CPUs, otherwise from HWiNFO with shared memory on)");
  });

  it("error history and stretching still hold", () => {
    const s = scoreCores(input({ probe: noVid }));
    expect(s[1].label).toBe("hold");
    expect(s[1].score).toBeNull();
    expect(text(s[1])).toMatch(/12 WHEA errors/);
    const st = realProbe({}, (c) => {
      const { vid_v: _v, ...rest } = c;
      return c.core === 3 ? { ...rest, eff_mhz: 5300, clock_mhz: 5450 } : rest;
    });
    expect(scoreCores(input({ probe: st, errors: [] }))[3].label).toBe("hold");
  });
});

describe("other inputs", () => {
  it("gives 'no data' for a core missing from the probe, and keeps the error hold on it", () => {
    const p = realProbe();
    p.cores = p.cores.filter((c) => c.core !== 7);
    const s = scoreCores(input({ probe: p, errors: [err(7)] }));
    expect(s[7].label).toBe("hold");
    expect(s[7].score).toBeNull();
    const s2 = scoreCores(input({ probe: p, errors: [] }));
    expect(s2[7].label).toBe("nodata");
    expect(s2[7].reasons[0].text).toMatch(/not in the probe/);
    // the other cores of its CCD are still compared with each other
    expect(s2[6].label).toBe("candidate");
  });

  it("without a probe: no scores, but a WHEA core is still hold", () => {
    const s = scoreCores(input({ probe: null, errors: [err(1)] }));
    expect(s[0]).toMatchObject({ label: "nodata", score: null, marginMv: null });
    expect(s[1].label).toBe("hold");
    expect(s[0].reasons[0].text).toBe("No probe yet");
  });

  it("does not judge the gap at light load, and says why", () => {
    const p = realProbe({}, (c) => (c.core === 4 ? { ...c, eff_mhz: 3000, usage_pct: 40, usage_min_pct: 12 } : c));
    const s = scoreCores(input({ probe: p }));
    expect(s[4].stretching).toBe(false);
    expect(s[4].notes.join(" ")).toMatch(/less busy thread was at 12 % usage/);
  });

  it("does not judge a core at all when the probe has no usage_min: nothing is flagged, and the note says why", () => {
    const p = realProbe({}, (c) => {
      const { usage_min_pct: _u, ...rest } = c;
      return c.core === 11 ? { ...rest, eff_mhz: 2800, clock_mhz: 5620 } : rest;
    });
    const s = scoreCores(input({ probe: p }));
    for (const c of s) expect(c.stretching).toBe(false);
    expect(s[11].notes.join(" ")).toMatch(/can't judge with one thread idle/);
  });

  it("never returns a score outside 0..100 or more than three reasons, however wild the numbers", () => {
    const wild = realProbe({}, (c) => ({ ...c, eff_mhz: c.core % 2 ? 6500 : 5400, vid_v: c.core % 2 ? 0.9 : 1.6, power_w: c.core % 2 ? 1 : 30 }));
    for (const c of scoreCores(input({ probe: wild, errors: [err(0), err(1)] }))) {
      if (c.score !== null) {
        expect(c.score).toBeGreaterThanOrEqual(0);
        expect(c.score).toBeLessThanOrEqual(100);
      }
      expect(c.reasons.length).toBeLessThanOrEqual(MAX_REASONS);
    }
  });

  it("works on a CPU with one CCD and on fewer cores", () => {
    const p: ProbeResult = { ...realProbe(), cores: realProbe().cores.slice(0, 6) };
    const s = scoreCores({ probe: p, coreCount: 6, ccdCount: 1, co: REAL_CO_C10.slice(0, 6), errors: [], profile: "C10" });
    expect(s).toHaveLength(6);
    expect(s[0].floor).toMatchObject({ ccd: 0, core: 1 });
    expect(s[5].label).toBe("candidate");
  });
});

describe("stored data", () => {
  const run = (id: string, ts: string, profile: string | null, data: Record<string, unknown>): LedgerRow => ({ id, kind: "run", ts, profile, data });
  it("parses a probe defensively", () => {
    expect(parseProbe(null)).toBeNull();
    expect(parseProbe({ cores: "x" })).toBeNull();
    expect(parseProbe({ cores: [{ nope: 1 }] })).toBeNull();
    expect(parseProbe({ secs_per_core: 15, load: "x", cores: [{ core: 0, samples: 3, eff_mhz: 5000 }, { bad: 1 }] })?.cores).toHaveLength(1);
    const k = parseProbe({ secs_per_core: 15, load: "x", load_kind: "low", max_cpu_state_pct: 50, kernel: "avx2+fma", cores: [{ core: 0, samples: 3 }] });
    expect(k).toMatchObject({ load_kind: "low", max_cpu_state_pct: 50, kernel: "avx2+fma" });
  });

  it("knows the load kind of a probe, also from the text of one that predates the field", () => {
    expect(loadKindOf({ load_kind: "heavy" })).toBe("heavy");
    expect(loadKindOf({ load_kind: "low" })).toBe("low");
    expect(loadKindOf({ load: "2 threads (both SMT siblings), spin, pinned" })).toBe("spin");
    expect(loadKindOf({ load: "2 threads (both SMT siblings), heavy (AVX2/FMA), pinned" })).toBe("heavy");
    expect(loadKindOf({ load: "2 threads (both SMT siblings), spin, max processor state 50 %, pinned" })).toBe("low");
    expect(loadKindOf({})).toBe("spin");
    expect(loadKindOf({ load_kind: "weird", load: "1 thread, spin, pinned" })).toBe("spin");
  });

  it("picks the newest probe of the current profile, and of the load kind asked for", () => {
    const heavy = { ...realProbe(), load_kind: "heavy" };
    const rows = [
      run("catch", "2026-11-30T22:00:00+07:00", "C9", { bench: "Catch test" }),
      run("p-c8", "2026-11-30T21:00:00+07:00", "C8", { probe: realProbe() }),
      probeRow("p-c9-heavy", "C9", "2026-11-30T20:30:00+07:00", heavy),
      run("p-c9-new", "2026-11-30T20:00:00+07:00", "C9", { probe: realProbe() }),
      run("p-c9-old", "2026-11-29T20:00:00+07:00", "C9", { probe: realProbe() }),
    ];
    const r = pickProbe(rows, "C9");
    expect(r.pick?.row.id).toBe("p-c9-heavy"); // the newest of any kind
    expect(r.kinds).toEqual(["heavy", "spin"]);
    expect(r.others).toEqual(["C8"]);
    expect(pickProbe(rows, "C9", "spin").pick?.row.id).toBe("p-c9-new");
    expect(pickProbe(rows, "C9", "low").pick).toBeNull();
    expect(pickProbe(rows, "C10")).toEqual({ pick: null, others: ["C8", "C9"], kinds: [] });
    expect(pickProbe(rows, null).pick?.row.id).toBe("p-c8");
  });

  const ev = (over: Partial<CbEvent>): CbEvent => ({ id: "e", ts: "2026-11-29T18:40:00+07:00", level: "warn", kind: "whea_corrected", title: "t", detail: "", profile: "C3", source: "s", ...over });
  it("collects WHEA and failed-test events that name a core, once each", () => {
    const e1 = ev({ id: "1", core: 1 });
    const errs = collectErrors(
      [e1],
      [ev({ id: "2", kind: "unclean_shutdown", core: 4 }), ev({ id: "3", core: undefined }), ev({ id: "4", kind: "test_fail", core: 6, ts: "2026-11-30T10:00:00+07:00" })],
      [
        { id: "x", kind: "event", ts: e1.ts, profile: "C3", data: { kind: "whea_corrected", core: 1 } },
        { id: "y", kind: "event", ts: "2026-11-25T10:00:00+07:00", profile: "C3", data: { title: "Corrected machine check (WHEA 47)", core: 9 } },
        { id: "z", kind: "event", ts: "2026-11-25T11:00:00+07:00", profile: "C3", data: { kind: "bridge_down", core: 2 } },
        { id: "w", kind: "run", ts: "2026-11-25T11:00:00+07:00", profile: "C3", data: { core: 2 } },
      ],
    );
    expect(errs.map((e) => [e.core, e.kind])).toEqual([
      [9, "whea"],
      [1, "whea"],
      [6, "test_fail"],
    ]);
  });
});

// a probe core helper used above must stay in step with the shape of the stored rows
describe("test data", () => {
  it("the real probe is the table the owner gave", () => {
    const p: ProbeCore[] = realProbe().cores;
    expect(p).toHaveLength(16);
    expect(p.map((c) => c.vid_v)).toEqual([1.22, 1.214, 1.249, 1.252, 1.254, 1.261, 1.309, 1.298, 1.265, 1.248, 1.253, 1.251, 1.236, 1.246, 1.281, 1.269]);
    expect(p.map((c) => c.power_w)).toEqual([7.2, 7.3, 7.8, 7.8, 7.9, 8.0, 9.2, 8.9, 7.4, 7.2, 7.4, 7.4, 7.1, 7.2, 7.9, 7.7]);
    expect(REAL_CO_C10).toEqual([-26, -25, -26, -26, -25, -25, -25, -25, -21, -22, -22, -21, -24, -24, -21, -21]);
  });
});

describe("the card's margin text", () => {
  const s = scoreCores(input());
  it("says the margin over the floor, the floor itself, and what is under a known edge", () => {
    expect(marginText(s[4])).toBe("+40 mV over floor");
    expect(marginText(s[8])).toBe("+29 mV over floor");
    expect(marginText(s[1])).toBe("the floor");
    expect(marginText(s[12])).toBe("the floor");
    const under = scoreCores(input({ errors: [err(5)] }));
    expect(marginText(under[2])).toBe("12 mV under the edge");
  });
  it("says why there is no margin", () => {
    const noVid = scoreCores(input({ probe: realProbe({}, ({ vid_v: _v, ...c }) => c) }));
    expect(marginText(noVid[3])).toBe("no VID");
    expect(marginText(scoreCores(input({ probe: null }))[3])).toBe("no data");
    const far = scoreCores(input({ probe: realProbe({}, (c) => (c.core === 13 ? { ...c, eff_mhz: 5200, clock_mhz: 5210 } : c)) }));
    expect(marginText(far[13])).toBe("not compared");
  });
});
