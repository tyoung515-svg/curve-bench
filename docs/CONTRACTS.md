# Curve Bench v1: contracts

Every component (app, `benchd`, the bridge, the readers) builds against this file. Changing a contract means changing this file, `crates/cb-types` and the fixtures **in the same commit**. Do not add fields silently.

## Processes

| Process | Rights | Language | Owns |
|---|---|---|---|
| `curve-bench` (app) | user | Tauri 2: Rust core + web UI | UI, agent mode switch (later), layouts, approval prompts |
| `benchd` (helper) | Windows: LocalSystem service · Linux: root systemd unit | Rust | ALL hardware access, hard limits, journal, ledger DB, test runner |
| `cb-bridge` (Windows only) | spawned by benchd, same rights | C# .NET Framework 4.8 console | ZenStates-Core (SMU, PM table) + LibreHardwareMonitorLib (sensors). stdin/stdout JSON lines |

The app never touches hardware. benchd enforces limits whatever the app asks.

## Transport: app ⇄ benchd

JSON-RPC 2.0, one JSON object per line (UTF-8, `\n` terminated).

- Windows: named pipe `\\.\pipe\curve-bench`. The ACL allows SYSTEM, Administrators and the user who ran the installer (SID saved at install in `%ProgramData%\CurveBench\owner.sid`).
- Linux: unix socket `/run/curve-bench/benchd.sock`, mode 0660, group `curvebench`.
- Notifications (no `id`) flow benchd → app for subscriptions.
- Every response carries `"v": 1` (the protocol version) in `result` or `error.data`.

### Error codes

| code | name | meaning |
|---|---|---|
| -32001 | NotInV1 | method reserved for a later version (all tune writes in v1) |
| -32002 | Unsupported | this hardware/firmware cannot do it (e.g. Shaper read on SMU 98.82) |
| -32003 | LimitRefused | a hard limit refused the request; `data.limit` names it |
| -32004 | Busy | a test is already running |
| -32005 | BridgeDown | cb-bridge not running or not answering |
| -32006 | NotFound | unknown run id, recipe or setting |

## Methods (v1)

| Method | Params | Result |
|---|---|---|
| `system.info` | – | `SystemInfo` |
| `sensors.snapshot` | – | `Snapshot` |
| `sensors.subscribe` | `{ "interval_ms": 1000 }` | `{ "ok": true }`; then `sensors.update` notifications carrying a `Snapshot` |
| `sensors.stats` | – | `{ "since": ts, "stats": { id: Stat } }` |
| `sensors.reset_stats` | – | `{ "since": ts }` |
| `tune.live` | – | `LiveTune` |
| `tune.bios` | – | `BiosTune` |
| `events.list` | `{ "since"?: ts, "boot"?: "current" \| "previous" }` | `{ "events": [Event] }` |
| `events.subscribe` | – | `{ "ok": true }`; then `events.new` notifications carrying an `Event` |
| `bench.tests` | – | `{ "builtin": [TestDef], "recipes": [Recipe] }` |
| `bench.run` | `{ "test": id, "params": {...}, "profile": "C9" }` | `{ "run_id": str }`; then `bench.progress` notifications carrying a `RunProgress` |
| `bench.stop` | `{ "run_id" }` | `{ "ok": true }` |
| `bench.recipe_save` | `{ "recipe": Recipe, "approved_by": "user" \| "mode:yolo" }` | `{ "ok": true }` |
| `status.get` | `{ "refresh"?: bool }` | `{ "components": [Component] }` (see "Status components"); `refresh: true` re-checks everything now instead of answering from the last check |
| `status.subscribe` | – | `{ "ok": true }`; then `status.update` notifications carrying `{ "components": [Component] }` whenever any component's state or detail changes |
| `llm.bench.start` | `{mode?: "gpu"\|"cpu"\|"both", url?: "http://127.0.0.1:PORT", runs?: 1..20, download?: bool}` | `{ok:true}` at once; the bench runs in the background (one at a time; url must be local). See docs/LLM-BENCH.md |
| `llm.bench.status` | – | `{state: idle\|running\|done\|failed, started, finished, request, lines:[str], results:[{target,mode,model?,url?,result}], error, builtin:{name,size_bytes,downloaded,bench_set}}` |
| `gpu.info` | – | `{"gpus":[{index,name,driver,pstate,power_limit_w,power_limit_default_w,power_limit_min_w,power_limit_max_w,max_core_clock_mhz,max_mem_clock_mhz,mem_bus_width_bits,peak_mem_bandwidth_gbs_est,throttle_reasons:[str]}]}` NVIDIA cards via NVML (Linux; `[]` elsewhere for now); any field NVML cannot read is `null`; read only |
| `gpu.memory` | – | `GpuMemory` (see "GPU memory"): per adapter and per process, from the Windows GPU counters; read only |
| `ledger.query` | `{ "kind"?: "run" \| "event" \| "profile", "limit"?: n }` | `{ "rows": [LedgerRow] }` |
| `ledger.append` | `{ "row": LedgerRow }` | `{ "id": str }` |
| `tune.set_co`, `tune.set_pbo`, `tune.set_shaper`, `fans.*` | – | error -32001 NotInV1 |

Timestamps are RFC 3339 strings with offset. Temperatures in °C, voltages in V, power in W, current in A, clocks in MHz, memory in bytes, fan speed in rpm, duty in %.

## Types (source of truth: `crates/cb-types/src/lib.rs`)

### SystemInfo
```json
{"v":1,"cpu":{"name":"AMD Ryzen 9 9950X 16-Core Processor","codename":"GraniteRidge","cores":16,"threads":32,"ccds":2},
 "board":{"vendor":"ASUSTeK COMPUTER INC.","model":"ROG STRIX X870-F GAMING WIFI","bios_version":"1804","bios_date":"2025-11-12"},
 "smu_version":"98.82.0","os":"windows",
 "caps":{"co_read":true,"co_write":false,"pbo_read":true,"pbo_write":false,"shaper_read":false,"shaper_write":false,
         "nvram_read":true,"ifr_layout":"asus-ocmr/1804","sensors":true,"dimm_temps":true,"fans_read":true,"fans_write":false},
 "benchd_version":"0.3.0-preview","bridge":"up"}
```
`caps` are PROBED at start (an SMU command counts only if its status is OK, never inferred from a zero result). `*_write` are false in v1 even when the hardware could.

### Snapshot / Reading / Stat
```json
{"ts":"2026-11-30T22:19:00+07:00","readings":[
 {"id":"cpu.tctl","label":"CPU Tctl","group":"cpu","unit":"C","value":52.4},
 {"id":"cpu.core.3.clock","label":"Core 3 clock","group":"cores","unit":"MHz","value":5120,"core":3},
 {"id":"cpu.core.3.eff_clock","label":"Core 3 effective","group":"cores","unit":"MHz","value":4830,"core":3},
 {"id":"cpu.core.3.usage","label":"Core 3 usage","group":"cores","unit":"%","value":98.0,"core":3}]}
```
Stat: `{"min":44.1,"avg":51.2,"max":60.3,"n":3600}`. benchd keeps stats so they survive an app restart.

Sensor id scheme (components must use exactly these; add new ones to this table first):

