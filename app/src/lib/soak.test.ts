import { describe, expect, it } from "vitest";
import {
  clockDuration,
  defaultForm,
  durationText,
  endText,
  formFields,
  formProblem,
  groupTests,
  initialForm,
  isSoak,
  liveOf,
  nextClockTime,
  parseHhmm,
  phaseName,
  soakEnd,
  soakParams,
  summaryLines,
  summaryOf,
  timeProblem,
} from "./soak";
import type { LedgerRow, RunProgress, SoakSummary, TestDef } from "./types";

// 2 Dec 2026, local time (the tests build dates from local fields, so they hold in any time zone)
const at = (h: number, m: number, day = 2): Date => new Date(2026, 11, day, h, m, 0, 0);

const def = (id: string, group: string | undefined, params: TestDef["params"]): TestDef => ({ id, name: id, kind: "builtin", group, params, destructive: false });
const LIGHT = def("soak_light", "soak", {
  until: { type: "time", format: "HH:MM", optional: true },
  hours: { type: "int", default: 6, min: 1, max: 16 },
  catch_rounds: { type: "int", default: 2, min: 1, max: 8 },
  idle_min: { type: "int", default: 40, min: 5, max: 120 },
  cores: { type: "int_list", default: "all" },
  stop_on_whea: { type: "bool", default: false },
});
const IDLE = def("soak_idle", "soak", {
  until: { type: "time", optional: true },
  hours: { type: "int", default: 6, min: 1, max: 16 },
  rounds: { type: "int", default: 1, min: 1, max: 8 },
  idle_min: { type: "int", default: 20, min: 5, max: 120 },
  stop_on_whea: { type: "bool", default: false },
});
const HEAVY = def("soak_heavy", "soak", { recipe: { type: "recipe" }, until: { type: "time", optional: true }, hours: { type: "int", default: 6, min: 1, max: 16 }, stop_on_whea: { type: "bool", default: false } });

describe("stop time math", () => {
  it("reads 24-hour times strictly", () => {
    expect(parseHhmm("07:30")).toEqual({ h: 7, m: 30 });
    expect(parseHhmm("7:05")).toEqual({ h: 7, m: 5 });
    expect(parseHhmm(" 23:59 ")).toEqual({ h: 23, m: 59 });
    for (const bad of ["", "7", "24:00", "07:60", "7:5", "0730", "07:30:00", "ab:cd"]) expect(parseHhmm(bad), bad).toBeNull();
  });

  it("finds the next time the clock reads HH:MM, across midnight", () => {
    expect(nextClockTime(at(21, 0), 23, 30)).toEqual(at(23, 30));
    expect(nextClockTime(at(23, 30), 2, 0)).toEqual(at(2, 0, 3));
    // the same minute means tomorrow
    expect(nextClockTime(at(9, 0), 9, 0)).toEqual(at(9, 0, 3));
  });

  it("ends at the stop time when one is given and N hours later otherwise", () => {
    const a = soakEnd(at(22, 0), "07:00", 6);
    expect(a.end).toEqual(at(7, 0, 3));
    expect(a.seconds).toBe(9 * 3600);
    const b = soakEnd(at(22, 0), null, 6);
    expect(b.end).toEqual(at(4, 0, 3));
    expect(b.seconds).toBe(6 * 3600);
    // the owner's night: started 03:07, until 09:00 = 5 h 53 min
    expect(soakEnd(at(3, 7), "09:00", 6).seconds).toBe(353 * 60);
  });

  it("says what is wrong with a stop time, the way the helper will", () => {
    expect(timeProblem(at(22, 0), "07:00", 6)).toBeNull();
    expect(timeProblem(at(8, 50), "09:00", 6)).toBeNull(); // exactly 10 min
    expect(timeProblem(at(8, 55), "09:00", 6)).toMatch(/only 5 min away/);
    expect(timeProblem(at(9, 1), "09:00", 6)).toMatch(/24\.0 hours away/);
    expect(timeProblem(at(17, 0), "09:00", 6)).toBeNull(); // exactly 16 h
    expect(timeProblem(at(16, 59), "09:00", 6)).toMatch(/at most 16 hours/);
    expect(timeProblem(at(22, 0), "99:00", 6)).toMatch(/like 07:30/);
    expect(timeProblem(at(22, 0), null, 6)).toBeNull();
    expect(timeProblem(at(22, 0), null, 0)).toMatch(/1 to 16/);
    expect(timeProblem(at(22, 0), null, 17)).toMatch(/1 to 16/);
    expect(timeProblem(at(22, 0), null, 2.5)).toMatch(/whole number/);
  });

  it("writes the end time and durations for people", () => {
    expect(endText(at(9, 0), at(9, 0, 2))).toBe("09:00");
    expect(endText(at(9, 0, 3), at(22, 0))).toBe("09:00 tomorrow");
    expect(endText(at(9, 0, 5), at(22, 0))).toMatch(/^(Sun|Mon|Tue|Wed|Thu|Fri|Sat) 09:00$/);
    expect(durationText(353 * 60)).toBe("5 h 53 min");
    expect(durationText(6 * 3600)).toBe("6 h");
    expect(durationText(40 * 60)).toBe("40 min");
    expect(durationText(45)).toBe("45 s");
    expect(durationText(-5)).toBe("0 s");
    expect(clockDuration(5 * 3600 + 53 * 60 + 20)).toBe("5:53:20");
    expect(clockDuration(75)).toBe("0:01:15");
  });
});

