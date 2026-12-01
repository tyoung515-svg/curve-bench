// The web tool's 13 rule tests, ported one for one, plus the M1 path on the owner's seed.
import { describe, expect, it } from "vitest";
import { MEM_PLAN, MemRules as R, planCfg, planOf, railLimit, railStates, MEM_RAILS, type MemState } from "./memrules";

const near = (a: number, b: number, tol = 0.005) => expect(Math.abs(a - b), `${a} is not within ${tol} of ${b}`).toBeLessThanOrEqual(tol);
const clone = <T>(x: T): T => JSON.parse(JSON.stringify(x));

// The web tool's example `mem` (its <script id="example">), unchanged: the owner's kit without a kit max.
const EX_MEM: MemState = {
  kit: { part: "KF556C40-32", sticks: 2, gb: 32, die: "", dieTag: "guessed", rank: "dual", prate: 5600, pvolt: 1.25, pt: { cl: 40, trcd: 40, trp: 40, tras: 80 } },
  cur: { rate: 5600, div: 1, fclk: 2000, t: { cl: 40, trcd: 40, trp: 40, tras: 80, trc: 135, trfc: 824, trefi: 32768 }, v: { vsoc: 1.19, vddio: 1.26, misc: 1.1, vdd: 1.26, vddq: 1.26, vpp: 1.82 }, temp: 38.5 },
  ack: {},
  known: null,
  boots: [
    { id: "M0", when: "Day 2, 13:42", kinds: [], rate: 5600, div: 1, fclk: 2000, t: { cl: 40, trcd: 40, trp: 40, tras: 80, trc: 135, trfc: 824, trefi: 32768 },
      v: { vsoc: 1.19, vddio: 1.26, misc: 1.1, vdd: 1.26, vddq: 1.26, vpp: 1.82 }, temp: 38.5,
      ev: [{ t: "note", text: "Baseline before any memory tuning: the kit's own 5600 profile with tREFI raised to 32768. Clocks, timings, voltages and temperature read from HWiNFO; tREFI from the BIOS" }] },
  ],
};

const SIB = { id: "sib", type: "set", kind: "primaries", name: "sib", src: [], what: "", atRate: 6000, minV: 1.35, to: { cl: 40, trcd: 40, trp: 40 } };
const cfgSib = { ...MEM_PLAN, levers: [...MEM_PLAN.levers.slice(0, 2), SIB, ...MEM_PLAN.levers.slice(2)] };
const row = (P: ReturnType<typeof R.plan>, id: string) => P.rows.find((r) => r.id === id)!;
const withPass = (m: MemState): MemState => {
  const c = clone(m);
  c.boots[c.boots.length - 1].ev!.push({ t: "pass" });
  c.plan = { skip: {} };
  return c;
};
const BAD = ["post", "whea", "memerr", "crash"];

