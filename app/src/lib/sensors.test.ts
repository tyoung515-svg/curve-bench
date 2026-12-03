import { describe, expect, it } from "vitest";
import { cpuLabel, cpuShortName, diskList, distinctNames, driveList, gpuList, indexReadings, isStretching, mainGpu, sourceName, sourceOf, storageEntries } from "./sensors";
import type { Reading } from "./types";
import { agoText, bytesText, rateText, rateUnit } from "./format";

const r = (id: string, value: number, extra: Partial<Reading> = {}): Reading => ({ id, label: id, group: "g", unit: "C", value, ...extra });
const ix = (...rs: Reading[]) => indexReadings({ ts: "t", readings: rs });

describe("CPU label", () => {
  it("shortens the helper's name", () => {
    expect(cpuShortName("AMD Ryzen 9 9950X 16-Core Processor")).toBe("Ryzen 9 9950X");
    expect(cpuShortName("AMD Ryzen 9 9950X")).toBe("Ryzen 9 9950X");
    expect(cpuShortName("AMD Ryzen 7 7800X3D 8-Core Processor")).toBe("Ryzen 7 7800X3D");
    expect(cpuShortName("AMD Ryzen(TM) 9 PRO 7945 w/ Radeon Graphics")).toBe("Ryzen 9 PRO 7945");
    expect(cpuShortName("")).toBe("");
    expect(cpuShortName("AMD")).toBe("AMD");
  });
  it("falls back to the device name on a cpu reading", () => {
    expect(cpuLabel(undefined, ix(r("cpu.tctl", 50, { device: "AMD Ryzen 9 9950X" })))).toBe("Ryzen 9 9950X");
    expect(cpuLabel("AMD Ryzen 5 9600X 6-Core Processor", ix())).toBe("Ryzen 5 9600X");
  });
});

describe("clock stretching", () => {
  it("is judged only when the less busy thread is at 95 % or more, and the gap is 2 % or more", () => {
    expect(isStretching(99, 3)).toBe(true);
    expect(isStretching(95, 2)).toBe(true);
    expect(isStretching(99, 1.9)).toBe(false); // a small gap is not stretching
    expect(isStretching(94.9, 40)).toBe(false); // one thread idle: the effective clock is an average with an idle thread
    expect(isStretching(2, 50)).toBe(false);
  });
  it("is never flagged when usage_min is not there", () => {
    expect(isStretching(undefined, 50)).toBe(false);
    expect(isStretching(undefined, 0)).toBe(false);
  });
});

describe("source tags", () => {
  const i = ix(r("cpu.core.0.eff_clock", 5790, { source: "hwinfo" }), r("cpu.core.1.eff_clock", 3000, { source: "lhm" }), r("cpu.core.2.eff_clock", 3000), r("cpu.vid", 1.28, { source: "hwinfo" }));
  it("names HWiNFO, LHM, MSR and the SMU, and nothing else", () => {
    expect(sourceName("hwinfo")).toBe("HWiNFO");
    expect(sourceName("lhm")).toBe("LHM");
    expect(sourceName("msr")).toBe("MSR");
    expect(sourceName("pm_table")).toBe("SMU");
    expect(sourceName("toString")).toBeNull();
    expect(sourceName(undefined)).toBeNull();
    expect(sourceName("other")).toBeNull();
  });
  it("takes the first source that a list of readings has", () => {
    expect(sourceOf(i, ["cpu.core.2.eff_clock", "cpu.core.1.eff_clock", "cpu.core.0.eff_clock"])).toBe("LHM");
    expect(sourceOf(i, ["cpu.vid"])).toBe("HWiNFO");
    expect(sourceOf(i, ["cpu.core.2.eff_clock", "cpu.core.9.eff_clock"])).toBeNull();
  });
});

