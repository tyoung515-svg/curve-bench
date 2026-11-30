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
 "benchd_version":"0.1.0","bridge":"up"}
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
| `cpu.package_power` | W |
| `cpu.usage`, `cpu.core.<n>.usage` (per physical core: the busier of its two threads) | % |
| `cpu.core.<n>.clock`, `cpu.core.<n>.eff_clock` | MHz |
| `cpu.vcore`, `cpu.vid` (max of the per-core VIDs), `cpu.core.<n>.vid`, `cpu.vsoc`, `cpu.vmisc`, `cpu.vddio` | V |
| `mem.dimm.<slot>.temp` (slot like `A2`) | C |
| `mem.ram.used`, `mem.ram.total` | bytes |
| `gpu.<i>.temp`, `gpu.<i>.hotspot` | C |
| `gpu.<i>.power` | W |
| `gpu.<i>.usage` | % |
| `gpu.<i>.vram.used`, `gpu.<i>.vram.total` | bytes |
| `board.vrm.temp`, `board.chipset.temp`, `board.mb.temp` (motherboard sensor) | C |
| `fan.<key>.rpm` (key like `cpu`, `pump`, `sys1`) | rpm |
| `fan.<key>.duty` | % |
| `drive.<i>.temp` | C |

A sensor the hardware lacks is simply absent; the UI hides its row. Never send 0 for "unknown".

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
`level`: `ok` | `warn` | `fail`. `kind`: `whea_corrected` | `whea_fatal` | `unclean_shutdown` | `test_fail` | `temp_warn` | `temp_stop` | `dimm_temp` | `bridge_down`.
Unclean shutdown = Kernel-Power 41 (+ 6008). A 1074 from winlogon on behalf of SYSTEM with orderly 6006/109 is a power-button press, NOT a crash.

### TestDef / Recipe / RunProgress
```json
{"id":"catch","name":"Catch test","kind":"builtin","params":{"rounds":{"type":"int","default":4,"min":1,"max":48},"cores":{"type":"int_list","default":"all"}},"destructive":false}
```
Recipe (external tool adapter, stored as JSON in `%ProgramData%\CurveBench\recipes\`):
```json
{"id":"corecycler-screen-1iter","tool":"CoreCycler 0.11.0.3","launch":{"exe":"powershell.exe","args":["-NoProfile","-ExecutionPolicy","Bypass","-File","script-corecycler.ps1"],"cwd":"<tool dir>","env":{"DOTNET_ROLL_FORWARD":"Major"}},
 "done":{"log_glob":"logs/CoreCycler_*.log","pattern":"CoreCycler finished!"},
 "fail":{"patterns":["ERROR","FATAL"],"whea":true,"unclean_shutdown":true},
 "result":{"pattern":null},"timeout_min":40,"approved_by":"user","approved_at":"…"}
```
RunProgress: `{"run_id":"…","test":"catch","state":"running|passed|failed|stopped","pct":42.0,"crumb":"round 1 core 9 burst sec 3","started":"…","ended":null,"result":null}`.

### LedgerRow
`{"id":"…","kind":"run|event|profile","ts":"…","profile":"C9","data":{…}}`. Import from the two existing ledgers maps their runs and profiles 1:1 into `data`.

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
| `quit` | `{"ok":true}` then exit |

The bridge has no write command. Any other `cmd` answers `{"ok":false,"error":"refused"}`.

## Hard limits benchd enforces (v1)
- No SMU write method exists in v1. Bridge commands are an allowlist of READ commands plus the PM table; any other id is refused in the bridge AND in benchd.
- No NVRAM writes. No raw SMN, no arbitrary SMU message.
- Only one bench run at a time; a run stops itself at its timeout.
- External recipes run only after `approved_by` is set; benchd re-checks the recipe hash at launch.

## Fixtures
- `fixtures/json/*.json`: one example per type above (from real data where we have it).
- Hardware-derived fixtures stay OUT of the repo (ASUS firmware is not ours to publish). Tests read them from the `CB_FIXTURES` environment variable (env var only, there is no default path):
  - `ifr-1804\899407D7.efi.0.0.en-US.uefi.ifr.txt`, `ifr-2604\body_1.efi.0.0.en-US.uefi.ifr.txt` (IFRExtractor output)
  - `ifr-1804\899407D7.efi` (the raw setup module, for a native Rust IFR parser)
  - `nvram\VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin` (live C9 settings)
  - `bios-1804.cap`, `bios-2604.cap` (ASUS capsules; hashes match ASUS)
  Tests that need them skip (not fail) when `CB_FIXTURES` is unset or the files are missing.
- Golden values the BIOS reader must reproduce from the 1804 .bin: CO `[-26,-26,-26,-26,-25,-25,-25,-25,-21,-22,-22,-21,-24,-24,-21,-21]`; Shaper Min +20 +20 +10, Low +20 +20 +5, Med +20 +5 +3, High +18 0 -2, Max +18 -2 -4; PPT/TDC/EDC text 225/195/220; scalar 7.0; DRAM VDD/VDDQ text 1.25000; Tcl/Trcd/Trp/Tras text 40/40/40/80; Refresh Interval text Auto. 2604 layout: Shaper starts at 0x78B (1804: 0x78A), PPT number field 0x470 (1804: 0x46F).
