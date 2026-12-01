import { describe, expect, it } from "vitest";
import { cpuTimeline, inEffectAt, memoryTimeline, profileName, retagsOf, taggedProfile } from "./ledgerview";
import { bootRow, bootToRecord, dimmPeaks, liveBoot, memFromRows, mismatches, nextBootId, plannedBoot, resultRows, testMem5Recipe, verdictOf } from "./memledger";
import { planOf } from "./memrules";
import type { Index } from "./sensors";
import type { LedgerRow, Reading } from "./types";
import { profileInEffect } from "./store";

const row = (id: string, kind: string, ts: string, profile: string | null, data: Record<string, unknown>): LedgerRow => ({ id, kind, ts, profile, data });

// The owner's ledger as imported (M0 and the kit row), plus the CPU rows that showed the tagging bugs.
const SEED: LedgerRow[] = [
  row("M0", "profile", "2026-11-30T13:42:00+07:00", "M0", {
    domain: "memory", rate: 5600, div: 1, fclk: 2000, t: { cl: 40, trcd: 40, trp: 40, tras: 80, trc: 135, trfc: 824, trefi: 32768 },
    v: { vsoc: 1.19, vddio: 1.26, misc: 1.1, vdd: 1.26, vddq: 1.26, vpp: 1.82 }, temp: 38.5, kinds: [], public: { when_ts: "2026-11-30T13:42:00+07:00" },
  }),
  row("M0-ev1", "event", "2026-11-30T13:42:00+07:00", "M0", { domain: "memory", boot: "M0", t: "note", text: "Baseline" }),
  row("mem-kit", "event", "2026-11-30T13:42:00+07:00", null, {
    domain: "memory", t: "kit", kit: { part: "KF556C40-32", sticks: 2, gb: 32, die: "", dieTag: "guessed", rank: "dual", prate: 5600, pvolt: 1.25, pmax: 1.35, pt: { cl: 40, trcd: 40, trp: 40, tras: 80 } },
    plan: { skip: {} }, ack: {}, known: null,
  }),
  row("C9", "profile", "2026-11-30T20:00:00+07:00", "C9", { status: "entered", public: { when_ts: "2026-11-30T20:13:00+07:00" } }),
  row("C10", "profile", "2026-12-01T10:00:00+07:00", "C10", { status: "testing" }),
  row("C11", "profile", "2026-12-01T15:00:00+07:00", "C11", { status: "planned" }),
  row("C12-entered", "profile", "2026-12-01T17:00:00+07:00", "C12", { status: "testing" }),
  row("C12-r2", "profile", "2026-12-01T18:30:00+07:00", "C12", { status: "draft" }),
];

const rd = (id: string, unit: string, value: number, source = "hwinfo"): Reading => ({ id, label: id, group: "mem", unit, value, source });
const ixOf = (rs: Reading[]): Index => Object.fromEntries(rs.map((r) => [r.id, r]));

// what the bridge sends on the owner's PC once M1 (VDD/VDDQ 1.35 V) is entered
const LIVE_M1 = ixOf([
  rd("mem.mclk", "MHz", 2800.2), rd("mem.uclk", "MHz", 2800), rd("mem.fclk", "MHz", 2000),
  rd("mem.timing.cl", "clk", 40), rd("mem.timing.trcd", "clk", 40), rd("mem.timing.trp", "clk", 40), rd("mem.timing.tras", "clk", 80),
  rd("mem.timing.trc", "clk", 135), rd("mem.timing.trfc", "clk", 824), rd("mem.timing.cr", "clk", 1),
  rd("cpu.vsoc", "V", 1.19), rd("cpu.vddio", "V", 1.264), rd("cpu.vmisc", "V", 1.1),
  rd("mem.dimm.A2.vdd", "V", 1.355), rd("mem.dimm.B2.vdd", "V", 1.35), rd("mem.dimm.A2.vddq", "V", 1.35), rd("mem.dimm.B2.vddq", "V", 1.345),
  rd("mem.dimm.A2.vpp", "V", 1.82), rd("mem.dimm.B2.vpp", "V", 1.82), rd("mem.dimm.A2.temp", "C", 39.5), rd("mem.dimm.B2.temp", "C", 40.25),
  rd("mem.dimm.A2.pmic_hot", "flag", 0), rd("mem.dimm.B2.pmic_ov", "flag", 1),
]);

