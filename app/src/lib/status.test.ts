import { describe, expect, it } from "vitest";
import { HWINFO_STEPS, helperComponent, isUnknown, lampLabel, lampState, mergeStatus, recheckMessage, showHwinfoFix, sinceText, stateWord, summarize, tone } from "./status";
import type { BackendStatus, ComponentState, StatusComponent } from "./types";
import { STATUS_IDS } from "./types";

const c = (id: string, state: ComponentState, optional = false, detail = `${id} detail`): StatusComponent => ({ id, label: id, state, detail, optional });
const backend = (o: Partial<BackendStatus> = {}): BackendStatus => ({ mode: "real", state: "connected", error: null, endpoint: "\\\\.\\pipe\\curve-bench", generation: 1, ...o });

/** What benchd sends on the owner's machine (fixtures/json/status.json, abridged). */
const FROM_BENCHD: StatusComponent[] = [c("bridge", "ok"), c("driver", "ok"), c("hwinfo", "ok", true), c("events", "ok"), c("bios", "ok"), c("smu", "ok")];

describe("state to colour", () => {
  it("ok is green, warn amber, fail red, off grey", () => {
    expect(tone("ok")).toBe("green");
    expect(tone("warn")).toBe("amber");
    expect(tone("fail")).toBe("red");
    expect(tone("off")).toBe("grey");
  });
  it("off is grey on an optional component and on a required one: it is never amber or red", () => {
    for (const optional of [true, false]) {
      expect(tone(c("hwinfo", "off", optional).state)).toBe("grey");
      expect(lampState("off")).toBe("off");
    }
  });
  it("a state the app does not know is grey, never green and never an alarm", () => {
    for (const s of ["", "OK", "degraded", "unknown", "amber"]) {
      expect(tone(s)).toBe("grey");
      expect(lampState(s)).toBe("off");
    }
  });
  it("every state has words for screen readers, and an optional off says so", () => {
    expect(stateWord(c("x", "ok"))).toBe("OK");
    expect(stateWord(c("x", "warn"))).toBe("Warning");
    expect(stateWord(c("x", "fail"))).toBe("Fault");
    expect(stateWord(c("x", "off"))).toBe("Off");
    expect(stateWord(c("hwinfo", "off", true))).toBe("Off (optional)");
  });
  it("a lamp's accessible name carries who it is, how it is and why", () => {
    const l = lampLabel({ ...c("hwinfo", "off", true), detail: "Not sharing: memory timings and DIMM rails need HWiNFO with shared memory." });
    expect(l).toBe("HWiNFO: off (optional). Not sharing: memory timings and DIMM rails need HWiNFO with shared memory.");
    expect(lampLabel(c("bridge", "fail", false, "cb-bridge is down."))).toBe("Bridge: fault. cb-bridge is down.");
  });
});

describe("the helper lamp (the app's own connection)", () => {
  it("connected is ok; the demo says it is not your PC", () => {
    const real = helperComponent(backend());
    expect(real).toMatchObject({ id: "helper", state: "ok", optional: false });
    expect(real.detail).toBe("Connected to the helper (benchd).");
    const demo = helperComponent(backend({ mode: "fake", endpoint: "built-in demo data" }));
    expect(demo.state).toBe("ok");
    expect(demo.detail).toMatch(/demo data/i);
    expect(demo.detail).toMatch(/nothing here comes from your PC/);
  });
  it("connecting is a warning, and says reconnecting once it has been connected before", () => {
    const first = helperComponent(backend({ state: "connecting", generation: 0 }));
    expect(first.state).toBe("warn");
    expect(first.detail).toMatch(/^Connecting/);
    const again = helperComponent(backend({ state: "connecting", generation: 3 }));
    expect(again.state).toBe("warn");
    expect(again.detail).toMatch(/^Reconnecting/);
  });
  it("down is a fault and carries the reason the app was given", () => {
    const d = helperComponent(backend({ state: "down", error: "Helper not running (nothing is listening at \\\\.\\pipe\\curve-bench)." }));
    expect(d.state).toBe("fail");
    expect(d.detail).toContain("Helper not running");
    expect(d.detail).toMatch(/retries/);
    expect(helperComponent(backend({ state: "down", error: null })).state).toBe("fail");
  });
  it("passes `since` through, and leaves the key out when it is unknown", () => {
    expect(helperComponent(backend(), "2026-12-01T08:00:00+07:00").since).toBe("2026-12-01T08:00:00+07:00");
    expect("since" in helperComponent(backend())).toBe(false);
  });
});