describe("MemRules (ported from the web tool)", () => {
  it("CL40 at 6000 is 13.33 ns and at 5600 is 14.29 ns", () => {
    near(R.toNs(40, 6000), 13.33);
    near(R.toNs(40, 5600), 14.29);
  });

  it("clock ladder: 6000 at 1:1 and 1:2", () => {
    const a = R.ladder(6000, 1, 2000);
    expect(a.mclk).toBe(3000);
    expect(a.uclk).toBe(3000);
    expect(a.oneToOne).toBe(true);
    near(a.fclkPerMclk!, 2 / 3);
    const b = R.ladder(6400, 2, 2133);
    expect(b.uclk).toBe(1600);
    expect(b.oneToOne).toBe(false);
    expect(R.ladder(5600, undefined, null).fclk).toBe(null);
  });

  it("refresh cost: tRFC 824 with tREFI 32768 at 5600", () => {
    const r = R.refresh(824, 32768, 5600)!;
    near(r.share * 100, 2.51, 0.01);
    near(r.trfcNs, 294.29, 0.01);
    near(r.trefiUs, 11.7, 0.01);
    near(R.refresh(824, 10920, 5600)!.share * 100, 7.55, 0.01);
    expect(R.refresh(null, 32768, 5600)).toBe(null);
    expect(R.refresh(824, 0, 5600)).toBe(null);
  });

  it("change kinds between boots", () => {
    const m0 = { rate: 5600, div: 1, fclk: 2000, t: { cl: 40, trcd: 40, trfc: 824, trefi: 32768 }, v: { vdd: 1.25 } };
    expect(R.changeKinds(m0, clone(m0))).toEqual([]);
    expect(R.changeKinds(m0, { ...m0, rate: 6000 }), "same clocks at a new rate last a different time").toEqual(["frequency", "primaries", "refresh"]);
    expect(R.changeKinds(m0, { ...m0, rate: 6000, t: R.carryAll(m0.t, 5600, 6000) }), "carried over in time").toEqual(["frequency"]);
    expect(R.changeKinds(m0, { ...m0, fclk: 2133 })).toEqual(["frequency"]);
    expect(R.changeKinds(m0, { ...m0, t: { ...m0.t, cl: 36 } })).toEqual(["primaries"]);
    expect(R.changeKinds(m0, { ...m0, t: { ...m0.t, trefi: 50000 } })).toEqual(["refresh"]);
    expect(R.changeKinds(m0, { ...m0, t: { ...m0.t, trrds: 8 } })).toEqual(["subtimings"]);
    expect(R.changeKinds(m0, { ...m0, rate: 6000, t: { ...R.carryAll(m0.t, 5600, 6000), cl: 36 }, v: { vdd: 1.35 } })).toEqual(["frequency", "primaries", "voltage"]);
    expect(R.changeKinds(m0, { ...m0, v: { vdd: 1.25, vsoc: null } })).toEqual([]);
    expect(R.changeKinds(m0, { ...m0, v: { vdd: 1.26 } }), "1.25 set reads 1.26: not a change").toEqual([]);
  });

  it("carry a timing to another data rate in time", () => {
    expect(R.carry("cl", 40, 5600, 6000), "42.86 rounds up to 43, then up to even").toBe(44);
    expect(R.carry("trcd", 40, 5600, 6000)).toBe(43);
    expect(R.carry("tras", 80, 5600, 6000)).toBe(86);
    expect(R.carry("trc", 135, 5600, 6000)).toBe(145);
    expect(R.carry("trfc", 824, 5600, 6000)).toBe(883);
    expect(R.carry("trefi", 32768, 5600, 6000), "tREFI rounds down").toBe(35108);
    expect(R.carry("trefi", 65535, 5600, 6000), "capped").toBe(65535);
    expect(R.carry("cl", 40, 6000, 6000)).toBe(40);
    expect(R.carry("cl", 44, 6000, 5600), "back down to the lower rate").toBe(42);
  });

  it("failures and retries", () => {
    const b0 = { id: "M0", rate: 6000, t: { cl: 40, trcd: 40 }, v: { vdd: 1.35 }, ev: [{ t: "pass" }] };
    const b1 = { id: "M1", rate: 6000, t: { cl: 36, trcd: 40 }, v: { vdd: 1.35 }, ev: [{ t: "memerr" }] };
    const F = R.failures([b0, b1], BAD);
    expect(F.length).toBe(1);
    expect(F[0].moves).toEqual([{ dim: "t.cl", dir: -1 }]);
    expect(R.hitsFailure({ rate: 6000, t: { cl: 36, trcd: 40 }, v: { vdd: 1.35 } }, F)!.id).toBe("M1");
    expect(R.hitsFailure({ rate: 6000, t: { cl: 34, trcd: 38 }, v: { vdd: 1.35 } }, F)!.id, "further still").toBe("M1");
    expect(R.hitsFailure({ rate: 6000, t: { cl: 38, trcd: 40 }, v: { vdd: 1.35 } }, F)).toBe(null);
    expect(R.hitsFailure({ rate: 6000, t: { cl: 36, trcd: 40 }, v: { vdd: 1.4 } }, F), "more voltage is worth a retry").toBe(null);
    expect(R.hitsFailure({ rate: 5600, t: { cl: 36, trcd: 40 }, v: { vdd: 1.35 } }, F), "a lower rate is another test").toBe(null);
  });

  it("test set on the example kit without a kit max", () => {
    const P = R.plan(withPass(EX_MEM), cfgSib);
    expect(row(P, "volt").state, "1.26 V reading counts as the rated 1.25 V").toBe("done");
    expect(P.next).toBe("rate");
    expect(row(P, "rate").set).toEqual({ rate: 6000, div: 1, fclk: 2000, t: { cl: 44, trcd: 43, trp: 43, tras: 86, trc: 145, trfc: 883, trefi: 35108 } });
    expect(row(P, "sib").state, "at 5600 the 6000 profile doesn't apply yet").toBe("na");
    expect(row(P, "cl").set).toEqual({ t: { cl: 38 } });
    expect(row(P, "wr").state).toBe("need");
    expect(row(P, "wr").need).toBe("timing");
    expect(row(P, "trim").state, "nothing to trim at the rated voltage").toBe("done");
    expect(row(P, "trim").none).toBe(true);
    expect(row(P, "soak").state).toBe("later");
  });

  it("test set with kit max 1.35 V", () => {
    const m = withPass(EX_MEM);
    m.kit.pmax = 1.35;
    const P = R.plan(m, cfgSib);
    expect(P.next).toBe("volt");
    expect(row(P, "volt").set).toEqual({ v: { vdd: 1.35, vddq: 1.35 } });
    expect(row(P, "trim").state, "not done before the voltage was raised").toBe("later");
    // after the rate step at 1.35 V
    m.cur = { ...m.cur, rate: 6000, t: R.carryAll(m.cur.t, 5600, 6000), v: { ...m.cur.v, vdd: 1.35, vddq: 1.35 } };
    m.boots.push({ id: "M1", rate: 6000, div: 1, fclk: 2000, t: { ...m.cur.t }, v: { ...m.cur.v }, ev: [{ t: "pass" }] });
    const Q = R.plan(m, cfgSib);
    expect(row(Q, "volt").state).toBe("done");
    expect(row(Q, "rate").state).toBe("done");
    expect(Q.next).toBe("sib");
    expect(row(Q, "sib").set).toEqual({ t: { cl: 40, trcd: 40, trp: 40 } });
    expect(row(Q, "cl").set).toEqual({ t: { cl: 42 } });
    expect(row(Q, "cl").stop.cl, "10 ns at 6000").toBe(30);
    expect(row(Q, "rcd").stop.trcd, "12 ns at 6000").toBe(36);
    expect(row(Q, "rfc").set!.t!.trfc, "30 ns at 6000 is 90 clocks").toBe(883 - 90);
    expect(row(Q, "refi").set).toEqual({ t: { trefi: 50000 } });
    m.cur.temp = 52;
    expect(row(R.plan(m, cfgSib), "refi").state, "warm sticks").toBe("hold");
  });

  it("a failed boot: revert first, then that step is frozen", () => {
    const m = withPass(EX_MEM);
    m.kit.pmax = 1.35;
    const good = { rate: 6000, div: 1, fclk: 2000, t: { cl: 40, trcd: 40, trp: 40, tras: 80, trc: 120, trfc: 883, trefi: 35108 }, v: { ...m.cur.v, vdd: 1.35, vddq: 1.35 } };
    m.boots.push({ id: "M1", ...clone(good), ev: [{ t: "pass" }] });
    m.boots.push({ id: "M2", ...clone(good), t: { ...good.t, cl: 38 }, ev: [{ t: "memerr" }] });
    m.cur = { ...clone(good), t: { ...good.t, cl: 38 }, temp: 40 };
    const P = R.plan(m, cfgSib);
    expect(P.next).toBe("revert");
    expect(P.revert!.failed).toBe("M2");
    expect(P.revert!.to).toBe("M1");
    expect(P.revert!.set!.t!.cl).toBe(40);
    m.cur = { ...clone(good), temp: 40 };
    const Q = R.plan(m, cfgSib);
    expect(Q.revert).toBe(null);
    expect(row(Q, "cl").state).toBe("frozen");
    expect(row(Q, "cl").failed).toBe("M2");
    expect(Q.next, "the next lever opens").toBe("rcd");
    m.plan!.skip!.rcd = true;
    expect(row(R.plan(m, cfgSib), "rcd").state).toBe("skipped");
  });

  it("voltage guard: ok, caution, blocked, accepted", () => {
    const lim = { advised: 1.35, ceiling: 1.4, tol: 0.015 };
    expect(R.rail(null, lim, null)).toBe("none");
    expect(R.rail(1.25, lim, null)).toBe("ok");
    expect(R.rail(1.36, lim, null), "a reading inside the tolerance counts as at the limit").toBe("ok");
    expect(R.rail(1.38, lim, null)).toBe("caution");
    expect(R.rail(1.41, lim, null), "ceiling tolerance").toBe("caution");
    expect(R.rail(1.45, lim, null)).toBe("blocked");
    expect(R.rail(1.45, lim, 1.45)).toBe("accepted");
    expect(R.rail(1.5, lim, 1.45), "raising past the accepted value needs a new acceptance").toBe("blocked");
    expect(R.rail(1.2, { advised: null, ceiling: null }, null)).toBe("unknown");
    expect(R.rail(1.26, { advised: 1.25, ceiling: 1.25, tol: 0.015 }, null), "1.25 V set reads 1.26 V on the sensor").toBe("ok");
    expect(R.rail(1.3, { advised: 1.25, ceiling: 1.25, tol: 0.015 }, null)).toBe("blocked");
  });

  it("temperature guard", () => {
    const th = { warn: 50, stop: 60 };
    expect(R.heat(null, th)).toBe("none");
    expect(R.heat(38.5, th)).toBe("ok");
    expect(R.heat(50, th)).toBe("warm");
    expect(R.heat(59.9, th)).toBe("warm");
    expect(R.heat(60, th)).toBe("hot");
    expect(R.heat(40, { warn: null, stop: null })).toBe("unknown");
  });

  it("three runs against three", () => {
    expect(R.threeRun([10, 10.1], [11, 11, 11], false).ready).toBe(false);
    const win = R.threeRun([10.0, 10.1, 10.2], [10.5, 10.6, 10.4], false);
    expect(win.ready && win.pass).toBe(true);
    if (win.ready) near(win.gainPct, 3.96, 0.01);
    const ov = R.threeRun([10.0, 10.1, 10.6], [10.5, 10.7, 10.8], false);
    expect(ov.ready && ov.pass, "overlap").toBe(false);
    const tiny = R.threeRun([100, 100.1, 100.2], [100.3, 100.4, 100.5], false);
    expect(tiny.ready && tiny.clear).toBe(true);
    expect(tiny.ready && tiny.pass, "under 1%").toBe(false);
    const lo = R.threeRun([70, 71, 72], [66, 67, 68], true);
    expect(lo.ready && lo.pass, "lower is better").toBe(true);
    const lo2 = R.threeRun([70, 71, 72], [73, 74, 75], true);
    expect(lo2.ready && lo2.pass).toBe(false);
    const big = R.threeRun([42200, 42500, 40200], [44000, 44100, 44050], false);
    expect(big.ready && big.pass).toBe(true);
  });

  it("replaying the example CPU ledger gives the recorded outcomes", () => {
    // the web tool's example CPU boots, reduced to their event types in order (the verdict only reads `t`)
    const ev = (...t: string[]) => t.map((x) => ({ t: x }));
    const boots: Record<string, { t: string }[]> = {
      C3: ev("whea", "crash"), C4: ev("score", "whea", "fail"), C5: ev("pass", "score"), C6: ev("note", "whea", "crash"), C7: ev("score", "pass"), C8: ev("note", "crash"),
    };
    const got = Object.fromEntries(Object.entries(boots).map(([id, ev]) => [id, R.verdict(ev, ["whea", "fail", "crash"], ["pass", "soak"])]));
    expect(got).toEqual({ C3: "failed", C4: "failed", C5: "clean", C6: "failed", C7: "clean", C8: "failed" });
    expect(R.verdict([{ t: "pass" }, { t: "score" }, { t: "memerr" }], BAD, ["pass", "soak"]), "a pass does not cancel a failure").toBe("failed");
    expect(R.verdict([{ t: "note" }], ["post"], ["pass"])).toBe("testing");
    expect(R.verdict(EX_MEM.boots[0].ev, BAD, ["pass", "soak"])).toBe("testing");
  });
});