describe("timelines and tags", () => {
  it("M0 is on the memory timeline, never the CPU one; planned and draft rows are not in effect", () => {
    expect(cpuTimeline(SEED).map((e) => e.name)).toEqual(["C9", "C10", "C12"]);
    expect(memoryTimeline(SEED).map((e) => e.name)).toEqual(["M0"]);
    expect(profileName(SEED.find((r) => r.id === "C12-r2")!)).toBe("C12");
  });

  it("the profile in effect: C10 between the planned C11 and C12, C12 (not C12-r2) after", () => {
    const at = (s: string) => new Date(s).getTime();
    expect(profileInEffect(SEED, at("2026-12-01T15:49:30+07:00"))?.id).toBe("C10");
    expect(profileInEffect(SEED, at("2026-12-01T19:00:00+07:00"))?.id).toBe("C12-entered");
    expect(inEffectAt(memoryTimeline(SEED), at("2026-12-01T19:00:00+07:00"))?.name).toBe("M0");
  });

  it("retag corrections: the newest wins and the run keeps its own tag underneath", () => {
    const run = row("run-run-20261201-154930-1", "run", "2026-12-01T15:52:00+07:00", "C11", { test: "probe" });
    const c1 = row("e1", "event", "2026-12-02T08:00:00+07:00", "C10", { correction: "retag", target: run.id, from: "C11", to: "C10", reason: "C11 was only planned" });
    const r = retagsOf([run, c1]);
    expect(taggedProfile(run, r)).toBe("C10");
    expect(r.get(run.id)?.from).toBe("C11");
    expect(taggedProfile(row("x", "run", "2026-12-01T16:00:00+07:00", "C10", {}), r)).toBe("C10");
  });
});