describe("the seven lamps", () => {
  const helper = helperComponent(backend());

  it("come in the contract's display order, helper first", () => {
    const m = mergeStatus(helper, FROM_BENCHD, true);
    expect(m.map((x) => x.id)).toEqual([...STATUS_IDS]);
    expect(m[0]).toBe(helper);
  });
  it("keep the display order whatever order the helper sends", () => {
    const shuffled = [FROM_BENCHD[5], FROM_BENCHD[2], FROM_BENCHD[0], FROM_BENCHD[4], FROM_BENCHD[1], FROM_BENCHD[3]];
    expect(mergeStatus(helper, shuffled, true).map((x) => x.id)).toEqual([...STATUS_IDS]);
  });
  it("show grey placeholders, not the last connection's answers, while not connected", () => {
    const down = helperComponent(backend({ state: "down", error: "x" }));
    const m = mergeStatus(down, FROM_BENCHD, false);
    expect(m).toHaveLength(7);
    expect(m[0].state).toBe("fail");
    for (const x of m.slice(1)) {
      expect(x.state).toBe("off");
      expect(x.detail).toMatch(/not connected to the helper/);
    }
    expect(m.find((x) => x.id === "hwinfo")?.optional).toBe(true);
    expect(m.find((x) => x.id === "bridge")?.optional).toBe(false);
  });
  it("say so when the helper has not answered yet, or is too old to know a component", () => {
    expect(mergeStatus(helper, null, true).slice(1).every((x) => x.state === "off" && /not reported/.test(x.detail))).toBe(true);
    const older = mergeStatus(helper, FROM_BENCHD.filter((x) => x.id !== "events"), true);
    const events = older.find((x) => x.id === "events");
    expect(events).toMatchObject({ state: "off", optional: false });
    expect(events?.detail).toMatch(/does not report it/);
    expect(older.find((x) => x.id === "bridge")?.state).toBe("ok");
  });
  it("keep a component only a newer helper knows, after the known ones", () => {
    const m = mergeStatus(helper, [...FROM_BENCHD, c("gpu", "warn")], true);
    expect(m.at(-1)?.id).toBe("gpu");
    expect(m).toHaveLength(8);
  });
  it("never let the helper overrule the app's own `helper` lamp", () => {
    const m = mergeStatus(helper, [c("helper", "fail"), ...FROM_BENCHD], true);
    expect(m.filter((x) => x.id === "helper")).toEqual([helper]);
  });
});

describe("the summary line", () => {
  it("counts faults and warnings, and nothing is amber or red for an optional component that is off", () => {
    expect(summarize([c("helper", "ok"), c("hwinfo", "off", true)])).toMatchObject({ fail: 0, warn: 0, unavailable: 0, worst: "ok", text: "All connections are fine" });
    const s = summarize([c("helper", "ok"), c("bridge", "fail"), c("smu", "warn"), c("bios", "warn"), c("hwinfo", "off", true)]);
    expect(s).toMatchObject({ fail: 1, warn: 2, worst: "fail" });
    expect(s.text).toBe("1 fault, 2 warnings");
  });
  it("counts a required component that is off as not available, but it is not a warning", () => {
    const s = summarize([c("driver", "off"), c("smu", "off"), c("hwinfo", "off", true)]);
    expect(s).toMatchObject({ fail: 0, warn: 0, unavailable: 2, worst: "ok" });
    expect(s.text).toBe("2 not available");
  });
  it("the owner's machine (CO from the SMU, Curve Shaper from the BIOS) is all fine: no amber lamp left", () => {
    const s = summarize(mergeStatus(helperComponent(backend()), FROM_BENCHD, true));
    expect(s).toMatchObject({ fail: 0, warn: 0, unavailable: 0, worst: "ok", text: "All connections are fine" });
  });
  it("an SMU that is missing something needed (CO not readable, or no Shaper from SMU or BIOS) is the one warning", () => {
    const partial = FROM_BENCHD.map((x) => (x.id === "smu" ? { ...x, state: "warn" as const } : x));
    const s = summarize(mergeStatus(helperComponent(backend()), partial, true));
    expect(s.text).toBe("1 warning");
    expect(s.worst).toBe("warn");
  });
});