describe("groups", () => {
  it("puts the soaks in their group and a test without one among the quick tests", () => {
    const old = def("catch", undefined, {});
    const g = groupTests([old, def("probe", "quick", {}), LIGHT, IDLE, HEAVY, def("tm5", "memory", {})]);
    expect(g.quick.map((d) => d.id)).toEqual(["catch", "probe"]);
    expect(g.soak.map((d) => d.id)).toEqual(["soak_light", "soak_idle", "soak_heavy"]);
    expect(g.memory.map((d) => d.id)).toEqual(["tm5"]);
    expect(isSoak(LIGHT)).toBe(true);
    expect(isSoak(old)).toBe(false);
    // an empty memory group is how the page knows to show its placeholder
    expect(groupTests([old, LIGHT]).memory).toEqual([]);
  });
});

describe("the soak form", () => {
  it("starts from each test's own defaults", () => {
    expect(defaultForm(LIGHT)).toMatchObject({ mode: "until", hours: 6, rounds: 2, idleMin: 40, stopOnWhea: false, recipe: "" });
    expect(defaultForm(IDLE)).toMatchObject({ rounds: 1, idleMin: 20 });
    expect(formFields(LIGHT)).toEqual({ rounds: "catch_rounds", idle: true, recipe: false });
    expect(formFields(IDLE)).toEqual({ rounds: "rounds", idle: true, recipe: false });
    expect(formFields(HEAVY)).toEqual({ rounds: null, idle: false, recipe: true });
  });

  it("starts at the usual overnight stop time when it is a valid one, else at a plain number of hours", () => {
    expect(initialForm(LIGHT, at(22, 0)).mode).toBe("until"); // 07:00 is 9 h away
    expect(initialForm(LIGHT, at(15, 0)).mode).toBe("until"); // exactly 16 h
    expect(initialForm(LIGHT, at(14, 0)).mode).toBe("hours"); // 17 h: too far
    expect(initialForm(LIGHT, at(6, 55)).mode).toBe("hours"); // 5 min: too close
    expect(initialForm(LIGHT, at(14, 0))).toMatchObject({ hours: 6, rounds: 2 });
    // whichever it picks, the first thing the owner sees is a form that can be started
    for (const h of [0, 3, 6, 7, 9, 12, 14, 18, 23]) expect(formProblem(LIGHT, initialForm(LIGHT, at(h, 0)), at(h, 0)), `${h}:00`).toBeNull();
  });

  it("sends only the params its test knows and only the time field in use", () => {
    const f = { ...defaultForm(LIGHT), until: " 07:30 ", rounds: 3, idleMin: 30, stopOnWhea: true };
    expect(soakParams(LIGHT, f)).toEqual({ until: "07:30", catch_rounds: 3, idle_min: 30, stop_on_whea: true });
    expect(soakParams(LIGHT, { ...f, mode: "hours", hours: 8, stopOnWhea: false })).toEqual({ hours: 8, catch_rounds: 3, idle_min: 30 });
    expect(soakParams(IDLE, { ...defaultForm(IDLE), mode: "hours" })).toEqual({ hours: 6, rounds: 1, idle_min: 20 });
    // the heavy soak names its recipe and has no idle gap or rounds
    expect(soakParams(HEAVY, { ...defaultForm(HEAVY), mode: "hours", hours: 4, recipe: "corecycler-screen-1iter" })).toEqual({ hours: 4, recipe: "corecycler-screen-1iter" });
  });

  it("blocks Run on the first problem and names it", () => {
    const now = at(22, 0);
    const ok = defaultForm(LIGHT);
    expect(formProblem(LIGHT, ok, now)).toBeNull();
    expect(formProblem(LIGHT, { ...ok, until: "22:05" }, now)).toMatch(/only 5 min away/);
    expect(formProblem(LIGHT, { ...ok, mode: "hours", hours: 0 }, now)).toMatch(/1 to 16/);
    expect(formProblem(LIGHT, { ...ok, rounds: 0 }, now)).toMatch(/from 1 to 8/);
    expect(formProblem(LIGHT, { ...ok, rounds: 9 }, now)).toMatch(/from 1 to 8/);
    expect(formProblem(LIGHT, { ...ok, idleMin: 4 }, now)).toMatch(/from 5 to 120/);
    expect(formProblem(LIGHT, { ...ok, idleMin: 40.5 }, now)).toMatch(/whole number/);
    expect(formProblem(HEAVY, defaultForm(HEAVY), now)).toMatch(/approved recipe/);
    expect(formProblem(HEAVY, { ...defaultForm(HEAVY), recipe: "r" }, now)).toBeNull();
  });
});