describe("GPUs", () => {
  const i = ix(
    r("gpu.0.temp", 40, { device: "NVIDIA GeForce RTX 4070 Ti SUPER" }),
    r("gpu.0.fan.1.rpm", 900, { device: "NVIDIA GeForce RTX 4070 Ti SUPER" }),
    r("gpu.1.usage", 2, { device: "AMD Radeon(TM) Graphics", integrated: true }),
    r("gpu.1.temp", 41, { device: "AMD Radeon(TM) Graphics", integrated: true }),
  );
  it("lists each GPU with its device name and whether it is integrated", () => {
    expect(gpuList(i)).toEqual([
      { i: 0, name: "NVIDIA GeForce RTX 4070 Ti SUPER", integrated: false },
      { i: 1, name: "AMD Radeon(TM) Graphics", integrated: true },
    ]);
  });
  it("names an unnamed GPU by its index and picks the discrete one as the main GPU", () => {
    expect(gpuList(ix(r("gpu.2.temp", 1)))[0].name).toBe("GPU 2");
    expect(mainGpu(gpuList(i))?.i).toBe(0);
    expect(mainGpu(gpuList(ix(r("gpu.1.temp", 1, { integrated: true }), r("gpu.0.temp", 1, { integrated: true }))))?.i).toBe(0);
  });
});

describe("drives and disks", () => {
  const nvme = "WD_BLACK SN850X 2000GB";
  it("pairs a drive with a disk only by a unique matching name, never by index", () => {
    const i = ix(
      r("drive.0.temp", 40, { device: "Samsung SSD 870 EVO 2TB" }),
      r("drive.1.temp", 41, { device: "ST4000DM004" }),
      r("disk.0.read_rate", 1, { device: "ST4000DM004" }),
      r("disk.1.read_rate", 1, { device: "Samsung SSD 870 EVO 2TB" }),
    );
    const e = storageEntries(driveList(i), diskList(i));
    expect(e).toEqual([
      { key: "drive.0", name: "Samsung SSD 870 EVO 2TB", drive: 0, disk: 1, ambiguous: false },
      { key: "drive.1", name: "ST4000DM004", drive: 1, disk: 0, ambiguous: false },
    ]);
  });
  it("does not pair when the name is shared, and says so", () => {
    const i = ix(r("drive.0.temp", 40, { device: nvme }), r("drive.1.temp", 41, { device: nvme }), r("disk.0.read_rate", 1, { device: nvme }), r("disk.1.read_rate", 1, { device: nvme }));
    const e = storageEntries(driveList(i), diskList(i));
    expect(e).toHaveLength(4);
    expect(e.every((x) => x.ambiguous && (x.drive === null || x.disk === null))).toBe(true);
  });
  it("does not pair readings without a device name, even when the numbers match", () => {
    const i = ix(r("drive.0.temp", 40), r("disk.0.read_rate", 1));
    const e = storageEntries(driveList(i), diskList(i));
    expect(e.map((x) => [x.drive, x.disk])).toEqual([
      [0, null],
      [null, 0],
    ]);
  });
  it("keeps a disk that has no matching drive and a drive that has no counters", () => {
    const i = ix(r("drive.0.temp", 40, { device: "A" }), r("disk.3.busy", 1, { device: "B" }));
    expect(storageEntries(driveList(i), diskList(i)).map((x) => x.key)).toEqual(["drive.0", "disk.3"]);
  });
  it("tells identical names apart in a list by appending the index", () => {
    const items = [
      { label: nvme, i: 0 },
      { label: nvme, i: 1 },
      { label: "Other", i: 2 },
    ];
    expect(distinctNames(items, (t) => `drive ${t.i}`)).toEqual([`${nvme} (drive 0)`, `${nvme} (drive 1)`, "Other"]);
  });
});

describe("number text", () => {
  it("formats rates and totals", () => {
    expect(rateText(0)).toBe("0 KB/s");
    expect(rateText(35 * 1024)).toBe("35 KB/s");
    expect(rateText(2.5 * 1024 * 1024)).toBe("2.5 MB/s");
    expect(rateText(412 * 1024 * 1024)).toBe("412 MB/s");
    expect(rateText(1.2 * 1024 ** 3)).toBe("1.20 GB/s");
    expect(rateUnit(5e9).unit).toBe("GB/s");
    expect(rateUnit(5e6).unit).toBe("MB/s");
    expect(rateUnit(5e3).unit).toBe("KB/s");
    expect(bytesText(31.2 * 1024 ** 4)).toBe("31.2 TB");
    expect(bytesText(812 * 1024 ** 3)).toBe("812 GB");
  });
  it("labels the time axis", () => {
    expect(agoText(0)).toBe("now");
    expect(agoText(-30_000)).toBe("-30 s");
    expect(agoText(120_000)).toBe("-2 min");
    expect(agoText(90_000)).toBe("-1:30");
  });
});