describe("the memory ledger from rows", () => {
  it("kit, boots and cur from the imported seed", () => {
    const L = memFromRows(SEED);
    expect(L.state.kit.part).toBe("KF556C40-32");
    expect(L.state.kit.pmax).toBe(1.35);
    expect(L.state.boots.map((b) => b.id)).toEqual(["M0"]);
    expect(L.state.boots[0].ev).toEqual([{ t: "note", text: "Baseline" }]);
    expect(L.state.cur.v!.vdd).toBe(1.26);
    expect(verdictOf(L.state.boots[0])).toBe("testing");
    expect(nextBootId(L.state.boots)).toBe("M1");
  });

  it("M1's next-boot sheet: VDD and VDDQ 1.35 V, everything else as M0", () => {
    const L = memFromRows(SEED);
    const P = planOf(L.state);
    const pb = plannedBoot(L.state, P)!;
    expect(pb.step).toBe("volt");
    expect(pb.boot.v).toEqual({ vsoc: 1.19, vddio: 1.26, misc: 1.1, vdd: 1.35, vddq: 1.35, vpp: 1.82 });
    expect(pb.boot.t).toEqual({ cl: 40, trcd: 40, trp: 40, tras: 80, trc: 135, trfc: 824, trefi: 32768 });
    expect(pb.boot.rate).toBe(5600);
  });

  it("the live read: data rate from the memory clock, the highest stick's rails, PMIC flags", () => {
    const lv = liveBoot(LIVE_M1);
    expect(lv.boot.rate).toBe(5600);
    expect(lv.boot.div).toBe(1);
    expect(lv.boot.v).toEqual({ vsoc: 1.19, vddio: 1.26, misc: 1.1, vdd: 1.36, vddq: 1.35, vpp: 1.82 });
    expect(lv.boot.temp).toBe(40.3);
    expect(lv.boot.t!.trefi).toBeUndefined();
    expect(lv.read).not.toContain("t.trefi");
    expect(lv.pmic).toEqual([{ slot: "B2", flag: "pmic_ov" }]);
    expect(lv.cr).toBe(1);
    expect(liveBoot({}).read).toEqual([]);
  });

  it("read-back: matches the plan within the sensor tolerance; a VDD left at 1.25 V is flagged", () => {
    const L = memFromRows(SEED);
    const pb = plannedBoot(L.state, planOf(L.state))!;
    expect(mismatches(pb.boot, liveBoot(LIVE_M1).boot)).toEqual([]);
    const wrong = { ...LIVE_M1, "mem.dimm.A2.vdd": rd("mem.dimm.A2.vdd", "V", 1.26), "mem.dimm.B2.vdd": rd("mem.dimm.B2.vdd", "V", 1.255), "mem.timing.trfc": rd("mem.timing.trfc", "clk", 884) };
    const mm = mismatches(pb.boot, liveBoot(wrong).boot);
    expect(mm.map((x) => x.field)).toEqual(["t.trfc", "v.vdd"]);
    expect(mm.find((x) => x.field === "v.vdd")).toMatchObject({ plan: 1.35, live: 1.26, label: "DRAM VDD" });
  });

  it("the recorded boot takes what HWiNFO cannot show (tREFI) from the plan, and says so", () => {
    const L = memFromRows(SEED);
    const pb = plannedBoot(L.state, planOf(L.state))!;
    const rec = bootToRecord(liveBoot(LIVE_M1), pb.boot);
    expect(rec.boot.t!.trefi).toBe(32768);
    expect(rec.handFields).toEqual(["t.trefi"]);
    const r = bootRow("M1", rec.boot, { last: L.state.boots[0], plan: { step: pb.step, set: pb.set }, mismatch: [], source: "hwinfo", hand: rec.handFields, ts: "2026-12-02T09:10:00+07:00" });
    expect(r).toMatchObject({ id: "M1", kind: "profile", profile: "M1" });
    expect(r.data).toMatchObject({ domain: "memory", kinds: ["voltage"], plan: { next: "volt" }, read: { source: "hwinfo", hand: ["t.trefi"] }, public: { when_ts: "2026-12-02T09:10:00+07:00" } });
    // on the memory timeline, not the CPU one
    const rows = [...SEED, r];
    expect(memoryTimeline(rows).map((e) => e.name)).toEqual(["M0", "M1"]);
    expect(cpuTimeline(rows).map((e) => e.name)).toEqual(["C9", "C10", "C12"]);
  });

  it("a test result: the run row (tagged with the boot) and the verdict event; the next step follows", () => {
    const L0 = memFromRows(SEED);
    const pb = plannedBoot(L0.state, planOf(L0.state))!;
    const rec = bootToRecord(liveBoot(LIVE_M1), pb.boot);
    const m1 = bootRow("M1", rec.boot, { last: L0.state.boots[0], plan: { step: pb.step, set: pb.set }, mismatch: [], source: "hwinfo", hand: rec.handFields, ts: "2026-12-02T09:10:00+07:00" });
    const peak = dimmPeaks({ since: "x", stats: { "mem.dimm.A2.temp": { min: 39, avg: 44, max: 47.25, n: 10 }, "mem.dimm.B2.temp": { min: 39, avg: 45, max: 48.5, n: 10 }, "cpu.tctl": { min: 1, avg: 1, max: 90, n: 1 } } });
    expect(peak).toEqual({ A2: 47.3, B2: 48.5 });
    const base = { errors: 0, testNo: null, minutes: 96, cycles: 3, tool: "TestMem5 anta777 Extreme", test: "memtest_manual", peak, started: "2026-12-02T09:20:00+07:00", ended: "2026-12-02T10:56:00+07:00", cpuProfile: "C14" };
    const [run, ev] = resultRows("M1", { ...base, result: "pass" }, 50);
    expect(run).toMatchObject({ kind: "run", profile: "M1", data: { domain: "memory", result: "pass", dimm_warn: false, cpu_profile: "C14" } });
    expect(ev.data).toMatchObject({ domain: "memory", boot: "M1", t: "pass" });
    const passed = memFromRows([...SEED, m1, { ...ev, id: "e-pass" }]);
    expect(verdictOf(passed.state.boots[1])).toBe("clean");
    expect(planOf(passed.state).next).toBe("rate");

    const [, evFail] = resultRows("M1", { ...base, result: "fail", errors: 3, testNo: 7, peak: { A2: 51 } }, 50);
    expect(evFail.data.t).toBe("memerr");
    const failed = memFromRows([...SEED, m1, { ...evFail, id: "e-fail" }]);
    expect(verdictOf(failed.state.boots[1])).toBe("failed");
    const P = planOf(failed.state);
    expect(P.next).toBe("revert");
    expect(plannedBoot(failed.state, P)!.boot.v!.vdd).toBe(1.26);
    expect(resultRows("M1", { ...base, result: "fail", errors: 3, testNo: 7, peak: { A2: 51 } }, 50)[0].data.dimm_warn).toBe(true);
  });

  it("a TestMem5 recipe is used only when one is approved", () => {
    const r = (id: string, tool: string, exe: string, approved: string | null) => ({ id, tool, launch: { exe }, approved_by: approved });
    expect(testMem5Recipe([r("cinebench", "Cinebench", "c.exe", "owner")])).toBe(null);
    expect(testMem5Recipe([r("tm5-anta", "TestMem5", "C:/tools/TM5/TM5.exe", null)])).toBe(null);
    expect(testMem5Recipe([r("tm5-anta", "TestMem5", "C:/tools/TM5/TM5.exe", "owner")])?.id).toBe("tm5-anta");
    expect(testMem5Recipe([r("memtest", "x", "C:/tools/TestMem5/TM5.exe", "owner")])?.id).toBe("memtest");
  });
});