const progress = (result: unknown): RunProgress => ({ run_id: "r1", test: "soak_light", state: "running", pct: 40, crumb: "", started: "2026-12-02T03:07:11+07:00", ended: null, result });

describe("live progress and summaries", () => {
  it("reads result.live and ignores anything that is not one", () => {
    const l = liveOf(progress({ live: { kind: "soak_light", cycle: 3, phase: "idle", detail: "idle sec 840", elapsed_s: 11320, remaining_s: 10280, ends_at: "2026-12-02T09:00:00+07:00", cycles_done: 2, whea: 0 } }));
    expect(l).toMatchObject({ cycle: 3, phase: "idle", elapsed_s: 11320, remaining_s: 10280, cycles_done: 2 });
    expect(liveOf(progress(null))).toBeNull();
    expect(liveOf(progress({ outcome: "finished" }))).toBeNull();
    expect(liveOf(progress({ live: { cycle: "3" } }))).toBeNull();
    expect(liveOf(undefined)).toBeNull();
    expect(phaseName("idle")).toBe("Idle");
    expect(phaseName("catch")).toBe("Catch");
    expect(phaseName("idle-transition")).toBe("Idle transition");
    expect(phaseName("heavy")).toBe("Heavy");
    expect(phaseName("something-new")).toBe("something-new");
  });

  const summary: SoakSummary = {
    kind: "soak_light",
    outcome: "finished",
    planned_hours: 5.9,
    ran_hours: 5.9,
    cycles: 6,
    cycles_complete: 6,
    whea: { total: 3, by_core: { "3": 2, "5": 1 } },
    unclean_shutdowns: 0,
    tctl_peak_c: 63.4,
    ccd_peak_c: { "0": 61.8, "1": 58.5 },
    dimm_peak_c: { A2: 41.5 },
    keep_awake: "held",
    power: { plan: "Balanced", ac_sleep_min: 30, idle_min: 372, idle_source: "last_input", may_sleep: true, note: "the PC may go to sleep right after this run" },
    text: "5.9 h, 6 cycles, 3 WHEA events (core 3 x2, core 5), peak Tctl 63.4 C",
  };

  it("lists what the run saw, one line each", () => {
    const lines = summaryLines(summary);
    expect(lines[0]).toBe(summary.text);
    expect(lines).toContain("Peak temperatures: Tctl 63.4 C, CCD0 61.8 C, CCD1 58.5 C, DIMM A2 41.5 C");
    expect(lines).toContain("WHEA: 3 (core 3 x2, core 5)");
    expect(lines.some((l) => l.includes("the PC may go to sleep right after this run") && l.includes("Balanced") && l.includes("30 min"))).toBe(true);
    expect(lines.some((l) => l.startsWith("Keep-awake"))).toBe(false);
    // a quiet run: nothing to add but the text
    const quiet = summaryLines({ ...summary, whea: { total: 0, by_core: {} }, ccd_peak_c: {}, dimm_peak_c: {}, tctl_peak_c: undefined, power: { may_sleep: false } });
    expect(quiet).toEqual([summary.text]);
    // keep-awake that was not held, and an unclean shutdown, are said
    const bad = summaryLines({ ...summary, keep_awake: "not_held: PowerCreateRequest failed (error 5)", unclean_shutdowns: 1 });
    expect(bad).toContain("Keep-awake: not held, PowerCreateRequest failed (error 5)");
    expect(bad).toContain("Unclean shutdowns during the run: 1");
    // a run a freeze cut short never got to say anything about keep-awake: no line for it
    expect(summaryLines({ ...summary, interrupted: true, keep_awake: "not_available: the run was cut short" }).some((l) => l.startsWith("Keep-awake"))).toBe(false);
  });

  it("finds the summary on a ledger row and nothing on any other row", () => {
    const row = (data: Record<string, unknown>): LedgerRow => ({ id: "x", kind: "run", ts: "2026-12-02T09:00:00+07:00", profile: "C10", data });
    expect(summaryOf(row({ summary }))?.cycles).toBe(6);
    expect(summaryOf(row({ bench: "Catch test" }))).toBeNull();
    expect(summaryOf(row({ summary: "text" }))).toBeNull();
    expect(summaryOf(undefined)).toBeNull();
  });
});