describe("the M1 path on the owner's seed (kit max 1.35 V, signed off)", () => {
  const seed = (): MemState => {
    const m = clone(EX_MEM);
    m.kit.pmax = 1.35;
    m.boots[0].ev!.push({ t: "note", text: "Kit max 1.35 V entered on the owner's sign-off" });
    return m;
  };

  it("planCfg inserts the sibling 6000 profile after the data rate for a dual-rank KF556C40", () => {
    expect(planCfg(seed()).levers.map((l) => l.id).slice(0, 4)).toEqual(["volt", "rate", "sib", "cl"]);
    expect(planCfg({ kit: { part: "KF556C40-32", rank: "single" } }).levers.some((l) => l.id === "sib")).toBe(false);
  });

  it("M1 is DRAM VDD and VDDQ at 1.35 V, everything else as M0", () => {
    const P = planOf(seed());
    expect(P.next).toBe("volt");
    expect(P.revert).toBe(null);
    expect(P.rows.find((r) => r.id === "volt")!.set).toEqual({ v: { vdd: 1.35, vddq: 1.35 } });
  });

  it("1.35 V is at the kit's ceiling: DRAM rails are ok, not blocked; above it is blocked until accepted", () => {
    const m = seed();
    const vdd = MEM_RAILS.find((r) => r.k === "vdd")!;
    expect(railLimit(vdd, m).ceiling).toBe(1.35);
    expect(railLimit(vdd, m).advised).toBe(1.25);
    const st = railStates(m, { vdd: 1.35, vddq: 1.35, vsoc: 1.19, vddio: 1.26, misc: 1.1, vpp: 1.82 });
    expect(st.find((x) => x.r.k === "vdd")!.st).toBe("caution");
    expect(st.find((x) => x.r.k === "vsoc")!.st).toBe("ok");
    expect(railStates(m, { vdd: 1.4 }).find((x) => x.r.k === "vdd")!.st).toBe("blocked");
    expect(railStates({ ...m, ack: { vdd: { v: 1.4 } } }, { vdd: 1.4 }).find((x) => x.r.k === "vdd")!.st).toBe("accepted");
  });

  it("M1 passed: the next lever is the data rate; M1 failed: revert to M0, then the voltage step is frozen", () => {
    const m = seed();
    const m1 = { ...clone(m.boots[0]), id: "M1", v: { ...m.boots[0].v, vdd: 1.35, vddq: 1.35 }, ev: [] as { t: string }[] };
    const pass = clone(m);
    pass.boots.push({ ...clone(m1), ev: [{ t: "pass" }] });
    pass.cur = clone(pass.boots[1]);
    expect(planOf(pass).next).toBe("rate");

    const fail = clone(m);
    fail.boots.push({ ...clone(m1), ev: [{ t: "memerr" }] });
    fail.cur = clone(fail.boots[1]);
    const P = planOf(fail);
    expect(P.next).toBe("revert");
    expect(P.revert!.to).toBe("M0");
    expect(P.revert!.set!.v!.vdd).toBe(1.26);
    // reverted and recorded as M2 (= M0's values): the plan moves on at the rated voltage. The web tool's rule marks the working-voltage
    // row "done" once any boot reached the voltage, a failed one included (ported as is; see mem-report.md, open items)
    fail.boots.push({ ...clone(m.boots[0]), id: "M2", ev: [] });
    fail.cur = clone(fail.boots[2]);
    const Q = planOf(fail);
    expect(Q.revert).toBe(null);
    expect(Q.rows.find((r) => r.id === "volt")!.state).toBe("done");
    expect(Q.next).toBe("rate");
    // the data rate step at the rated voltage does not repeat what failed (M1 moved VDD up; this step keeps 1.26 V)
    expect(Q.rows.find((r) => r.id === "rate")!.set!.rate).toBe(6000);
  });
});
