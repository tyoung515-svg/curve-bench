import { describe, expect, it } from "vitest";
import { compareProbes, NEAR_END_MV_PER_STEP, previousProbes, profileCo, stepText } from "./compare";
import { probeRow, profileRow, realProbe, REAL_CO_C10, REAL_CO_C11 } from "./realprobe";
import type { ProbePick } from "./score";
import type { LedgerRow, ProbeResult } from "./types";

/** What two CO steps deeper did to each core's VID (mV): about 4 mV per step. Core 6 barely moved (1 mV per step); the rest of the chip moved normally. */
const DROP_MV = [8, 9, 8, 7, 8, 9, 2, 8, 8, 8, 9, 8, 9, 8, 8, 9];

/** The probe after the planned C11 (every core two steps deeper): VID down by DROP_MV, power down 0.2 W, core 14 starts to stretch its clock. */
const c11Probe = (over: Partial<ProbeResult> = {}): ProbeResult =>
  realProbe({ profile: "C11", ...over }, (c) => {
    const k = c.core === 14 ? { eff_mhz: 5340, clock_mhz: 5460 } : {};
    return { ...c, vid_v: Math.round((c.vid_v! - DROP_MV[c.core] / 1000) * 1000) / 1000, power_w: Math.round((c.power_w! - 0.2) * 10) / 10, ...k };
  });

const pick = (id: string, profile: string, ts: string, probe: ProbeResult): ProbePick => ({ row: probeRow(id, profile, ts, probe), probe });
const prev = pick("run-c10", "C10", "2026-12-01T14:41:00+07:00", realProbe());
const cur = pick("run-c11", "C11", "2026-12-02T09:00:00+07:00", c11Probe());

describe("probe compare on the owner's C10 and the planned C11", () => {
  const c = compareProbes(cur, prev, REAL_CO_C11, REAL_CO_C10);
  const row = (n: number) => c.rows[n];

  it("lists every core with the change in CO, VID and power", () => {
    expect(c.rows).toHaveLength(16);
    expect(c.kind).toBe("spin");
    expect([c.prev.profile, c.cur.profile, c.sameProfile, c.coKnown]).toEqual(["C10", "C11", false, true]);
    expect(row(4)).toMatchObject({ core: 4, coPrev: -25, coCur: -27, dCo: -2, vidPrev: 1.254, vidCur: 1.246, dVidMv: -8, dPowerW: -0.2 });
    expect(row(15)).toMatchObject({ coPrev: -21, coCur: -23, dCo: -2, dVidMv: -9 });
  });

  it("mV per CO step is the VID drop over the steps taken", () => {
    expect(row(4).mvPerStep).toBe(4);
    expect(row(1).mvPerStep).toBe(4.5);
    expect(row(6).mvPerStep).toBe(1);
    expect(c.medianMvPerStep).toBe(4);
  });

  it("flags a core whose VID barely drops per step as near the end of CO", () => {
    expect(c.nearEnd).toEqual([6]);
    expect(row(6).nearEnd).toBe(true);
    expect(row(5).nearEnd).toBe(false);
    expect(1).toBeLessThan(NEAR_END_MV_PER_STEP + 1); // the absolute line is about 1.5 mV per step
  });

  it("says whether stretching appeared (both threads busy, effective clock 2 % under the reported one)", () => {
    expect(row(14).stretch).toBe("appeared");
    expect(c.stretchAppeared).toEqual([14]);
    expect(row(3).stretch).toBe("none");
  });

  it("is in core order whatever order the probes list their cores", () => {
    const shuffled = pick("run-c11", "C11", cur.row.ts, { ...cur.probe, cores: [...cur.probe.cores].reverse() });
    expect(compareProbes(shuffled, prev, REAL_CO_C11, REAL_CO_C10).rows.map((r) => r.core)).toEqual(Array.from({ length: 16 }, (_, i) => i));
  });
});

