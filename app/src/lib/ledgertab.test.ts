import { describe, expect, it } from "vitest";
import { retagsOf } from "./ledgerview";
import { exportJson, filterRows, NO_FILTER, profileNames, summarize, wheaFor } from "./ledgertab";
import { scorableProbe } from "./score";
import { gpuMemRate } from "../pages/tiles";
import type { LedgerRow } from "./types";

const row = (id: string, kind: string, ts: string, profile: string | null, data: Record<string, unknown>): LedgerRow => ({ id, kind, ts, profile, data });

const ROWS: LedgerRow[] = [
  row("M0", "profile", "2026-11-30T13:42:00+07:00", "M0", { domain: "memory", rate: 5600, t: { cl: 40, trcd: 40, trp: 40, tras: 80 }, v: { vdd: 1.26 } }),
  row("C11", "profile", "2026-12-01T15:00:00+07:00", "C11", { status: "planned" }),
  row("C10", "profile", "2026-12-01T10:00:00+07:00", "C10", { status: "testing" }),
  row("run-a", "run", "2026-12-01T15:52:00+07:00", "C11", { bench: "Core probe", test: "probe", result: "pass", started: "2026-12-01T15:49:30+07:00", ended: "2026-12-01T15:52:00+07:00" }),
  row("run-b", "run", "2026-12-01T18:05:00+07:00", "C12", {
    bench: "Core probe", result: "fail", note: "finished with 1 WHEA event(s)", started: "2026-12-01T18:00:19+07:00", ended: "2026-12-01T18:05:00+07:00",
    co_check: { status: "differs", diffs: [{ core: 3, profile: -27, live: -25 }] },
  }),
  row("ev-whea", "event", "2026-12-01T18:03:10+07:00", "C12", { kind: "whea_corrected", level: "warn", title: "Corrected machine check (WHEA 47)", ts: "2026-12-01T18:03:10+07:00", core: 3 }),
  row("ev-late", "event", "2026-12-01T19:00:00+07:00", "C12", { kind: "whea_corrected", level: "warn", title: "later", ts: "2026-12-01T19:00:00+07:00" }),
  row("fix-1", "event", "2026-12-02T08:00:00+07:00", "C10", { correction: "retag", target: "run-a", from: "C11", to: "C10", reason: "C11 was only planned" }),
  row("mt-1", "run", "2026-12-02T10:56:00+07:00", "M1", { domain: "memory", bench: "Memory test", result: "fail", errors: 3, minutes: 40, dimm_peak_c: { A2: 47, B2: 51 } }),
];

describe("Ledger tab", () => {
  const rt = retagsOf(ROWS);

  it("newest first; kind, profile (after corrections), domain and date filters", () => {
    expect(filterRows(ROWS, NO_FILTER, rt).map((r) => r.id)).toEqual(["mt-1", "fix-1", "ev-late", "run-b", "ev-whea", "run-a", "C11", "C10", "M0"]);
    expect(filterRows(ROWS, { ...NO_FILTER, kind: "run" }, rt).map((r) => r.id)).toEqual(["mt-1", "run-b", "run-a"]);
    expect(filterRows(ROWS, { ...NO_FILTER, profile: "C10" }, rt).map((r) => r.id), "the retagged run counts under C10; so does the correction row").toEqual(["fix-1", "run-a", "C10"]);
    expect(filterRows(ROWS, { ...NO_FILTER, profile: "C11" }, rt).map((r) => r.id)).toEqual(["C11"]);
    expect(filterRows(ROWS, { ...NO_FILTER, domain: "memory" }, rt).map((r) => r.id)).toEqual(["mt-1", "M0"]);
    expect(filterRows(ROWS, { ...NO_FILTER, from: "2026-12-02", to: "2026-12-02" }, rt).map((r) => r.id)).toEqual(["mt-1", "fix-1"]);
  });

  it("profile names: CPU first, then memory boots, natural order", () => {
    expect(profileNames(ROWS, rt)).toEqual(["C10", "C11", "C12", "M0", "M1"]);
  });

  it("WHEA lines inside a run's window, not after it", () => {
    expect(wheaFor(ROWS[4], ROWS).map((r) => r.id)).toEqual(["ev-whea"]);
    expect(wheaFor(ROWS[3], ROWS)).toEqual([]);
    expect(wheaFor(ROWS[5], ROWS)).toEqual([]);
  });

  it("summaries", () => {
    expect(summarize(ROWS[1])).toMatchObject({ title: "Profile C11", level: "dim" });
    expect(summarize(ROWS[4])).toMatchObject({ level: "fail" });
    expect(summarize(ROWS[4]).sub).toContain("live CO differs");
    expect(summarize(ROWS[7])).toMatchObject({ title: "Retag run-a", sub: "C11 → C10: C11 was only planned" });
    expect(summarize(ROWS[8])).toMatchObject({ title: "Memory test on M1", level: "fail" });
    expect(summarize(ROWS[8]).sub).toContain("DIMM peak 51 °C");
    expect(summarize(ROWS[0]).title).toBe("Memory boot M0");
  });

  it("export carries the filter and the rows", () => {
    const j = JSON.parse(exportJson(ROWS.slice(0, 2), { ...NO_FILTER, kind: "profile" }, "2026-12-02T09:00:00+07:00"));
    expect(j.count).toBe(2);
    expect(j.filter.kind).toBe("profile");
    expect(j.rows[0].id).toBe("M0");
  });
});

describe("small fixes", () => {
  it("only passing probes (or rows without a result) are scored", () => {
    expect(scorableProbe(ROWS[3])).toBe(true);
    expect(scorableProbe(ROWS[4])).toBe(false);
    expect(scorableProbe(row("x", "run", "2026-12-01T00:00:00Z", null, {}))).toBe(true);
    expect(scorableProbe(row("x", "run", "2026-12-01T00:00:00Z", null, { result: "stopped" }))).toBe(false);
  });

  it("GPU memory clock: NVIDIA reports half the GDDR6/6X rate; others are not guessed", () => {
    expect(gpuMemRate(10501, "NVIDIA GeForce RTX 4080", false)).toBeCloseTo(21.0, 1);
    expect(gpuMemRate(2500, "AMD Radeon RX 7900 XTX", false)).toBe(null);
    expect(gpuMemRate(2800, "NVIDIA GeForce RTX 4080", true)).toBe(null);
  });
});