describe("the HWiNFO button", () => {
  it("shows only on the HWiNFO row, and only when it is warn or off", () => {
    expect(showHwinfoFix(c("hwinfo", "warn", true))).toBe(true);
    expect(showHwinfoFix(c("hwinfo", "off", true))).toBe(true);
    expect(showHwinfoFix(c("hwinfo", "ok", true))).toBe(false);
    expect(showHwinfoFix(c("hwinfo", "fail", true))).toBe(false);
    for (const id of ["helper", "bridge", "driver", "events", "bios", "smu"]) {
      for (const s of ["ok", "warn", "fail", "off"] as const) expect(showHwinfoFix(c(id, s))).toBe(false);
    }
  });
  it("is not offered while the state is only unknown: a down bridge, a helper that is not connected, a helper too old to say", () => {
    const unknown = { ...c("hwinfo", "off", true), detail: "Unknown while the bridge is not answering." };
    expect(isUnknown(unknown)).toBe(true);
    expect(showHwinfoFix(unknown)).toBe(false);
    const helper = helperComponent(backend({ state: "down", error: "x" }));
    const placeholders = mergeStatus(helper, FROM_BENCHD, false);
    expect(placeholders.every((x) => !showHwinfoFix(x))).toBe(true);
    expect(showHwinfoFix(mergeStatus(helperComponent(backend()), null, true).find((x) => x.id === "hwinfo")!)).toBe(false);
    // while "off, not sharing" is a real answer and does get it
    expect(isUnknown({ ...c("hwinfo", "off", true), detail: "Not sharing: memory timings and DIMM rails need HWiNFO with shared memory." })).toBe(false);
    expect(showHwinfoFix({ ...c("hwinfo", "off", true), detail: "Not sharing: memory timings and DIMM rails need HWiNFO with shared memory." })).toBe(true);
    // a warning is never "unknown", whatever it says
    expect(isUnknown({ state: "warn", detail: "Unknown" })).toBe(false);
  });
  it("tells the user to do the steps in HWiNFO: Curve Bench has no step that acts on it", () => {
    expect(HWINFO_STEPS).toHaveLength(3);
    expect(HWINFO_STEPS.join(" ")).toMatch(/Shared Memory Support/);
    expect(HWINFO_STEPS.join(" ")).toMatch(/General \/ User interface/);
  });
  it("says what the check found", () => {
    expect(recheckMessage(c("hwinfo", "ok", true))).toBe("HWiNFO is sharing again.");
    expect(recheckMessage(c("hwinfo", "off", true))).toMatch(/still not sharing/);
    expect(recheckMessage({ ...c("hwinfo", "warn", true), detail: "stale for over an hour." })).toContain("stale for over an hour.");
    expect(recheckMessage(undefined)).toMatch(/did not report/);
  });
});

describe("since", () => {
  it("is a time of day today and a date on another day, and empty when unknown", () => {
    const now = new Date(2026, 11, 1, 15, 30).getTime();
    expect(sinceText(new Date(2026, 11, 1, 8, 5).toISOString(), now)).toBe("since 08:05");
    expect(sinceText(new Date(2026, 10, 30, 22, 18).toISOString(), now)).toBe("since 30 Nov 22:18");
    expect(sinceText(undefined, now)).toBe("");
    expect(sinceText("not a time", now)).toBe("");
  });
});