describe("near the end of CO", () => {
  const withDrops = (drops: number[], co = REAL_CO_C11) =>
    compareProbes(
      pick("n", "C11", cur.row.ts, realProbe({ profile: "C11" }, (c) => ({ ...c, vid_v: Math.round((c.vid_v! - drops[c.core] / 1000) * 1000) / 1000 }))),
      prev,
      co,
      REAL_CO_C10,
    );

  it("a VID that ROSE over deeper steps is flagged, and shows a negative mV per step", () => {
    const d = Array(16).fill(8);
    d[9] = -3;
    const c = withDrops(d);
    expect(c.rows[9].mvPerStep).toBe(-1.5);
    expect(c.rows[9].nearEnd).toBe(true);
    expect(c.nearEnd).toEqual([9]);
  });

  it("is judged against the median core too: 1.8 mV per step is fine when everyone drops 2, not when everyone drops 8", () => {
    const quiet = withDrops(Array(16).fill(4)); // 2 mV per step everywhere
    expect(quiet.nearEnd).toEqual([]);
    expect(quiet.notes.join(" ")).toMatch(/median core drops only 2.0 mV per CO step/);
    const d = Array(16).fill(16); // 8 mV per step; one core drops 3.6 (1.8 per step): over the absolute 1.5 line but under 0.4 x 8 = 3.2
    d[7] = 3.6;
    expect(withDrops(d).nearEnd).toEqual([7]);
  });

  it("does not flag a core whose CO went shallower or did not change", () => {
    const co = REAL_CO_C10.map((v, i) => (i === 2 ? v + 1 : i === 3 ? v : v - 2));
    const c = withDrops(Array(16).fill(8), co);
    expect(c.rows[2]).toMatchObject({ dCo: 1, nearEnd: false });
    expect(c.rows[3]).toMatchObject({ dCo: 0, mvPerStep: null, nearEnd: false });
  });
});

describe("when something is missing", () => {
  it("a repeat on the same profile has no CO change and says so: no mV per step", () => {
    const again = pick("r2", "C10", "2026-12-01T16:00:00+07:00", realProbe({}, (c) => ({ ...c, vid_v: Math.round((c.vid_v! + 0.002) * 1000) / 1000 })));
    const c = compareProbes(again, prev, REAL_CO_C10, REAL_CO_C10);
    expect(c.sameProfile).toBe(true);
    expect(c.rows[0]).toMatchObject({ dCo: 0, dVidMv: 2, mvPerStep: null, nearEnd: false });
    expect(c.nearEnd).toEqual([]);
    expect(c.notes[0]).toMatch(/Both probes are on C10: no CO changed/);
  });

  it("without the CO of one profile the VID change is still there, and the note names the profile", () => {
    const c = compareProbes(cur, prev, null, REAL_CO_C10);
    expect(c.coKnown).toBe(false);
    expect(c.rows[4]).toMatchObject({ dVidMv: -8, coCur: null, dCo: null, mvPerStep: null });
    expect(c.notes.join(" ")).toMatch(/CO of C11 is not in the ledger: no mV per step/);
    expect(compareProbes(cur, prev, null, null).notes.join(" ")).toMatch(/CO of C11 and C10 is not in the ledger/);
  });

  it("without VIDs (no HWiNFO) the power still compares, and nothing is read as zero", () => {
    const strip = (p: ProbeResult): ProbeResult => ({ ...p, cores: p.cores.map(({ vid_v: _v, ...c }) => c) });
    const c = compareProbes({ ...cur, probe: strip(cur.probe) }, { ...prev, probe: strip(prev.probe) }, REAL_CO_C11, REAL_CO_C10);
    expect(c.rows[0]).toMatchObject({ vidPrev: null, vidCur: null, dVidMv: null, mvPerStep: null, dPowerW: -0.2 });
    expect(c.medianMvPerStep).toBeNull();
    expect(c.nearEnd).toEqual([]);
  });

  it("stretching is not judged when a probe has no usage for the less busy thread", () => {
    const old = { ...prev, probe: { ...prev.probe, cores: prev.probe.cores.map(({ usage_min_pct: _u, ...c }) => c) } };
    expect(compareProbes(cur, old, REAL_CO_C11, REAL_CO_C10).rows[14].stretch).toBe("unjudged");
  });

  it("a median over fewer than three cores with a value is not shown (one core that changed is not a typical core)", () => {
    // only C1's CO differs between C9 and C10 in the ledger: one mV-per-step number
    const co = REAL_CO_C10.map((v, i) => (i === 1 ? v + 1 : v));
    const c = compareProbes(cur, prev, co, REAL_CO_C10);
    expect(c.rows.filter((r) => r.mvPerStep !== null)).toHaveLength(1);
    expect(c.medianMvPerStep).toBeNull();
    expect(c.nearEnd).toEqual([]);
  });

  it("a core in only one of the probes still gets its row", () => {
    const fewer = { ...cur, probe: { ...cur.probe, cores: cur.probe.cores.filter((c) => c.core !== 5) } };
    const c = compareProbes(fewer, prev, REAL_CO_C11, REAL_CO_C10);
    expect(c.rows[5]).toMatchObject({ core: 5, vidPrev: 1.261, vidCur: null, dVidMv: null, mvPerStep: null, stretch: "unjudged" });
  });

  it("stretching that was there before and cleared, or is in both", () => {
    const stretchy = (p: ProbeResult, core: number): ProbeResult => ({ ...p, cores: p.cores.map((c) => (c.core === core ? { ...c, eff_mhz: 5300, clock_mhz: 5450 } : c)) });
    const both = compareProbes({ ...cur, probe: stretchy(cur.probe, 2) }, { ...prev, probe: stretchy(prev.probe, 2) }, REAL_CO_C11, REAL_CO_C10);
    expect(both.rows[2].stretch).toBe("both");
    const cleared = compareProbes(cur, { ...prev, probe: stretchy(prev.probe, 2) }, REAL_CO_C11, REAL_CO_C10);
    expect(cleared.rows[2].stretch).toBe("cleared");
  });
});