| id | unit |
|---|---|
| `cpu.tctl`, `cpu.ccd<k>.temp` | C |
| `cpu.package.temp`, `cpu.core.<n>.temp` (Intel: IA32_PACKAGE_THERM_STATUS / per-core IA32_THERM_STATUS, Tj,max minus readout; label carries the hybrid core type, "Core 4 (E)". AMD Granite Ridge, PM table 0x620205 only: the SMU's per-core temperature, see "PM table per-core values") | C |
| `cpu.package_power` | W |
| `cpu.usage`, `cpu.core.<n>.usage` (per physical core: the busier of its two threads) | % |
| `cpu.core.<n>.clock`, `cpu.core.<n>.eff_clock` (see "Effective clock and VID" below: what it means depends on its `source`) | MHz |
| `cpu.vcore`, `cpu.vid` (max of the per-core VIDs), `cpu.core.<n>.vid` (both may be absent, see below), `cpu.vsoc`, `cpu.vmisc`, `cpu.vddio` | V |
| `mem.dimm.<slot>.temp` (slot like `A2`; Linux: spd5118 hwmon; Windows: the native bridge reads the DDR5 SPD5118 hubs at SMBus 0x50-0x53 = A1, A2, B1, B2 through PawnIO SmbusPIIX4, SMBus reads only, `source: "spd5118"`; a slot with no hub is absent) | C |
| `mem.ram.used`, `mem.ram.total` | bytes |
| `gpu.<i>.temp`, `gpu.<i>.hotspot` | C |
| `gpu.<i>.power` | W |
| `gpu.<i>.usage` | % |
| `gpu.<i>.vram.used` (the driver's total minus free, see "GPU memory"), `gpu.<i>.vram.total` | bytes |
| `board.vrm.temp`, `board.chipset.temp`, `board.mb.temp` (motherboard sensor) | C |
| `fan.<key>.rpm` (key like `cpu`, `pump`, `sys1`) | rpm |
| `fan.<key>.duty` | % |
| `drive.<i>.temp` | C |
| *added in 0.2 (monitor detail views):* | |
| `cpu.core.<n>.power` (LHM "Core #n (SMU)"; the native bridges: the SMU PM table, 0x620205 only, see "PM table per-core values") | W |
| `gpu.<i>.core_clock`, `gpu.<i>.mem_clock` | MHz |
| `gpu.<i>.vcore` | V |
| `gpu.<i>.mem_temp` (memory junction) | C |
| `gpu.<i>.fan.<k>.rpm` (k = 1, 2 …) | rpm |
| `drive.<i>.read_total`, `drive.<i>.write_total` (lifetime, from SMART; coarse) | bytes |
| `disk.<n>.read_rate`, `disk.<n>.write_rate` (Windows PhysicalDisk counters, n = disk number; label = the PDH instance, e.g. `0 C:`) | B/s |
| `disk.<n>.busy` (PhysicalDisk % Idle Time inverted) | % |
| *added in the 0.2 measurement fix:* | |
| `cpu.core.<n>.usage_min` (per physical core: the LESS busy of its two threads; on a CPU without SMT the same as `usage`) | % |
| *added with the Memory tab (Preview), HWiNFO only (absent without HWiNFO's shared memory):* | |
| `mem.mclk` (HWiNFO "Memory Timings / Memory Clock": the DRAM clock, half the data rate: 2800 MHz = DDR5-5600), `mem.uclk` ("Memory Controller Clock (UCLK)"), `mem.fclk` ("Infinity Fabric Clock (FCLK)") | MHz |
| `mem.timing.cl`, `.trcd`, `.trp`, `.tras`, `.trc`, `.trfc`, `.cr` (HWiNFO "Memory Timings": Tcas, Trcd, Trp, Tras, Trc, Trfc, Command Rate) | clk |
| `mem.dimm.<slot>.vdd`, `.vddq`, `.vpp` (the DIMM's PMIC: "VDD (SWA)", "VDDQ (SWB)", "VPP (SWC)") | V |
| `mem.dimm.<slot>.power` (PMIC "Total Power") | W |
| `mem.dimm.<slot>.pmic_hot`, `.pmic_ov`, `.pmic_uv` (PMIC "High Temperature", "Over Voltage", "Under Voltage": 1 = Yes, 0 = No) | flag |
| `mem.bw.read`, `mem.bw.write` (HWiNFO "DRAM Read / Write Bandwidth" on the CPU sensor) | GB/s |

**Board fans, voltages and temperatures on Windows.** `benchd` reads the Super I/O itself through PawnIO's `LpcIO` module (read only, `source: "superio"`) on boards that have a profile in `superio_core::PROFILES` (today the MSI B850M GAMING PLUS WIFI6E, Nuvoton NCT6687D-R; see `docs/boards/msi-b850m-gaming-plus-wifi6e.md`): `fan.<key>.rpm` / `.duty`, `cpu.vcore` (the Super I/O's view, not SVI telemetry), `cpu.vsoc` (only when the PM table has none) and `board.{mb,vrm,chipset}.temp`. A fan header with nothing plugged in is not reported until it has spun. The optional cb-bridge plug-in only fills ids the native bridge does not have.

A sensor the hardware lacks is simply absent; the UI hides its row. Never send 0 for "unknown".

0.2 adds two optional fields to Reading: `device` (the hardware's own name, e.g. `"NVIDIA GeForce RTX 4070 Ti SUPER"`, `"AMD Ryzen 9 9950X"`, `"WD_BLACK SN850X 2000GB"`; set on every cpu/gpu/drive/disk reading the source can name) and `integrated` (`true` only on readings of an integrated GPU; absent otherwise). Old readers ignore both.
`drive.<i>` (LHM storage, temps + SMART totals) and `disk.<n>` (Windows counters, rates) are separate namespaces on purpose: the two numberings are not guaranteed to match, so the UI must not join them by index. It may join them by `device` when both carry the same name.
The measurement fix adds one more optional Reading field, `source` (`"lhm"` | `"hwinfo"`; Linux: `"msr"` | `"pm_table"`): where the number came from, set on `cpu.core.<n>.eff_clock`, `cpu.core.<n>.vid` and `cpu.vid` (the readings whose meaning depends on the source) and absent elsewhere. A reading claimed by a user override has no `source`. Old readers ignore it.
**Memory readings (Memory tab).** On Linux, `mem.fclk`/`mem.uclk`/`mem.mclk` (and `cpu.vsoc`/`cpu.vmisc`) come from the SMU's PM table via ryzen_smu with `source: "pm_table"` (Granite Ridge table 0x620105/0x620205 only, offsets from ZenStates-Core, each value range-checked; other table versions are not decoded). On Windows the bridge maps them from HWiNFO's shared memory only, with `source: "hwinfo"`; LibreHardwareMonitor has none of them on the 9950X / X870-F. HWiNFO's DIMM sensors are named `DDR5 DIMM [#n]: ...`; `n` is the SPD position, the same index LHM's `DIMM #n` uses, so the board profile's `dimm_slots` table names the slot (the owner's board: `#1` -> `A2`, `#3` -> `B2`). HWiNFO's "SPD Hub Temperature" fills `mem.dimm.<slot>.temp` only where LHM gave none. `cpu.vsoc` / `cpu.vmisc` come from the CPU sensor's "CPU VDDCR_SOC Voltage (SVI3 TFN)" / "CPU VDD_MISC Voltage (SVI3 TFN)", `cpu.vddio` from the first reading whose label starts with "CPU VDDIO" (the board chip's "CPU VDDIO / MC"), each only when LHM gave none. HWiNFO does not show tREFI or any subtiming (tCWL, tRRD, tFAW, tWR, tWTR, tRTP, turnarounds): there is no id for them, and the app shows them as "from BIOS / enter by hand", never as 0. The data rate is `2 x mem.mclk`, rounded by the app to the nearest 100 MT/s.
There is no CPU hotspot and no per-core temperature on Zen 5 through LHM: `cpu.tctl` is the hottest point AMD reports, `cpu.ccd<k>.temp` per CCD. The UI says so instead of inventing one.

### Effective clock and VID (0.2 measurement fix)
Measured on a Ryzen 9 9950X (Zen 5, SMT on) against HWiNFO, core 0: with one thread loaded, LibreHardwareMonitor's "Core #n (Effective)" read about 3000 MHz where HWiNFO showed 5790 MHz for the loaded thread and 216 MHz for the idle one: **LHM's per-core effective clock is the average of the core's two threads**. With both threads loaded it agrees (5801 vs 5804 / 5796). LHM's per-core VID read 0.22-0.33 V where HWiNFO showed 1.28-1.30 V: **LHM's per-core VID is wrong on Zen 5**. Core power was identical in both. So:
- `cpu.core.<n>.usage_min` is the less busy thread of the core. A core is judged (clock stretching) only when both of its threads are busy, i.e. `usage_min` is high.
- `cpu.core.<n>.eff_clock`: `source: "msr"` (Linux, benchd as root) = the BUSIER thread's APERF delta / time, the same measure and choice as `hwinfo`; `source: "hwinfo"` = HWiNFO's effective clock of the core's BUSIER thread (by thread usage); `source: "lhm"` = LHM's value, the average over both threads, which is only a clock-stretching measure when `usage_min` is high.
- `cpu.core.<n>.vid` and `cpu.vid` (their max): `source: "hwinfo"` = HWiNFO's per-core VID. Without HWiNFO the bridge sends LHM's VID (`source: "lhm"`) only when it can be trusted; on Zen 5 (CPU family 1Ah, e.g. Granite Ridge), and whenever an LHM per-core VID is below 0.5 V while `cpu.vcore` is above 0.9 V, both are **omitted** (absent, never 0, never the bogus value).
- `source: "pm_table"` (the native bridges, Windows PawnIO and Linux ryzen_smu; Granite Ridge PM table 0x620205 only): `cpu.vid` is the SMU's **package** VID (table offset 0xC4), the value HWiNFO shows as every "Core n VID" on Zen 5 (steady-load medians within 0.006 V on a 9950X). `cpu.core.<n>.vid` is the SMU's **per-core** voltage (0x4F4 + 4 n): a loaded core reads the package VID (within about 0.02 V), an idle or sleeping core reads lower (about 0.8 V). That differs from HWiNFO, which shows the package VID on every core, so a per-core VID taken while that core is loaded (the core probe) means the same with either source; idle cores do not compare across sources.

#### PM table per-core values
`cpu.core.<n>.temp` (0x534 + 4 n), `cpu.core.<n>.power` (0x4B4 + 4 n) and `cpu.core.<n>.vid` (0x4F4 + 4 n) are read from the SMU PM table on table version 0x620205 only, mapped on a 9950X on 2026-12-03 against HWiNFO at idle / 1 / 4 / 32 threads (temperature within 0.5 C at every load, power within 1 % with all cores loaded). Slot n is core n only when every CCD has all 8 cores enabled (the core-fuse map); with fused-off cores (6-core CCDs) the slot of a core is not verified and these ids are **absent**, never guessed. Each value is range-checked (temperature 1-125 C, power 0-60 W, VID 0.2-1.6 V); a value outside is absent. Other table versions: absent until mapped.
- HWiNFO is optional and never required. The bridge reads its shared memory (`Global\HWiNFO_SENS_SM2`, read-only; HWiNFO > Settings > Shared Memory Support) when it is there and fresh; a missing, closed or stale map (the free HWiNFO stops sharing after 12 h) silently falls back to LHM. The `hwinfo` status component ("Status components") shows which of these it is.

### Core probe (0.2)
Built-in test `probe` ("Core probe"): every core alone under the same load so cores can be compared like for like. Params: `seconds_per_core` (int, default 15, 8..60), `cores` (int_list, default `"all"`), `load` (choice `"spin"` | `"heavy"` | `"low"`, default `"spin"`, see "Probe load kinds" below) and `low_cap_pct` (int, default 50, 20..90; read with every load, used only by `"low"`). Per core: 4 s rest, then `seconds_per_core` of a pinned spin load at 100 % on **both logical CPUs of the core** (two threads, one per SMT sibling; one thread on a CPU without SMT; the plan needs 2 load threads, so `max_load_threads` below 2 refuses it); samples from the last `seconds_per_core - 5` seconds of the load count (the first 5 s are settling). Loading only one sibling would leave the core's effective clock reading as an average with an idle thread. Not destructive.
`RunProgress.result` when the probe ends (passed, failed by a WHEA, stopped or aborted), and `data.probe` on the ledger run row:
```json
{"secs_per_core":15,"load":"2 threads (both SMT siblings), spin, pinned","profile":"C10","load_kind":"spin",
 "cores":[{"core":0,"samples":10,"eff_mhz":5612.0,"clock_mhz":5725.0,"usage_pct":99.6,"usage_min_pct":99.3,"vid_v":1.312,"power_w":11.8,"tctl_c":71.2,"ccd_temp_c":69.0,"vcore_v":1.284}]}
```
A probe that did not pass (fixed in 0.2) keeps the lines it gathered: cores it never reached have `samples: 0` and no values. `RunProgress.result.core_order` is the order the cores ran in. The default order is deliberate: on more than 8 cores the upper half first, then the lower half (CCD1 first on the 9950X: 8..15, then 0..7), inherited from core-catch.ps1 and the same in every probe, so probes compare like for like; `params.cores` sets another order. Readers that score or compare probes use only rows with `data.result == "pass"`.
`load` is `"2 threads (both SMT siblings), spin, pinned"` on a CPU with SMT and `"1 thread, spin, pinned"` without. Each field is the mean over the counted samples; a field whose sensor is absent is omitted (never 0). `usage_min_pct` is the mean of `cpu.core.<n>.usage_min`: close to `usage_pct` when both siblings were really loaded. `ccd_temp_c` is the temperature of the core's own CCD. The per-core score is computed in the app from the newest probe of the current profile plus the CO and WHEA history; benchd only measures. The app's rules ("Score v2": the VID margin above the CCD floor, in mV, as the main term) live in the header of `app/src/lib/score.ts`; they read only `data.probe`, the `kind: "profile"` rows' `data.co` and the WHEA events, so they need no contract of their own.

#### Probe load kinds (0.2)
`load` says what runs on both SMT threads of the core under test. The result stores it as **`load_kind`** (`"spin"` | `"heavy"` | `"low"`; absent in a probe taken before the options existed, which is a spin) and the app only compares a probe with probes of the same kind (VIDs at different loads and clocks do not compare). Fixtures: `probe_result.json` (spin), `probe_result_heavy.json`, `probe_result_low.json`.

| `load` | what runs | result fields beside `load_kind` | `load` text |
|---|---|---|---|
| `spin` (default) | the pinned xorshift64 spin, 100 % | – | `2 threads (both SMT siblings), spin, pinned` (unchanged) |
| `heavy` | an AVX2/FMA vector loop (four xorshift64 generators on 256-bit integer lanes feeding eight f32x8 fused-multiply-add accumulators; `crates/bench/src/load.rs`), 100 %. It draws more power per core than the spin (the aim is Cinebench-like, about 11-12 W per core against 7-9 W, so clock stretching can show; **not measured on hardware**, the probe's own `power_w` says what it drew). Written with `std::arch` behind run-time feature detection (`is_x86_feature_detected!("avx2")` and `"fma"`, checked once) with a scalar fallback | `kernel`: `"avx2+fma"` or `"scalar"` (the code that ran; the fallback draws far less) | `2 threads (both SMT siblings), heavy (AVX2/FMA), pinned` or `... heavy (scalar fallback: no AVX2/FMA), pinned` |
| `low` | the spin, with the active power plan's **maximum processor state** (AC) capped at `low_cap_pct` (default 50 %) for the whole run, so the cores sit in a low frequency band (where the Curve Shaper's Min/Low rows apply) | `max_cpu_state_pct`: the state the cores really ran under (the cap, or the plan's own value when that was already lower) | `2 threads (both SMT siblings), spin, max processor state 50 %, pinned` |

`low` changes the user's power plan, so it is guarded (`crates/bench/src/power.rs`, `CpuCap`; Windows `PowerReadACValueIndex` / `PowerWriteACValueIndex` on `PROCESSOR_THROTTLE_MAXIMUM`, then `PowerSetActiveScheme` when the plan is the active one; only the AC value is read or written):
- **Crumb first.** Before anything is changed the run's crumb log gets `POWERCAP set plan=<guid> original_ac=100 applied_ac=50` (on disk, flushed). If that line cannot be written, nothing is changed.
- **Every way out.** The value is put back when the load stops, on stop, abort (WHEA, temperature limit, sensors lost, failed load start), a failed start and a panic (the guard restores when dropped); the crumb gets `POWERCAP restored plan=<guid> ac=100`. A value somebody else changed while the cap was on is left alone (`POWERCAP left ...`). If the value cannot be put back the run ends `failed` with `reason: "power_cap_restore_failed"` and says the PC is still limited.
- **A dead process.** At the next start `BenchRunner::recover_interrupted` (benchd calls it at start) reads the newest probe crumb logs (two weeks) for a `POWERCAP set` line with nothing after it that undid it, and puts the original value back only while the plan still holds the cap's value; the outcome is appended to the log (`POWERCAP recovered ...` / `recovery_left` / `recovery_failed`, the last stays pending for the next start) and shown on the interrupted run (`result.power_cap.recovered`).
- **Refused up front** with -32602 where the plan's value cannot be read (no power control, Linux for now); a cap that cannot be set fails the run before any load starts (`reason: "power_cap_failed"`): a probe labelled low never runs uncapped.
- `RunProgress.result.power_cap` on every low run: `{"asked_pct":50,"original_pct":100,"effective_pct":50,"restore":"restored"}`.

### LiveTune
```json
{"read_at":"…","co":[-26,-26,-26,-26,-25,-25,-25,-25,-21,-22,-22,-21,-24,-24,-21,-21],
 "pbo":{"ppt_w":225,"tdc_a":195,"edc_a":220,"scalar":7.0,"tctl_max_c":95,"boost_override_mhz":0},
 "shaper":null,"shaper_reason":"Unsupported: SMU 0x84 answered UNKNOWN_CMD"}
```
Any field the SMU cannot give is `null` with a `*_reason`.

### BiosTune
```json
{"read_at":"…","bios_version":"1804","var":"VARSTORE_OCMR_SETTINGS_NAME","guid":"A3A3B874-7636-4182-BA1E-F52C584494E3","layout":"asus-ocmr/1804",
 "co_mode":"Per Core","co":[-26,…],
 "pbo":{"ppt_w":225,"tdc_a":195,"edc_a":220,"scalar":7.0,"tctl_max_c":95,"boost_override_mhz":0},
 "shaper":[[{"state":"enabled","value":20},{"state":"enabled","value":20},{"state":"enabled","value":10}], …5 rows Min,Low,Med,High,Max × 3 cols lowT,medT,highT],
 "settings":[{"form":"DRAM Timing Control","prompt":"Refresh Interval","text":"Auto","raw":0,"offset":2166,"verified":false}]}
```
Shaper cell `state`: `auto` | `enabled` | `disabled`; `value` only when enabled.
`settings[].text` comes from the ASUS typed-text field when there is one; `verified` stays false until checked against a BIOS photo for that BIOS version. Values the UI compares (co, pbo, shaper) must come from verified decodes.

### Event
```json
{"id":"…","ts":"2026-11-30T21:14:07+07:00","level":"warn","kind":"whea_corrected","title":"Corrected machine check (WHEA 47)",
 "core":1,"cpu":2,"bank":0,"bank_name":"LS (load/store)","status":"0x9C204000000D0175","detail":"…","profile":"C9","source":"System/WHEA-Logger"}
```
`level`: `ok` | `warn` | `fail`. `kind`: `whea_corrected` | `whea_fatal` | `unclean_shutdown` | `test_fail` | `temp_warn` | `temp_stop` | `dimm_temp` | `bridge_down` | `gpu_xid`.
`gpu_xid` (Linux, from the kernel journal `NVRM: Xid (PCI:...): <code>, ...`): an NVIDIA driver fault, the counterpart of Windows' Display driver Event 4101. `level` is `fail` for driver/hardware Xids (79 fell off the bus, 61/62, 119/120 GSP, ECC 48/63/64/92/94/95, 109, 154) and `warn` for application faults (13, 31, 43, 45, 69); title names the code and meaning, detail carries the PCI address and the driver's text. CPU fault bands and test verdicts ignore it; GPU tuning steps use it.
Unclean shutdown = Kernel-Power 41 (+ 6008). A 1074 from winlogon on behalf of SYSTEM with orderly 6006/109 is a power-button press, NOT a crash.

### Status components (0.2)
The connection lamps in the app's title bar and the status panel behind them. One component per connection the app depends on:
```json
{"components":[
 {"id":"bridge","label":"Sensor bridge","state":"ok","detail":"cb-bridge is running.","since":"2026-12-01T08:00:02+07:00","optional":false},
 {"id":"hwinfo","label":"HWiNFO shared memory","state":"off","detail":"Not sharing: memory timings and DIMM rails need HWiNFO with shared memory.","optional":true}]}
```
`id` is one of the seven below, in this display order. `state`: `ok` (working) | `warn` (working in part, or will stop working unless someone acts) | `fail` (not working) | `off` (not running or not applicable: nothing is wrong with the component's own health). `detail` is one plain sentence for the user, with no volatile numbers (it is re-sent only when it changes). `since` is when `state` last changed (benchd: from when it first checked); left out when unknown. An `off` that only means "cannot be known" (the bridge is not answering, so the driver, HWiNFO and SMU lamps cannot say) starts its `detail` with `Unknown`; the app offers no action on such a row. `optional: true` means the app works without it: an optional component is `off`, never `warn` or `fail`, merely for being absent, and the UI draws `off` grey (a lamp, not an alarm). Components that cannot exist on this OS (the bridge, driver, SMU, HWiNFO and the event log on Linux) are `off` with `optional: true`.

| id | label | optional | derived from | ok | warn | fail | off |
|---|---|---|---|---|---|---|---|
| `helper` | Helper (benchd) | no | **the app only**, from its own connection to benchd; benchd never sends it | connected | connecting or reconnecting | not reachable | – |
| `bridge` | Sensor bridge | no (Windows) | benchd's supervisor of cb-bridge | up | restarted (it died and came back, within the last 10 min), or starting | gave up after its one restart (down) | no bridge on this OS |
| `driver` | PawnIO driver | no (Windows) | bridge `status.pawnio` (same value as `hello.pawnio`) | `ok` | – | `missing` or `error` | unknown (bridge not answering) |
| `hwinfo` | HWiNFO shared memory | **yes** | bridge `status.hwinfo` | map present and updating | map present but stale (poll older than 30 s, or HWiNFO marked it inactive), or HWiNFO is running and stopped sharing after it had been sharing | – | not running, or Shared Memory Support off (never a fault) |
| `events` | Event log watch | no (Windows) | the event source's live watch | watching | live reads failing (retrying) | the watch did not start | no event log on this OS |
| `bios` | BIOS settings (NVRAM) | no | `caps.nvram_read` + `caps.ifr_layout`, plus one probe read when no layout matched | NVRAM read ok and a layout matched this BIOS | NVRAM read ok but no layout for this BIOS (values cannot be decoded) | a layout matched but the read fails | no layout and the read fails: not available on this board |
| `smu` | SMU access | no (Windows) | `caps.co_read`, `caps.pbo_read`, `caps.shaper_read` (the probe), plus whether the BIOS read supplies the Curve Shaper (matched layout with a Shaper grid, NVRAM readable) | CO and PBO limits read, and the Shaper from the SMU ("CO, PBO limits and Curve Shaper reads work") or, when the SMU cannot read it, from the BIOS ("CO from SMU, Shaper from BIOS") | something needed is missing: CO or PBO limits not readable while another read works, or the Shaper available from neither the SMU nor the BIOS | none of the three SMU reads work | not probed yet / bridge down |

The `hwinfo` row, from the user's side: `ok` = shared memory present and updating; `warn` = present but stale (the free HWiNFO stops sharing 12 hours after Shared Memory Support was ticked, or HWiNFO stopped polling); `off` = HWiNFO is not running or Shared Memory Support is off, detail `"Not sharing: memory timings and DIMM rails need HWiNFO with shared memory."`. The app offers a manual "fix" action on this row in `warn` and `off`; it never runs by itself (see "HWiNFO sharing after 12 hours").

The `smu` row, from the user's side: the lamp answers "can the app read what it needs to read", not "does every SMU message work". Curve Optimizer and the PBO limits come from the SMU (`tune.live`); the Curve Shaper comes from the SMU when it can, else from the BIOS settings (`tune.bios`, the saved NVRAM values). On SMU 98.82 / BIOS 1804 (the owner's PC) the SMU answers the Shaper read with `UNKNOWN_CMD` (`caps.shaper_read` false) and the BIOS layout decodes the Shaper, so the lamp is `ok` with the detail `"CO from SMU, Shaper from BIOS (SMU 98.82.0)."`. It is `warn` only when something needed is missing: CO or PBO limits not readable while another SMU read works, or the Shaper readable from neither (detail `"... Curve Shaper read is not supported on SMU <v>. The BIOS settings do not provide it either."`); `fail` when none of the three SMU reads work (the BIOS cannot make up for a lost SMU). benchd decides this from its own two readers; the `bios` row stays a separate lamp, so an unreadable NVRAM turns the `bios` lamp (and the SMU lamp amber when the SMU cannot read the Shaper), never the SMU lamp red.

#### HWiNFO sharing after 12 hours
HWiNFO persists the tick-box as `SensorsSM=1` in the `[Settings]` section of `HWiNFO64.INI` (program folder). The free version switches sharing off after 12 hours of run time and "has to be manually enabled again" (HWiNFO manual, chapter 11 and the footnote of the feature table); the INI keeps saying `SensorsSM=1`, and per forum reports the 12 hours run from when the box was last ticked, so a restart with the saved settings does not bring sharing back. A restart is therefore **not** offered: v1 has no `hwinfo.restart` method. The app shows a guided panel instead (Settings > General / User interface > Shared Memory Support, tick it, OK) with a "check again" button, which is `status.get` with `refresh: true`. Sources and what was not verified: `runs/v2/status-report.md`.

### GPU memory (0.2)
`gpu.<i>.vram.used` and `gpu.<i>.vram.total` come from the graphics driver (NVIDIA: NVML / LibreHardwareMonitor): **used = total - free**, as the driver counts it. Measured on the owner's RTX 4070 Ti SUPER, that reads about 0.35-0.65 GB above what the applications hold and above HWiNFO's "Allocated". HWiNFO's "GPU Memory Available" is the **free** amount, not the used one, so putting the two side by side confuses. The UI therefore shows, for every GPU (the integrated one too, when its block is shown), **used / total and free**, and labels the used figure "driver: total − free". The sensor ids and units do not change; nothing is hidden or corrected.

`gpu.memory` (no params) says where the memory goes, from the Windows GPU counters, read only:
```json
{"ts":"2026-12-01T10:00:00+07:00","note":"Shared memory counts under each process.","adapters":[
 {"gpu":0,"luid":"0x00000000_0x0000F3A1","name":"NVIDIA GeForce RTX 4070 Ti SUPER","dedicated_total":17171480576,"dedicated_used":2989297664,
  "processes":[{"pid":4120,"name":"game.exe","dedicated":1288490188}],"process_count":14}]}
```
- `dedicated_used` = `\GPU Adapter Memory(*)\Dedicated Usage` (instance `luid_0x<hi>_0x<lo>_phys_<k>`, the physical parts of one adapter added up): what Windows says the applications hold on the adapter. It is a different measure from `gpu.<i>.vram.used` (driver total - free) and is shown next to it, never instead of it.
- `processes` = `\GPU Process Memory(*)\Dedicated Usage` (instance `pid_<pid>_luid_0x<hi>_0x<lo>_phys_<k>`), per adapter, the largest first, at most **8**, each at least **16 MiB**; `process_count` counts every process with any dedicated memory on that adapter. A process shows up once per adapter it uses, and **shared memory counts under each process** that has it mapped, so the figures can add up to more than `dedicated_used`; `note` says so and the UI prints it beside the list. `name` is the executable's file name from a process snapshot (no path, no command line; no process is opened), absent when the process is gone.
- `gpu` is the `i` of the `gpu.<i>.*` sensors the adapter is: matched by the adapter's own name (the graphics kernel's registry string, via `D3DKMTQueryAdapterInfo`) against the readings' `device`, then by dedicated memory size within 3 %. Two identical cards, or anything else that cannot be told apart, stay `null` (an adapter with `gpu: null` and no users is left out; the UI lists matched adapters only). `dedicated_total` is the graphics kernel's dedicated segment size and is not always equal to `gpu.<i>.vram.total` (the driver's own figure).
- **Collection:** benchd reads the counters only when a client asks, and at most **every 5 s** however many clients ask (they share one read); a read that takes more than 2.5 s is dropped (the call answers no adapters). Nothing is written to the stats or the ledger. The app asks every 5 s while the GPU detail panel is open. Windows only; Linux answers no adapters (TODO: DRM fdinfo / nvidia-smi).
- Process names are the user's own business: the app shows them only on screen, and the mock backend uses made-up names so that screenshots can be public.
- Fixture: `fixtures/json/gpu_memory.json` (made-up process names), `cb-types::GpuMemory`.

### TestDef / Recipe / RunProgress
```json
{"id":"catch","name":"Catch test","kind":"builtin","group":"quick","params":{"rounds":{"type":"int","default":4,"min":1,"max":48},"cores":{"type":"int_list","default":"all"}},"destructive":false}
```
0.2 adds the optional TestDef field `group` (`"quick"` | `"soak"` | `"memory"`): which part of the Bench page the test belongs to. A helper that predates it sends none, and the app treats a test without a group as `"quick"`. Param kinds seen so far: `int`, `bool`, `int_list` (as before) and, for the overnight soaks, `time` (`{"type":"time","format":"HH:MM","optional":true}`: a 24-hour clock time) and `recipe` (`{"type":"recipe"}`: the id of an approved recipe); the core probe adds `choice` (`{"type":"choice","options":["spin","heavy","low"],"default":"spin"}`: one of a short list of strings).
Recipe (external tool adapter, stored as JSON in `%ProgramData%\CurveBench\recipes\`):
```json
{"id":"corecycler-screen-1iter","tool":"CoreCycler 0.11.0.3","launch":{"exe":"powershell.exe","args":["-NoProfile","-ExecutionPolicy","Bypass","-File","script-corecycler.ps1"],"cwd":"<tool dir>","env":{"DOTNET_ROLL_FORWARD":"Major"}},
 "done":{"log_glob":"logs/CoreCycler_*.log","pattern":"CoreCycler finished!"},
 "fail":{"patterns":["ERROR","FATAL"],"whea":true,"unclean_shutdown":true},
 "result":{"pattern":null},"timeout_min":40,"approved_by":"user","approved_at":"…"}
```
RunProgress: `{"run_id":"…","test":"catch","state":"running|passed|failed|stopped","pct":42.0,"crumb":"round 1 core 9 burst sec 3","started":"…","ended":null,"result":null}`. `result` is `null` while a run runs, with one exception (0.2): an overnight soak reports `{"live": SoakLive}` there while it runs (see "Overnight soaks"); the final report replaces it.

### LedgerRow
`{"id":"…","kind":"run|event|profile","ts":"…","profile":"C9","data":{…}}`. Import from the two existing ledgers maps their runs and profiles 1:1 into `data`.

**Profile timeline.** A `kind: "profile"` row is in effect from `data.public.when_ts`, else `data.enteredAt`, else its `ts`. Rows with `data.status` `"draft"` or `"planned"` were never entered and are **not** in effect. A profile row's name is its `profile` field, else `data.name`, else its id (`C12-entered` and `C12-r2` are revisions of `C12`). Runs (`bench.run`'s `profile`) and events are tagged with that **name**, never a revision's row id; benchd maps a row id it receives to the name (and keeps what it was given as `data.profile_tag_given`).

**Memory boots.** Memory boots `M0`, `M1`... are `kind: "profile"` rows with `data.domain: "memory"` (no schema change: the `kind` CHECK and the append-only triggers stay as they are). They are **not** on the CPU profile timeline (runs and events are never tagged `M0`); they have their own memory timeline. Data of a memory boot row (the web tool's `mem.boots[]` entry): `{"domain":"memory","rate":5600,"div":1,"fclk":2000,"t":{"cl":40,"trcd":40,"trp":40,"tras":80,"trc":135,"trfc":824,"trefi":32768},"v":{"vdd":1.26,"vddq":1.26,"vpp":1.82,"vsoc":1.19,"vddio":1.26,"misc":1.1},"temp":38.5,"kinds":["volt"],"plan":{"next":"volt","set":{"v":{"vdd":1.35,"vddq":1.35}}},"mismatch":[{"field":"v.vdd","plan":1.35,"live":1.26}],"read":{"source":"hwinfo","at":"…","hand":["t.trefi"]},"public":{"when_ts":"…"}}` (`plan`, `mismatch` and `read` are written by the app's "Record this boot"; imported rows lack them). Their notes and boot events are `kind: "event"` rows `{"domain":"memory","boot":"M1","t":"note|post|whea|memerr|crash","text":"…"}`. The kit is an event row `{"domain":"memory","t":"kit","kit":{"part":"KF556C40-32","sticks":2,"gb":32,"rank":"dual","prate":5600,"pvolt":1.25,"pmax":1.35,"pt":{…}},"plan":{"skip":{}},"ack":{},"known":null}`; the newest one counts (the importer writes `mem-kit` from the web tool's `mem.kit`). A rail accepted above its ceiling is an event row `{"domain":"memory","t":"ack","rail":"vdd","v":1.4,"boot":"M2"}`. A memory test result is a `kind: "run"` row tagged with the memory boot it judges (`profile: "M1"`): `{"domain":"memory","bench":"Memory test","test":"memtest_manual" | <recipe id>,"result":"pass|fail","errors":0,"test_no":null,"minutes":95,"cycles":3,"tool":"TestMem5 anta777 Extreme","dimm_peak_c":{"A2":44.5,"B2":45.0},"dimm_warn":false,"cpu_profile":"C14","started":"…","ended":"…"}`. All of these are written with `ledger.append`.

**Run rows.** benchd reads `tune.live` just before a run starts and writes on every run row it records: `data.live_tune` (the LiveTune object as read, or `{"co":null,"co_reason":"…"}` when the read failed or took over 4 s), `data.co_check` = `{"status":"match|differs|unknown","profile_row":"C12-entered","compared":16,"diffs":[{"core":2,"profile":-28,"live":-29}],"reason"?:"…"}` (the live CO against the CO of the profile row that put the tagged name in effect; `unknown`, with the reason, when either side is missing) and `data.mem_boot` (the memory boot in effect at the run's start, or null).

**Retag corrections.** Rows are never changed. A run tagged with the wrong profile is corrected by appending a `kind: "event"` row `{"correction":"retag","target":"<run row id>","from":"C11","to":"C10","reason":"…"}` with `profile` = the new name; the newest correction of a run wins. Readers (the Ledger tab) show the corrected tag next to the original. `cb-ledger retag <run-id> <profile> --reason TEXT --db PATH` writes one (it refuses to run without an explicit `--db`); `cb-ledger timeline` prints both timelines and the corrections. There is no RPC for it in this version: the app only reads corrections.

### Overnight soaks (0.2)

Three built-in tests in the group `"soak"`, for the faults that came at idle and light load (freezes with no WHEA) and after hours of heavy all-core load (a corrected WHEA after 4.5 h). Every soak repeats a **cycle** until its stop time. One run at a time, like every test.

| id | name | one cycle |
|---|---|---|
| `soak_light` | Overnight light soak | `catch_rounds` rounds of the catch test (its phases, unchanged), then `idle_min` minutes of plain idle. The default (2 rounds, 40 min) is what `soak-overnight.ps1` ran on the night of 2026-12-01 |
| `soak_idle` | Overnight idle-transition soak | `rounds` rounds of the idle-transition test, then `idle_min` minutes of plain idle |
| `soak_heavy` | Overnight heavy soak | one run of an approved external recipe (a CoreCycler or y-cruncher recipe from `bench.tests().recipes`); the next iteration starts when it ends |

Params (`bench.run`; unknown keys are refused, as everywhere):

| param | tests | type | default | meaning |
|---|---|---|---|---|
| `until` | all | `"HH:MM"` (24 h, optional) | – | stop at the next time the clock reads this, also past midnight. It wins over `hours`. Refused if it is less than 10 minutes or more than 16 hours away (-32602) |
| `hours` | all | int 1..16 | 6 | run this long; used when `until` is absent |
| `catch_rounds` | `soak_light` | int 1..8 | 2 | catch rounds per cycle |
| `rounds` | `soak_idle` | int 1..8 | 1 | idle-transition rounds per cycle |
| `idle_min` | `soak_light`, `soak_idle` | int 5..120 | 40 / 20 | minutes of plain idle between the cycles' work |
| `cores` | `soak_light`, `soak_idle` | `"all"` or a list of core numbers | `"all"` | as for the catch test |
| `stop_on_whea` | all | bool | false | end the soak at the first WHEA event. Otherwise it runs to its time and then reports `failed` (reason `whea`), like every other test |
| `recipe` | `soak_heavy` | string, required | – | id of the recipe to repeat. It must be approved and unchanged since approval (see below) |

A soak needs sensor readings (it watches Tctl all night and stops at the usual 95 C limit, or if the readings stop for 5 s); without them `bench.run` answers -32005. The load of `soak_light` and `soak_idle` is one pinned thread at a time (the same limits as the catch test).

**Time.** The run's length is wall-clock time: `until` (or start + `hours`). The runner checks it every step, stops the load and finishes cleanly (state `passed`, or `failed` with reason `whea`). It does not wait for a cycle to end. For a stop time the wall clock is also checked, so a PC that slept through it still stops at it. benchd's own backstop for a soak that hangs is 16.5 hours (the other built-in tests: 6 hours).

**Memory.** The plan holds ONE cycle (at most 8 x 16 x 4 + 1 phases) and the executor walks it again and again, so a 16 hour soak costs what a 20 minute plan costs. Progress is the share of the run's time that has passed (below 100 until the end).

**Crumb log** (`<data>\runs\<test>\<test>-<profile>-<stamp>.log`, flushed to disk per line, the catch test's format with a cycle): `soak_light` and `soak_idle` write one line per second during work, naming round, core, phase and cycle, and one line per 10 s during the plain idle gap. The idle gap is named like the PowerShell soak named it:
```
03:07:11.250 START test=soak_light profile=C10 cores=8,9,... rounds=2 sensors=True hours=5.90 idle_min=40
03:07:12.300 PHASE cycle=1 catch start
03:07:12.301 round=1 core=8 phase=full cycle=1 sec=1 vid=1.2 eff=5400 tctl=51.2 vdd=1.1
03:27:40.100 PHASE cycle=1 idle start 40 min
03:27:41.000 phase=idle cycle=1 sec=1 tctl=44.1 vdd=0.9 ccd0=41.5 ccd1=39 dimm.A2=36.5 dimm.B2=37     (then sec=11, 21, ...)
04:07:41.000 PHASE cycle=1 done
09:00:03.000  DONE soak finished, no freeze
```
The idle line is the soak's **heartbeat**: besides `tctl=` and `vdd=` it carries `ccd<k>=` for every `cpu.ccd<k>.temp` and `dimm.<slot>=` for every `mem.dimm.<slot>.temp` the machine has (CCDs in numeric order, then DIMM slots by name; nothing at all on a machine without them, never a 0). `soak_heavy`'s heartbeat carries the same columns. The per-second load lines keep `tctl=` and `vdd=` only. A WHEA event adds a `WHEA ... core=N ...` line; a keep-awake that could not be held adds `NOTE keep-awake: ...`. `soak_heavy` writes `PHASE cycle=N heavy start recipe=<id> timeout_min=<n>`, a heartbeat `phase=heavy cycle=N sec=<s> tctl=.. vdd=..` every 10 poll periods, `TOOL <last line of the tool's log>` when it changes, and `PHASE cycle=N heavy end <outcome>`.

**Live progress.** While a soak runs, every `bench.progress` carries `pct`, `crumb` (`cycle 3 idle sec 840 tctl 41`) and `result: {"live": SoakLive}`:
```json
{"kind":"soak_light","cycle":3,"phase":"idle","detail":"idle sec 840","elapsed_s":11320,"remaining_s":10280,"ends_at":"2026-12-02T09:00:00+07:00","cycles_done":2,"whea":0}
```
`phase` is `"catch"` | `"idle-transition"` | `"idle"` | `"heavy"`; for `soak_heavy` `cycle` is the iteration and `detail` the tool's last log line.

**Keep-awake.** From its start to its end (finish, stop, abort, even a crash of the run) the runner holds a power request that keeps the PC from sleeping; the display may still turn off. Windows: `PowerCreateRequest` + `PowerSetRequest(PowerRequestSystemRequired)`, which works from a service; it is cleared when the run ends, and Windows drops it if benchd dies. Linux: not done yet (TODO: an inhibitor lock); the summary then says `keep_awake: "not_held: ..."`. A soak whose request could not be made still runs, and says so (summary, crumb log).

**Summary.** When a soak ends, in any way, `RunProgress.result.soak` is a `SoakSummary` (and `result.summary` its one-line `text`), and the ledger run row has the same object as `data.summary` (also on a stopped or failed soak). Fixture: `fixtures/json/soak_summary.json`.
```json
{"kind":"soak_light","outcome":"finished","planned_hours":5.9,"ran_hours":5.9,"cycles":6,"cycles_complete":6,
 "whea":{"total":1,"by_core":{"3":1}},"unclean_shutdowns":0,"tctl_peak_c":63.4,"ccd_peak_c":{"0":61.8,"1":58.5},"dimm_peak_c":{"A2":41.5,"B2":42.0},
 "keep_awake":"held","power":{"plan":"Balanced","ac_sleep_min":30,"idle_min":372,"idle_source":"last_input","may_sleep":true,"note":"the PC may go to sleep right after this run"},
 "text":"5.9 h, 6 cycles, 1 WHEA event (core 3), peak Tctl 63.4 C"}
```
`outcome`: `finished` | `stopped` | `aborted` | `interrupted` (a freeze cut it short, see below). `cycles` counts cycles started, `cycles_complete` those that ran to their end. `whea.by_core` counts the WHEA events the event log showed during the run, per core (an event that names no core is only in `total`); `unclean_shutdowns` the Kernel-Power 41 events since the start. Peaks are the highest `cpu.tctl`, `cpu.ccd<k>.temp` and `mem.dimm.<slot>.temp` readings; the DIMM map is empty on a machine without DIMM sensors. `soak_heavy` adds `iterations` (`n`, `outcome` = `passed` | `failed` | `stopped` | `cut_at_end`, `seconds`, `reason`; the last 40).

**Power plan check.** After the last sample, before the request is let go, the runner reads the active plan's sleep timeout on AC power (`PowerReadACValueIndex`, 0 = never) and how long the console session has had no input (`WTSSessionInfo.LastInputTime`; if that cannot be read, the length of the run stands in and `idle_source` says `run_length`). If the PC has been idle longer than the timeout, `power.may_sleep` is true and `power.note` is exactly `the PC may go to sleep right after this run` (it did, at 09:00, after the good night). `power` is absent when the plan cannot be read.

**`soak_heavy` and recipes.** The recipe runs through the same engine as any recipe (own log pattern, `fail` patterns, WHEA and shutdown checks, `timeout_min` per iteration). Rules: an unapproved, unknown or edited recipe is refused (-32003 `recipe.not_approved` / `recipe.hash_mismatch` from benchd, `recipe_approval` / `recipe_hash` from the runner) before anything starts; the approval record is checked again before EVERY iteration, so re-approving different content during the night ends the soak (`reason: "recipe_not_approved"`) instead of launching it; the recipe cannot be saved while a soak uses it (-32004); an iteration that fails ends the soak as `failed` with that iteration's reason (the finding is the point); the last iteration is clipped to the soak's end, and a tool the clock cut short is `cut_at_end`, not a failure. No temperature limit is applied to the external tool (as for any recipe); the peaks are recorded.

**A soak a freeze cut short.** Crumbs are on disk before the work of each step. At the next benchd start the runner finds the run's journal entry still `running`, reads its crumb log and closes it: state `failed`, `result.reason` `"unclean_shutdown"` when the event log has a Kernel-Power 41 logged after the run began (the first one at or after the last crumb; a minute of slack), else `"interrupted"`; `progress.crumb` is `interrupted at cycle 3 idle sec 1431: <summary text>` (a catch phase reads `cycle 2 round 1 core 9 burst sec 4`). The ledger run row (`ts` = when the run began, `ended` null, result `fail`, `interrupted: true`) carries `note` (that crumb), `last_crumb_at` (when the machine stopped writing: the start plus the span of the crumb log), `unclean_shutdown_at` (the time of that event, which is the reboot, not the crash; null when none) and `summary` (a `SoakSummary` with `outcome: "interrupted"`, `interrupted: true`; cycles, WHEA lines and peak Tctl come from the log; `ccd_peak_c` and `dimm_peak_c` are the highest value of each `ccd<k>=` / `dimm.<slot>=` column a heartbeat wrote, so they can be below the true peak (the heartbeat is every 10 s and the load lines carry no CCD or DIMM column) and are empty for a log written before the heartbeat had them). Written once: the journal entry is closed by the first start.

**Memory group.** `group: "memory"` is reserved for the RAM work (TestMem5-style recipes, DIMM-temperature-guarded soaks). No built-in test has it. The Memory tab (Preview) offers an approved external recipe as the memory test when its `id`, `tool` or `launch.exe` contains `testmem5` or `tm5` (case-insensitive); otherwise it shows the manual steps (TestMem5, anta777 Extreme config, 3 cycles) and a result form, and writes the result with `ledger.append` as above.

## Transport: benchd ⇄ cb-bridge (Windows)

benchd spawns `cb-bridge.exe` (same rights) and talks over its stdin/stdout, one JSON object per line. stderr is a log. benchd restarts it once on exit, then reports `bridge: "down"` and error -32005.

Request `{"id": 7, "cmd": "sensors", "args": {}}` → response `{"id": 7, "ok": true, "result": …}` or `{"id": 7, "ok": false, "error": "text", "status": "UNKNOWN_CMD"}`.

| cmd | result |
|---|---|
| `hello` | `{"bridge_version","zenstates_version","lhm_version","pawnio":"ok\|missing\|error","smu_version","codename","cpu_name","cores","ccds"}` |
| `probe` | `{"co_read":bool,"pbo_read":bool,"shaper_read":bool,"statuses":{"GetDldoPsmMargin":"OK",…,"GetAllCurveShaperMargins":"UNKNOWN_CMD"}}` (a capability is true only when the SMU status is OK) |
| `sensors` | `{"readings":[Reading…]}` using the sensor id table above (the bridge maps LibreHardwareMonitor sensors to our ids; unmapped sensors are dropped) |
| `co_read` | `{"co":[i32;cores]}` |
| `pbo_read` | `Pbo` (fields it cannot read are null) |
| `shaper_read` | `ShaperGrid` or error with the SMU status |
| `status` | `{"pawnio":"ok\|missing\|error","pawnio_detail":null,"hwinfo":{"state":"ok\|stale\|off","poll_age_s":1,"running":true,"was_ok":true,"reason":null}}` (see below) |
| `quit` | `{"ok":true}` then exit |

The bridge has no write command. Any other `cmd` answers `{"ok":false,"error":"refused"}`.

`status` is cheap (no hardware access, no sensor pass) and benchd sends it about every 2 s for the status lamps:
- `pawnio` / `pawnio_detail`: the PawnIO driver state, the same string as `hello.pawnio`; `pawnio_detail` says why when it is not `ok` (e.g. "process is not elevated"), else `null`.
- `hwinfo.state`: `ok` = HWiNFO's shared memory (`Global\HWiNFO_SENS_SM2`) exists, carries the `HWiS` signature and its poll time is at most 30 s old; `stale` = the mapping exists but is not live (poll time older than 30 s, signature marked inactive, or a layout the bridge cannot read); `off` = no such mapping (HWiNFO not running, Shared Memory Support off, or the bridge was started with `--no-hwinfo`). `poll_age_s`: age of the poll time when there is a mapping, else `null`. `running`: whether a `HWiNFO64`/`HWiNFO32` process exists, looked up only when `state` is not `ok` (`null` = not checked). `was_ok`: this bridge process has seen the map `ok` at some earlier time (so `off` + `running` + `was_ok` means "HWiNFO stopped sharing"). `reason`: the bridge's own diagnostic for a non-`ok` state, for logs and the status detail, else `null`.
- `driver` (optional): `"pawnio-intel"` when benchd's own Windows bridge runs on an Intel CPU (IntelMSR module; no SMU, so the SMU lamp is off); `"pawnio-native"` when benchd's own Windows bridge (win_bridge, PawnIO RyzenSMU + AMDFamily17 modules) answers; `"ryzen_smu"` when benchd's in-process Linux bridge answers; then `pawnio`/`pawnio_detail` describe the ryzen_smu kernel module (`missing` = not loaded, `error` = benchd not root) and `hwinfo.state` is `"n/a"` (HWiNFO is Windows only). Absent = PawnIO (cb-bridge).
- A bridge too old for `status` answers `refused`; benchd then shows `driver`, `hwinfo` as `off` ("unknown") and keeps the rest.

## Hard limits benchd enforces (v1)
- No SMU write method exists in v1. Bridge commands are an allowlist of READ commands plus the PM table; any other id is refused in the bridge AND in benchd.
- No NVRAM writes. No raw SMN, no arbitrary SMU message.
- Only one bench run at a time; a run stops itself at its timeout.
- External recipes run only after `approved_by` is set; benchd re-checks the recipe hash at launch. `soak_heavy` is held to the same rule for the recipe it names (and the runner re-checks it before each iteration).
- A built-in soak runs at most 16 hours; benchd stops one that hangs after 16.5 hours (other built-in tests: 6 hours).

## Fixtures
- `fixtures/json/*.json`: one example per type above (from real data where we have it). 0.2 adds `test_defs.json` (the quick catch test and the three soaks, with `group`), `soak_summary.json`, `status.json`, `bridge_status.json`, `gpu_memory.json`, and `probe_result_heavy.json` and `probe_result_low.json` beside `probe_result.json`.
- Hardware-derived fixtures stay OUT of the repo (ASUS firmware is not ours to publish). Tests read them from the `CB_FIXTURES` environment variable (env var only, there is no default path):
  - `ifr-1804\899407D7.efi.0.0.en-US.uefi.ifr.txt`, `ifr-2604\body_1.efi.0.0.en-US.uefi.ifr.txt` (IFRExtractor output)
  - `ifr-1804\899407D7.efi` (the raw setup module, for a native Rust IFR parser)
  - `nvram\VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin` (live C9 settings)
  - `bios-1804.cap`, `bios-2604.cap` (ASUS capsules; hashes match ASUS)
  Tests that need them skip (not fail) when `CB_FIXTURES` is unset or the files are missing.
- Golden values the BIOS reader must reproduce from the 1804 .bin: CO `[-26,-26,-26,-26,-25,-25,-25,-25,-21,-22,-22,-21,-24,-24,-21,-21]`; Shaper Min +20 +20 +10, Low +20 +20 +5, Med +20 +5 +3, High +18 0 -2, Max +18 -2 -4; PPT/TDC/EDC text 225/195/220; scalar 7.0; DRAM VDD/VDDQ text 1.25000; Tcl/Trcd/Trp/Tras text 40/40/40/80; Refresh Interval text Auto. 2604 layout: Shaper starts at 0x78B (1804: 0x78A), PPT number field 0x470 (1804: 0x46F).
