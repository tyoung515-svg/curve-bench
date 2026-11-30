# Sensor map: LibreHardwareMonitor sensor -> Curve Bench id

Source of truth for the ids and units is `docs/CONTRACTS.md` ("Sensor id scheme"). The code is `src/SensorMapper.cs`;
it works on plain data (hardware kind, sensor type, sensor name), so it is tested without hardware (`cb-bridge.exe --selftest-map`, and `test.ps1` section 6a,
which feeds the **real LibreHardwareMonitor dump of this PC** from `tests/data/lhm-dump-x870f-9950x.jsonl` through the mapper).

Evidence marks used below:

- **V**: verified on this PC (9950X, ROG STRIX X870-F GAMING WIFI, LibreHardwareMonitorLib 0.9.6) from the `--dump-sensors` output of 2026-12-01 (and, for the Super I/O fans and the motherboard temperature, a by-value comparison with HWiNFO).
- **L**: the literal name exists in LibreHardwareMonitorLib 0.9.6's string table, but this PC's dump did not contain it (other CPUs / boards).
- **G**: guess.

A sensor LHM does not report (or reports as null/NaN/infinite) produces **no reading**. Nothing is sent as 0 for "unknown", and `cpu.core.<n>.eff_clock` is only sent when LHM has an "(Effective)" clock (never computed). A per-core id is never emitted for a core number >= the number of physical cores.

## Layers (who wins)

1. **User overrides**: `sensor-overrides.json` next to `cb-bridge.exe` (or `--overrides <file>`).
2. **Board profile**: `boards/*.json` next to the exe, chosen by the board model Windows reports (registry `HKLM\HARDWARE\DESCRIPTION\System\BIOS`, `BaseBoardProduct`, matched against the profile's `match.models`; `match.manufacturer` must be contained in `BaseBoardManufacturer`). The bridge logs `board:` and `board profile:` at start-up.
3. **Built-in name rules** (the table below).

A sensor claimed by an earlier layer is not offered to a later one, so nothing is reported twice. Adding a board = adding a file under `bridge/boards/`; no code change.

Rule format (same in both files): `{ "hw_kind": "SuperIO", "hw_name": "Nuvoton NCT6701D", "type": "Fan", "name": "Fan #2", "id": "fan.cpu.rpm", "label": "CPU fan" }`; `type` and `name` are required, `hw_kind` / `hw_name` narrow it (case-insensitive equality). Or match one sensor by its LHM identifier: `{ "lhm_id": "/lpc/nct6701d/0/fan/1", "id": "fan.cpu.rpm", "label": "CPU fan" }`.
Allowed target ids: any id of the CONTRACTS.md table whose LHM value needs no unit conversion (so not `mem.ram.*` or `gpu.<i>.vram.*`); other entries are skipped with a log line. Unit and group are derived from the id; the value is LHM's, rounded to 3 decimals (rpm to whole numbers). Files are read once at start-up.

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
| `cpu.core.<n>.eff_clock` | MHz | Cpu | Clock | `Core #<n+1> (Effective)` | V | absent when LHM has none; never computed |
| `cpu.core.<n>.vid` | V | Cpu | Voltage | `Core #<n+1> VID` | V | group `cores` |
| `cpu.vid` | V | (derived) | | highest of the per-core VIDs | V | the 16 VID sensors used to collide on this id (last one won) |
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
| `board.vrm.temp` | C | Motherboard / SuperIO / EmbeddedController | Temperature | name matches `VRM` or `MOS` | G | absent on this board |
| `board.chipset.temp` | C | same | Temperature | name matches `chipset` or `PCH` | G | absent on this board |
| `board.mb.temp` | C | | | **profile only** (generic `Temperature #n` cannot be told apart) | V | see the profile table |
| `fan.<key>.rpm` | rpm | same | Fan | key from the name: `pump`/`aio`/`water` -> `pump`; `CPU ... Opt` -> `cpuopt`; `cpu` -> `cpu`; `chassis`/`sys`/`system`/`case` + n -> `sys<n>`; bare `Fan #n` -> `fan<n>` (label "Fan header n") | V (generic) / L (named) | other names (e.g. `GPU Fan`) dropped |
| `fan.<key>.duty` | % | same | Control | same key rule | V | LHM `Control` sensors carry the duty as a plain value; the bridge never touches the sensor's `Control` object |
| `drive.<i>.temp` | C | Storage | Temperature | `Temperature`, else `Composite Temperature`, else the first temperature | V | `i` = rank by the number at the end of the LHM device id (`/nvme/0` = 0), not LHM's enumeration order (it listed `/nvme/1` first); two drives with the same model get ` #<i>` in the label |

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

Values are rounded to 3 decimals (rpm and bytes are whole numbers). `Infinity`/`NaN` never reach the wire (readings are dropped). LHM sensors whose `Value` is null are skipped.