describe("which probe is the previous one", () => {
  const rows: LedgerRow[] = [
    probeRow("run-c11", "C11", "2026-12-02T09:00:00+07:00", c11Probe()),
    probeRow("run-c11-heavy", "C11", "2026-12-02T08:00:00+07:00", { ...c11Probe(), load_kind: "heavy" }),
    probeRow("run-c10-low", "C10", "2026-12-01T20:00:00+07:00", { ...realProbe(), load_kind: "low" }),
    probeRow("run-c10-b", "C10", "2026-12-01T15:30:00+07:00", realProbe()),
    probeRow("run-c10", "C10", "2026-12-01T14:41:00+07:00", realProbe()),
    probeRow("run-c9", "C9", "2026-11-30T21:00:00+07:00", realProbe({ profile: "C9", load: "2 threads (both SMT siblings), spin, pinned", load_kind: undefined })),
    { id: "catch", kind: "run", ts: "2026-11-30T22:00:00+07:00", profile: "C9", data: { bench: "Catch test" } },
    { id: "ev", kind: "event", ts: "2026-11-30T22:00:00+07:00", profile: "C9", data: {} },
  ];
  const now: ProbePick = { row: rows[0], probe: rows[0].data.probe as ProbeResult };

  it("is the next older probe of the same load kind, newest first, whatever its profile", () => {
    expect(previousProbes(rows, now).map((p) => p.row.id)).toEqual(["run-c10-b", "run-c10", "run-c9"]);
    // a probe from before the load kinds existed is a spin
    expect(previousProbes(rows, { row: rows[1], probe: rows[1].data.probe as ProbeResult }).map((p) => p.row.id)).toEqual([]);
    expect(previousProbes(rows, { row: rows[2], probe: rows[2].data.probe as ProbeResult }).map((p) => p.row.id)).toEqual([]);
  });

  it("never offers the probe itself or a newer one", () => {
    const old: ProbePick = { row: rows[4], probe: rows[4].data.probe as ProbeResult };
    expect(previousProbes(rows, old).map((p) => p.row.id)).toEqual(["run-c9"]);
  });
});

describe("profile rows", () => {
  const rows = [profileRow("C10", REAL_CO_C10, "2026-12-01T10:00:00+07:00"), profileRow("C11", REAL_CO_C11, "2026-12-02T08:00:00+07:00"), { ...profileRow("C9", [1, 2], "2026-11-30T20:13:00+07:00"), id: "p9", profile: "C9" }];
  it("finds the CO list of a profile by id or by the profile name", () => {
    expect(profileCo(rows, "C10")).toEqual(REAL_CO_C10);
    expect(profileCo(rows, "C11")).toEqual(REAL_CO_C11);
    expect(profileCo(rows, "C9")).toEqual([1, 2]);
    expect(profileCo(rows, "C12")).toBeNull();
    expect(profileCo(rows, null)).toBeNull();
  });
  it("takes the newest row of a name and ignores rows without a usable CO list", () => {
    const more = [...rows, profileRow("C10", REAL_CO_C11, "2026-12-03T10:00:00+07:00"), { id: "C13", kind: "profile", ts: "2026-12-03T10:00:00+07:00", profile: "C13", data: { co: ["x"] } }, { id: "C14", kind: "run", ts: "2026-12-03T10:00:00+07:00", profile: "C14", data: { co: [1] } }];
    expect(profileCo(more, "C10")).toEqual(REAL_CO_C11);
    expect(profileCo(more, "C13")).toBeNull();
    expect(profileCo(more, "C14")).toBeNull();
  });
});

describe("text", () => {
  it("writes steps with a real minus sign", () => {
    expect([stepText(-2), stepText(1), stepText(0), stepText(null)]).toEqual(["−2", "+1", "0", "–"]);
  });
});
