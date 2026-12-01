# Sensor map: LibreHardwareMonitor sensor -> Curve Bench id

Source of truth for the ids and units is `docs/CONTRACTS.md` ("Sensor id scheme"). The code is `src/SensorMapper.cs`;
it works on plain data (hardware kind, sensor type, sensor name), so it is tested without hardware (`cb-bridge.exe --selftest-map`, and `test.ps1` section 6a,
which feeds the **real LibreHardwareMonitor dump of this PC** from `tests/data/lhm-dump-x870f-9950x.jsonl` through the mapper).

Evidence marks used below:

- **V**: verified on this PC (9950X, ROG STRIX X870-F GAMING WIFI, LibreHardwareMonitorLib 0.9.6) from the `--dump-sensors` output of 2026-12-01 (and, for the Super I/O fans and the motherboard temperature, a by-value comparison with HWiNFO).
- **L**: the literal name exists in LibreHardwareMonitorLib 0.9.6's string table, but this PC's dump did not contain it (other CPUs / boards).
- **G**: guess.

A sensor LHM does not report (or reports as null/NaN/infinite) produces **no reading**. Nothing is sent as 0 for "unknown", and `cpu.core.<n>.eff_clock` is only sent when LHM or HWiNFO has an effective clock (never computed). A per-core id is never emitted for a core number >= the number of physical cores.

## Layers (who wins)

