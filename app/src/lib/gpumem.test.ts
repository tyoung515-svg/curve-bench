import { describe, expect, it } from "vitest";
import { adapterFor, freeText, gbText, hiddenCount, heldByApps, processName, SHARED_NOTE, sizeText, USED_EXPLAINED, USED_LABEL, usedOfTotalText, vramOf } from "./gpumem";
import { indexReadings } from "./sensors";
import type { GpuMemAdapter, GpuMemory, Reading } from "./types";

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;
const r = (id: string, value: number): Reading => ({ id, label: id, group: "gpu", unit: "bytes", value });
const ix = (...rs: Reading[]) => indexReadings({ ts: "t", readings: rs });

describe("used, total and free of a GPU", () => {
  it("free is total minus the driver's used figure, and the label says where used comes from", () => {
    const v = vramOf(ix(r("gpu.0.vram.used", 8.3 * GIB), r("gpu.0.vram.total", 16 * GIB)), 0)!;
    expect(v.used).toBeCloseTo(8.3 * GIB);
    expect(v.free).toBeCloseTo(7.7 * GIB);
    expect(v.pct).toBeCloseTo(51.875, 2);
    expect(usedOfTotalText(v)).toBe("8.3 / 16.0 GB");
    expect(freeText(v)).toBe("7.7 GB");
    expect(USED_LABEL).toBe("driver: total − free");
    expect(USED_EXPLAINED).toContain("total minus its free");
    expect(USED_EXPLAINED).toContain("GPU Memory Available");
  });
  it("is there for the integrated GPU too (each GPU by its own index)", () => {
    const i = ix(r("gpu.0.vram.used", 4 * GIB), r("gpu.0.vram.total", 16 * GIB), r("gpu.1.vram.used", 0.21 * GIB), r("gpu.1.vram.total", 0.5 * GIB));
    expect(vramOf(i, 1)!.free).toBeCloseTo(0.29 * GIB);
    expect(gbText(vramOf(i, 1)!.used, 2)).toBe("0.21");
    expect(vramOf(i, 0)!.total).toBe(16 * GIB);
  });
  it("is null when a sensor is missing or the total is nonsense: never a made-up 0", () => {
    expect(vramOf(ix(r("gpu.0.vram.used", GIB)), 0)).toBeNull();
    expect(vramOf(ix(r("gpu.0.vram.total", GIB)), 0)).toBeNull();
    expect(vramOf(ix(r("gpu.0.vram.used", GIB), r("gpu.0.vram.total", 0)), 0)).toBeNull();
    expect(vramOf(ix(r("gpu.0.vram.used", NaN), r("gpu.0.vram.total", GIB)), 0)).toBeNull();
    expect(vramOf(ix(), 3)).toBeNull();
  });
  it("never shows a negative free amount or more than 100 % when the driver reads over the total", () => {
    const v = vramOf(ix(r("gpu.0.vram.used", 17 * GIB), r("gpu.0.vram.total", 16 * GIB)), 0)!;
    expect(v.free).toBe(0);
    expect(v.pct).toBe(100);
  });
});

const adapter = (over: Partial<GpuMemAdapter> = {}): GpuMemAdapter => ({
  gpu: 0,
  luid: "0x00000000_0x0000F3A1",
  name: "NVIDIA GeForce RTX 4070 Ti SUPER",
  dedicated_total: 16 * GIB,
  dedicated_used: 2.8 * GIB,
  processes: [
    { pid: 4120, name: "game.exe", dedicated: 1.2 * GIB },
    { pid: 5532, name: "browser.exe", dedicated: 583 * MIB },
    { pid: 99 },
  ].map((p) => ({ dedicated: 100 * MIB, ...p })),
  process_count: 14,
  ...over,
});
const mem = (...adapters: GpuMemAdapter[]): GpuMemory => ({ ts: "2026-12-01T10:00:00+07:00", adapters, note: SHARED_NOTE });

describe("the per-process answer", () => {
  it("finds the adapter the helper matched to a GPU, and none for an unmatched or missing one", () => {
    const m = mem(adapter(), adapter({ gpu: null, luid: "0x00000000_0x00000009" }), adapter({ gpu: 1, luid: "0x00000000_0x0000F3B7" }));
    expect(adapterFor(m, 0)?.luid).toBe("0x00000000_0x0000F3A1");
    expect(adapterFor(m, 1)?.luid).toBe("0x00000000_0x0000F3B7");
    expect(adapterFor(m, 2)).toBeNull();
    expect(adapterFor(null, 0)).toBeNull();
    expect(adapterFor(undefined, 0)).toBeNull();
  });
  it("sizes read in MB below a gigabyte and in GB above, whole MB, one decimal GB", () => {
    expect(sizeText(1.2 * GIB)).toBe("1.2 GB");
    expect(sizeText(1024 * MIB)).toBe("1.0 GB");
    expect(sizeText(1023 * MIB)).toBe("1023 MB");
    expect(sizeText(583 * MIB)).toBe("583 MB");
    expect(sizeText(16 * MIB)).toBe("16 MB");
  });
  it("a process whose name is gone is shown by its pid, and the list says how many more hold memory", () => {
    expect(processName({ pid: 99 })).toBe("pid 99");
    expect(processName({ pid: 1, name: "game.exe" })).toBe("game.exe");
    expect(hiddenCount(adapter())).toBe(11);
    expect(hiddenCount(adapter({ process_count: 2 }))).toBe(0);
  });
  it("shows Windows' figure for what applications hold beside the driver's used figure, or nothing without it", () => {
    expect(heldByApps(adapter())).toBeCloseTo(2.8 * GIB);
    expect(heldByApps(adapter({ dedicated_used: 0 }))).toBe(0); // a real 0 is a number
    expect(heldByApps(adapter({ dedicated_used: undefined }))).toBeNull();
    expect(heldByApps(null)).toBeNull();
  });
  it("the shared-memory sentence is the one the helper sends", () => {
    expect(SHARED_NOTE).toBe("Shared memory counts under each process.");
  });
});