1. **User overrides**: `sensor-overrides.json` next to `cb-bridge.exe` (or `--overrides <file>`).
2. **Board profile**: `boards/*.json` next to the exe, chosen by the board model Windows reports (registry `HKLM\HARDWARE\DESCRIPTION\System\BIOS`, `BaseBoardProduct`, matched against the profile's `match.models`; `match.manufacturer` must be contained in `BaseBoardManufacturer`). The bridge logs `board:` and `board profile:` at start-up.
3. **Built-in name rules** (the table below).

A sensor claimed by an earlier layer is not offered to a later one, so nothing is reported twice. Adding a board = adding a file under `bridge/boards/`; no code change.

Rule format (same in both files): `{ "hw_kind": "SuperIO", "hw_name": "Nuvoton NCT6701D", "type": "Fan", "name": "Fan #2", "id": "fan.cpu.rpm", "label": "CPU fan" }`; `type` and `name` are required, `hw_kind` / `hw_name` narrow it (case-insensitive equality). Or match one sensor by its LHM identifier: `{ "lhm_id": "/lpc/nct6701d/0/fan/1", "id": "fan.cpu.rpm", "label": "CPU fan" }`.
Allowed target ids: any id of the CONTRACTS.md table whose LHM value needs no unit conversion (so not `mem.ram.*`, `gpu.<i>.vram.*` or `drive.<i>.read_total` / `write_total`, and not `disk.<n>.*`, which benchd owns); other entries are skipped with a log line. Unit and group are derived from the id; the value is LHM's, rounded to 3 decimals (rpm to whole numbers). `device` / `integrated` (below) are filled in for rule-claimed readings too. Files are read once at start-up.

### The profile for this board: `boards/asus-rog-strix-x870-f.json`

Super I/O is a Nuvoton NCT6701D (`/lpc/nct6701d/0`). LibreHardwareMonitorLib 0.9.6 lists `ROG STRIX X870E-E` and `X870-I` but not the `X870-F`, so all its names are generic. The assignments come from comparing one LHM dump with HWiNFO (which knows this board) by value; the two snapshots were not simultaneous, so only unambiguous matches are used.

| LHM sensor | Value in the dump | HWiNFO | Bridge id | Note |
|---|---|---|---|---|
| Fan #2 (+ its Control) | 887 rpm | "CPU" | `fan.cpu.rpm`, `fan.cpu.duty` | V |
| Fan #5 (+ Control) | 807 rpm | "Chassis4" / "Chassis 5" | `fan.cha4.rpm`, `fan.cha4.duty` | **header 4 vs 5 not certain** |
| Fan #6 (+ Control) | 808 rpm | "Chassis4" / "Chassis 5" | `fan.cha5.rpm`, `fan.cha5.duty` | **#5 -> 4 and #6 -> 5 is HWiNFO's order, unconfirmed; swap the two ids in the profile if unplugging a fan shows the opposite** |
| Fan #7 (+ Control) | 3020 rpm | "AIO Pump" | `fan.pump.rpm`, `fan.pump.duty` | V |
| Temperature #2 | 32 C | "Motherboard" (32) | `board.mb.temp` | V |
| Fan #1, #3, #4 | 0 rpm | - | not in the profile | nothing plugged in; see "unlabelled fan headers" |
| Temperature #1 (41), #3 (3), #4 (23), #5 (84), #6 (14) | | | unmapped | unidentified |

`board.vrm.temp` stays absent: HWiNFO shows no VRM temperature on this board. `board.chipset.temp` stays absent: HWiNFO's chipset temperature comes from "AMD Chipset (xHCI)", not the Super I/O, and LHM has no equivalent sensor.

The profile's `dimm_slots` is `["A1","A2","B1","B2"]`: LHM numbers DIMMs by SPD bus position (`DIMM #1` and `DIMM #3` are populated here), which makes them A2 and B2, the slots ASUS recommends for two modules. Not confirmed against HWiNFO.

### Voltages: deliberately NOT mapped (`cpu.vsoc`, `cpu.vmisc`, `cpu.vddio`)

The Super I/O reports these voltages (dump values); none can be tied to a rail without a simultaneous HWiNFO sample.

| LHM sensor | V | Remark |
|---|---|---|
| `Vcore` | 1.112 | mapped to `cpu.vcore` ("Vcore (Super I/O)"); LHM has no SVI sensor for this CPU |
| `+3.3V` | 3.344 | board rail |
| `AVCC` | 3.376 | board rail |
| `+3V Standby` | 3.376 | board rail (HWiNFO 3VSB) |
| `CMOS Battery` | 3.248 | battery (HWiNFO VBAT) |
| `CPU Termination` | 1.672 | LHM's generic label for this input |
| **`Voltage #7`** | 1.064 | candidate for vmisc / vsoc / vddio (1.0-1.25 V range) |
| **`Voltage #14`** | 1.136 | candidate for vmisc / vsoc / vddio |
| **`Voltage #15`** | 1.232 | candidate for vsoc / vddio |
| `Voltage #2`, `#5`, `#6` | 0.992 / 1.000 / 0.992 | ~1.0 V rails (HWiNFO lists "Chipset0 VDD", "CHIPSET Standby"); not CPU rails as far as can be told |
| `Voltage #13` | 1.832 | very probably HWiNFO's "1.8V PLL" |
| `Voltage #11`, `#12` | 0.528 / 0.152 | unknown (likely scaled inputs) |

To finish it: take an LHM dump and a HWiNFO sample at the same moment (HWiNFO exposes its readings through shared memory), match to 3 decimals, then add rules for `cpu.vsoc` / `cpu.vmisc` / `cpu.vddio` to the board profile.

## Built-in rules

Hardware kinds are LHM `HardwareType` names. "First CPU" means only the first `Cpu` hardware is used.

| id | unit | LHM hardware | LHM type | LHM name rule | Evidence | Notes |
|---|---|---|---|---|---|---|
| `cpu.tctl` | C | Cpu | Temperature | `Core (Tctl/Tdie)` (any name starting `Core (Tctl`) | V | |
| `cpu.ccd<k>.temp` | C | Cpu | Temperature | `CCD<n> (Tdie)`, k = n-1 | V | `CCDs Max/Average (Tdie)` not mapped |
| `cpu.package_power` | W | Cpu | Power | `Package` | V (exists) | what LHM's "Package" is on Zen 5 is unchecked |
| `cpu.usage` | % | Cpu | Load | `CPU Total` | V | |
| `cpu.core.<n>.usage` | % | Cpu | Load | **`CPU Core #k` are the 32 LOGICAL processors** (k-1 = OS logical processor index). Core n = the OS's core for that processor (see below); value = the **busiest** logical processor of the core | V | needs the OS table; without it nothing is emitted |
| `cpu.core.<n>.clock` | MHz | Cpu | Clock | `Core #<n+1>` | V | 16 physical cores; `Bus Speed`, `Cores (Average...)` dropped |
| `cpu.core.<n>.usage_min` | % | Cpu | Load | the **least** busy logical processor of the core (same table and sensors as `usage`) | V | 0.2 fix. On a core with one logical processor it equals `usage`. See "Effective clock, VID and HWiNFO" below |
| `cpu.core.<n>.eff_clock` | MHz | Cpu | Clock | `Core #<n+1> (Effective)`, **unless HWiNFO's map supplies it** (below) | V | absent when neither has one; never computed. `source` = `lhm` / `hwinfo`. **LHM's value is the average of the core's two threads** |
| `cpu.core.<n>.vid` | V | Cpu | Voltage | HWiNFO `Core <n> VID`; else LHM `Core #<n+1> VID` **only when it can be trusted** | V | group `cores`. `source` = `hwinfo` / `lhm`. **Omitted on Zen 5 without HWiNFO** (below) |
| `cpu.core.<n>.power` | W | Cpu | Power | `Core #<n+1> (SMU)` | V | 0.2. LHM counts cores from 1, ids from 0; same core cap as the per-core VID (no id for a core the OS does not have); group `cores`. The 16 values of the dump are 0.03-2.2 W at idle (the SMU's per-core estimate, not a package split: they do not add up to `Package`) |
| `cpu.vid` | V | (derived) | | highest of the per-core VIDs (same `source` as they have) | V | omitted whenever the per-core VIDs are. The 16 VID sensors used to collide on this id (last one won) |
| `cpu.vcore` | V | Cpu; fallback Motherboard / SuperIO / EC | Voltage | Cpu: name starts `Core` and contains `SVI` (`Core (SVI2 TFN)`); fallback: a board sensor named `Vcore` or `CPU Vcore` | V (Super I/O) | on the 9950X LHM has no SVI sensor, only the Super I/O `Vcore` (label "Vcore (Super I/O)") |
| `cpu.vsoc`, `cpu.vmisc` | V | Cpu | Voltage | name starts `SoC` (`SoC (SVI2 TFN)`) / contains `MISC` | G | **not present for the 9950X**; absent (see the voltage table above) |
| `cpu.vddio` | V | Motherboard / SuperIO / EC | Voltage | name matches `VDDIO`, `VDD_IO`, `VDDQ`, `DRAM` | G | absent on this board |
| `mem.ram.used` | bytes | Memory device **`Total Memory` (`/ram`)** | Data | `Memory Used` x 2^30 | V | **not** `Virtual Memory` (`/vram`, commit charge): it has sensors with the same names and used to win by being first |
| `mem.ram.total` | bytes | same | Data | (`Memory Used` + `Memory Available`) x 2^30 | V | |
| `mem.dimm.<slot>.temp` | C | Memory (one device per DIMM) | Temperature | sensor named `DIMM #<i>` (the SPD limit / resolution sensors on the same device are ignored); slot = table[i], default `A1,A2,B1,B2` | V (`DIMM #1`, `#3` exist) / G (slot letters) | an index without a slot name is not reported |
| `gpu.<i>.temp` | C | GpuNvidia / GpuAmd / GpuIntel | Temperature | `GPU Core` | V | `i`: discrete GPUs first, integrated (Ryzen iGPU `AMD Radeon(TM) Graphics`) last, so `gpu.0` is the RTX 4070 Ti SUPER and `gpu.1` the iGPU |
| `gpu.<i>.hotspot` | C | same | Temperature | `GPU Hot Spot` | V | |
| `gpu.<i>.power` | W | same | Power | `GPU Package`, else `GPU Power`, else the first Power sensor | V | iGPU: first sensor is `GPU Core` (0 W) |
| `gpu.<i>.usage` | % | same | Load | `GPU Core` | V | |
| `gpu.<i>.vram.used` / `.total` | bytes | same | SmallData | `GPU Memory Used` / `GPU Memory Total` x 2^20 | V | SmallData = MB |
| `gpu.<i>.core_clock` | MHz | same | Clock | `GPU Core` | V | 0.2. NVIDIA 210 MHz idle, Ryzen iGPU 600 MHz (`GPU SoC` clock ignored) |
| `gpu.<i>.mem_clock` | MHz | same | Clock | `GPU Memory` | V | 0.2. NVIDIA 405, iGPU 2800 |
| `gpu.<i>.vcore` | V | same | Voltage | `GPU Core Voltage` (NVIDIA), `GPU Core` (AMD, Intel) | V | 0.2. NVIDIA 0.87 V, iGPU 1.14 V; `GPU SoC` and `GPU Memory` voltages are not vcore |
| `gpu.<i>.mem_temp` | C | same | Temperature | `GPU Memory Junction` (NVIDIA); on `GpuAmd` also plain `GPU Memory` | V (NVIDIA) / L (AMD name) | 0.2. The Ryzen iGPU has no such sensor, so `gpu.1.mem_temp` is absent. The AMD name is from LHM 0.9.6's `AmdGpu` constructor (Temperature "GPU Memory"); no AMD discrete card on this PC to check it |
| `gpu.<i>.fan.<k>.rpm` | rpm | same | Fan | `GPU Fan <k>` (NVIDIA: `GPU Fan 1`, `GPU Fan 2`); an unnumbered `GPU Fan` (AMD, Intel) is k = 1 | V (NVIDIA) / L (unnumbered) | 0.2. A GPU fan reading 0 rpm **is reported** (zero-rpm mode at idle is normal, and the fan really exists); unlike an unlabelled board header, which needs to have spun once. The duty sensors (type Control, `GPU Fan <k>`) are not in the contract. The iGPU has no fan sensors |
| `board.vrm.temp` | C | Motherboard / SuperIO / EmbeddedController | Temperature | name matches `VRM` or `MOS` | G | absent on this board |
| `board.chipset.temp` | C | same | Temperature | name matches `chipset` or `PCH` | G | absent on this board |
| `board.mb.temp` | C | | | **profile only** (generic `Temperature #n` cannot be told apart) | V | see the profile table |
| `fan.<key>.rpm` | rpm | same | Fan | key from the name: `pump`/`aio`/`water` -> `pump`; `CPU ... Opt` -> `cpuopt`; `cpu` -> `cpu`; `chassis`/`sys`/`system`/`case` + n -> `sys<n>`; bare `Fan #n` -> `fan<n>` (label "Fan header n") | V (generic) / L (named) | other names (e.g. `GPU Fan`) dropped |
| `fan.<key>.duty` | % | same | Control | same key rule | V | LHM `Control` sensors carry the duty as a plain value; the bridge never touches the sensor's `Control` object |
| `drive.<i>.temp` | C | Storage | Temperature | `Temperature`, else `Composite Temperature`, else the first temperature | V | `i` = rank by the number at the end of the LHM device id (`/nvme/0` = 0), not LHM's enumeration order (it listed `/nvme/1` first); two drives with the same model get ` #<i>` in the label. A storage device without a temperature sensor gets no `drive.<i>` at all (so no totals either) |
| `drive.<i>.read_total` / `.write_total` | bytes | Storage | Data | `Data Read` / `Data Written` x 2^30 | V | 0.2. Same `i` as the drive's temperature. **LHM `Data` = GiB (2^30 bytes)**, see "Where the Data unit comes from" below. Whole GiB, so the total is exact to about 1 GiB ("coarse" in the contract). Other Data sensors of the drive (`Free Space`, `Total Space`) are not these |

### Effective clock, VID and HWiNFO (the 0.2 measurement fix)

Measured on this PC (9950X, SMT on) with HWiNFO running alongside, core 0:

| Core 0 | LHM via the bridge | HWiNFO |
|---|---|---|
| idle, effective clock | 1228 | T0 1103, T1 481 |
| 1 thread pinned on logical CPU 0, effective clock | about 3000 (= the average of both threads) | T0 5790, T1 216 |
| 2 threads pinned on CPU 0 + 1, effective clock | 5801 | T0 5804, T1 5796 |
| VID, idle and under load | 0.22-0.33 V (wrong) | 1.275-1.305 V |
| core power | 6.7 W (1T), 9.3 W (2T) | the same (correct) |

So (1) **LHM's `Core #n (Effective)` is the average of the core's two threads**: a core with one busy thread looks about 50 % "stretched" although nothing is wrong; (2) **LHM's per-core `Core #n VID` is garbage on Zen 5 (Granite Ridge)**. The bridge therefore:

- sends `cpu.core.<n>.usage_min` (the less busy thread, from the same load sensors as `usage`), so a reader can tell whether a core's effective clock is a fair sample (both threads busy) or an average with an idle thread;
- reads **HWiNFO's shared memory** (`Global\HWiNFO_SENS_SM2`, opened read-only; `src/HwinfoSource.cs`) when it is running with Shared Memory Support on and the map is fresh (poll time within 30 s; the free HWiNFO stops sharing after 12 h and the bridge then falls back silently, reopening the map when it comes back). From it:
  - `cpu.core.<n>.vid` = HWiNFO's `Core <n> VID`, `source: "hwinfo"`; `cpu.vid` = the highest of them. A VID of 0 or a row of another type/unit is not used.
  - `cpu.core.<n>.eff_clock` = HWiNFO's effective clock of the core's **busier thread** (`Core <n> T0/T1 Effective Clock`), `source: "hwinfo"`. Busier = higher `Core <n> T0/T1 Usage` from HWiNFO; if it has no usage rows, the LHM per-thread loads; with no usage at all, the higher of the two clocks. A core with only a T0 row (no SMT) uses it. HWiNFO's numbering is physical core 0-based, T0 = the core's first logical processor.
  - cores HWiNFO has no effective clock for keep LHM's value (`source: "lhm"`).
- without HWiNFO: `cpu.core.<n>.eff_clock` stays LHM's (`source: "lhm"`); per-core VID and `cpu.vid` are **omitted** (absent, never 0, never the bogus value) when the CPU is Zen 5 (OS CPU family 26 = 1Ah from `PROCESSOR_IDENTIFIER`, or ZenStates codename `GraniteRidge`), or whenever an LHM per-core VID is below 0.5 V while `cpu.vcore` is above 0.9 V. On other CPUs LHM's VIDs are kept (`source: "lhm"`).
- a user override (`sensor-overrides.json`) or board-profile rule that claims one of these ids wins over both, and carries no `source`.
- HWiNFO is never required: `--no-hwinfo` turns the source off; `--hwinfo-probe` prints what the bridge finds in the map (read only, no elevation); `--map-dump <dump> --hwinfo-live [--cpu-family 26]` replays a saved LHM dump through the mapper with the real HWiNFO map.

Test coverage: `--selftest-map` (a hand-built HWiNFO image in the real layout, no HWiNFO needed) and `test.ps1` section 6a (the real LHM dump of this PC: VIDs omitted, `usage_min`, `source: "lhm"` effective clocks).

### Memory readings from HWiNFO (Memory tab)
LHM has no memory clock, timings or PMIC rails on the 9950X / X870-F, and no `cpu.vsoc` / `cpu.vmisc` / `cpu.vddio` (above). When HWiNFO's shared memory is there and fresh, `MapHwinfoMemory` (after the LHM layers, so it only fills what LHM left empty; every reading has `source: "hwinfo"`) maps these labels, exactly as HWiNFO 8.x shows them on the reference machine (a HWiNFO layout dump of 2026-11-30):

| id | HWiNFO sensor | label | HWiNFO type / unit |
|---|---|---|---|
| `mem.mclk` | `Memory Timings` | `Memory Clock` | clock / MHz (2800 = DDR5-5600) |
| `mem.timing.cl` .. `.trfc`, `.cr` | `Memory Timings` | `Tcas`, `Trcd`, `Trp`, `Tras`, `Trc`, `Trfc`, `Command Rate` | other / `T` -> unit `clk` |
| `mem.uclk`, `mem.fclk` | `CPU [#0]: …` | `Memory Controller Clock (UCLK)`, `Infinity Fabric Clock (FCLK)` | clock / MHz |
| `mem.bw.read`, `mem.bw.write` | `CPU [#0]: …` | `DRAM Read Bandwidth`, `DRAM Write Bandwidth` | other / GB/s (MB/s would be divided by 1000) |
| `cpu.vsoc`, `cpu.vmisc` | `CPU [#0]: …` | starts `CPU VDDCR_SOC Voltage`, `CPU VDD_MISC Voltage` (SVI3 TFN) | volt / V |
| `cpu.vddio` | any (board chip) | starts `CPU VDDIO` (`CPU VDDIO / MC`) | volt / V |
| `mem.dimm.<slot>.vdd`, `.vddq`, `.vpp` | `DDR5 DIMM [#n]: …` | `VDD (SWA) Voltage`, `VDDQ (SWB) Voltage`, `VPP (SWC) Voltage` | volt / V |
| `mem.dimm.<slot>.power` | `DDR5 DIMM [#n]: …` | `Total Power` | power / W |
| `mem.dimm.<slot>.pmic_hot`, `_ov`, `_uv` | `DDR5 DIMM [#n]: …` | `PMIC High Temperature`, `PMIC Over Voltage`, `PMIC Under Voltage` | other / Yes-No -> 1 / 0, unit `flag` |
| `mem.dimm.<slot>.temp` | `DDR5 DIMM [#n]: …` | `SPD Hub Temperature` | temp; only when LHM gave no `DIMM #n` |

`[#n]` is the SPD position, the index LHM's `DIMM #n` uses, so `dimm_slots` names it (#1 -> A2, #3 -> B2 here). Not mapped: `Memory Clock Ratio`, the PMIC's `1.8V VOUT` / `1.0V VOUT` / `VIN`, the board's `VMISC` (the CPU's own SVI3 reading is used). HWiNFO shows no tREFI and no subtimings; the app asks for those by hand. `--selftest-map` checks all of this on a hand-built image of the real layout.

### `device` and `integrated` (0.2)

Two optional Reading fields (contract paragraph under the id table). Both are set in one pass at the end of `SensorMapper.Map`, so readings claimed by an override or a board profile get them too, and both are left out of the JSON when unset (`JObj.AddIfSet`, and `integrated` only when true).

- `device` = the LHM hardware name, on every `cpu.*`, `gpu.*` and `drive.*` reading: `"AMD Ryzen 9 9950X"`, `"NVIDIA GeForce RTX 4070 Ti SUPER"`, `"AMD Radeon(TM) Graphics"`, `"WD_BLACK SN850X 2000GB"` (two identical drives share the name; tell them apart by the id). `gpu.*` and `drive.*` take the name of the sensor's own hardware. A `cpu.*` reading takes the name of the first `Cpu` hardware (the package `MapCpu` uses) **even when LHM sources it from another device**: `cpu.vid` (derived from the per-core VIDs) and the Super I/O fallbacks `cpu.vcore` / `cpu.vddio` would otherwise carry `Nuvoton NCT6701D`. If there is no `Cpu` hardware at all the field is simply absent. No `device` on `mem.*`, `board.*` or `fan.*` (not in the 0.2 contract; `disk.<n>.*` is benchd's).
- `integrated: true` on every reading whose sensor belongs to an integrated GPU (the mapper's `IsIntegratedGpu`: AMD `Radeon(TM) Graphics`, Intel UHD / Iris / HD). Discrete GPU readings and everything else omit the key. On this PC: every `gpu.1.*` reading.

### Where the `Data` unit comes from (drive totals)

LHM's `SensorType.Data` is GB = 2^30 bytes (the mapper already relies on that for `Total Memory`). For the storage "Data Read" / "Data Written" sensors this was checked in the IL of the vendored LibreHardwareMonitorLib.dll 0.9.6 and DiskInfoToolkit.dll 1.1.2 (no source is on disk; the IL was read with System.Reflection.Metadata): `StorageDevice.CreateSensors` creates "Data Read" (index 21) and "Data Written" (index 22) with sensor type 12 (= `Data`; the `SensorType` enum of the same DLL has Data = 12, SmallData = 13) whose value is `SmartInfo.HostReads` / `HostWrites` converted to `float`, unscaled. For NVMe, `DiskHandler.UpdateSmartInfo` / `AddDiskNVMe` store `HostReads = (DataUnitsRead * 1000) >> 21`. An NVMe data unit is 1000 x 512 bytes = 512 000 bytes, so `units x 1000 / 2^21 = units x 512 000 / 2^30`: **whole GiB, truncated**. SATA drives go through vendor-specific `SmartAttributeHandler` conversions into the same field (not checked drive by drive; this PC has only NVMe). Example from the dump: `/nvme/1` Data Written 51364 -> 55 151 675 047 936 bytes (55.2 TB / 51364 GiB).

### Unlabelled fan headers

A generic `Fan #n` that no profile or override names is reported **only after it has read above 0 rpm at some point in this bridge process**, and then stays reported (a fan that stops is something the user must see). Headers nobody plugged a fan into read 0 forever; showing them would just be noise. Their duty (`fan.fan<n>.duty`) follows the same rule. Fans named by a profile, an override, or by LHM's own words ("CPU Fan", "Chassis Fan 2") are always reported, 0 rpm included. On this PC Fan #1, #3 and #4 are the 0 rpm headers, so `fan.fan1/3/4.*` do not appear.

### Per-core usage and the OS topology

LibreHardwareMonitorLib 0.9.6 names its load sensors `CPU Core #1` .. `CPU Core #32` on the 32 logical processors of the 9950X, in OS order. The bridge asks the OS (`GetLogicalProcessorInformationEx`, `RelationProcessorCore`; a plain OS query, no driver) which logical processors form each core, numbers the cores by their lowest logical processor, and reports `cpu.core.<n>.usage` = the maximum over the core's logical processors. A 2n / 2n+1 layout is **not assumed** (on this PC it happens to be 2n / 2n+1; `--show-topology` prints the table, and `test.ps1` also runs the mapper with a table that pairs n with n+16). If the OS table is unavailable, or the number of load sensors does not equal the number of logical processors it lists, **no per-core usage is emitted** (and the bridge logs why, once). Without an OS table but with exactly as many load sensors as per-core clocks (no SMT), they are taken as per-core. Per-thread sensors named `CPU Core #c Thread #t` (a naming other LHM versions or CPUs may use) are also supported (max over the threads). Systems with more than 64 logical processors (processor groups) are not covered.

## Calibrating on the real PC

```powershell
# elevated PowerShell, no stress load running
.\bridge\bin\cb-bridge.exe --dump-sensors > dump.jsonl      # one JSON line per raw LHM sensor, with mapped_to (null = dropped)
```

`dump.jsonl` is UTF-16 when produced by Windows PowerShell's `>`; convert it to UTF-8 (`Get-Content dump.jsonl | Set-Content -Encoding utf8NoBOM`, or `[IO.File]::WriteAllLines`) before feeding it to `--map-dump` (UTF-8 only).

Replay a dump through the mapper without hardware:

```powershell
.\bin\cb-bridge.exe --map-dump tests\data\lhm-dump-x870f-9950x.jsonl --boards boards --board-vendor "ASUSTeK COMPUTER INC." --board-model "ROG STRIX X870-F GAMING WIFI" --topology pairs:16
```

`--topology` is a synthetic OS table for the replay (`pairs:N`, `split:N`, `flat:N`, `none`). The committed dump is the 2026-12-01 output of `--dump-sensors` without its `mapped_to` column (that column was produced by the old mapper); it contains hardware model names only, no serial numbers or user data.

## Numbers

Values are rounded to 3 decimals (rpm and bytes are whole numbers; drive totals are whole GiB x 2^30). `Infinity`/`NaN` never reach the wire (readings are dropped). LHM sensors whose `Value` is null are skipped.
