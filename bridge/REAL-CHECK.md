# Real-hardware check for cb-bridge (elevated)

The automated tests never touch hardware (no PawnIO, no SMU, no elevation); real mode is exercised only by the check below. Run it **once, elevated**,
on a machine you want to verify (the reference machine is a Ryzen 9 9950X), before relying on the bridge. All of it is read-only: the bridge has no
write command, and the code references no ZenStates-Core / LibreHardwareMonitor setter (`test.ps1` section 7 checks that statically).

Do not run a stress load, CoreCycler, Cinebench or the catch test at the same time: the check wants an idle, stable machine so that "changed"
readings and CO values are attributable to the bridge.

## 0. Preconditions

- Windows 11 with .NET Framework 4.8 (in-box). No SDK, no NuGet.
- **PawnIO driver installed** (namazso, signed; get it from https://pawnio.eu, see `packaging/PAWNIO.md`; the reference machine used v2.2.0). Both
  ZenStates-Core and LibreHardwareMonitorLib talk to it (`\\?\GLOBALROOT\Device\PawnIO`). The bridge does not install it. If it is missing the bridge
  answers `hello` with `"pawnio":"missing"` and every SMU command with an error; sensors that need the driver (CPU, Super I/O, DIMM) are then absent.
- An **elevated** process (Administrator or LocalSystem). Not elevated -> the bridge refuses to touch hardware and says so on stderr / `pawnio:"error"`.

## 1. Build and hardware-free tests (any shell, not elevated)

```powershell
cd <repo>\bridge
.\build.ps1          # in-box csc.exe -> bin\cb-bridge.exe + DLLs + config + licences
.\test.ps1           # expect: passed: 72   failed: 0   ALL PASSED
.\bin\cb-bridge.exe --selftest-map     # sensor mapper self test, expect: selftest-map: PASS
.\bin\cb-bridge.exe --selftest-load    # loads ZenStates-Core + LibreHardwareMonitorLib and all their dependencies (metadata only, no driver); expect: selftest-load: PASS
```

## 2. The check (elevated PowerShell)

```powershell
Start-Process powershell -Verb RunAs -ArgumentList '-NoProfile','-NoExit','-ExecutionPolicy','Bypass','-File',
  '<repo>\bridge\tools\real-check.ps1'
```

(`-NoExit` keeps the window open so the output can be read.) The script starts `bin\cb-bridge.exe` in real mode, sends
`hello, probe, co_read, pbo_read, shaper_read, sensors, sensors (2 s later), set_co (must be refused), quit`, prints PASS / WARN / FAIL lines
and saves `bin\real-check\real-check-<stamp>.jsonl` (every request and response) and `...stderr.log` (the bridge log). Exit code 0 = no FAIL.
WARN means "differs from the fixtures": the PC may have been re-tuned, or a guessed sensor name did not match. FAIL means protocol/safety trouble.
`real-check.ps1 -Fake` runs the same script against `--fake` as a dry run (no elevation, no hardware).

Typical start-up takes a few seconds (driver, SMU bring-up, LibreHardwareMonitor enumerating GPUs, drives and DIMM SPD). The script allows 120 s for `hello`.

## 3. What each answer should look like on the reference machine (9950X, ASUS ROG STRIX X870-F)

| cmd | expected |
|---|---|
| `hello` | `pawnio:"ok"`, `cpu_name:"AMD Ryzen 9 9950X 16-Core Processor"`, `codename:"GraniteRidge"`, `cores:16`, `ccds:2`, `smu_version:"98.82.0"`, `zenstates_version:"1.93.770.0"`, `lhm_version:"0.9.6.0"`, `bridge_version:"0.2.0-preview"` |
| `probe` | `co_read:true`, `pbo_read:true`, `shaper_read:false`; statuses `GetDldoPsmMargin:"OK"`, `GetPBOScalar:"OK"`, `GetAllCurveShaperMargins:"UNKNOWN_CMD"`. `pbo_read:true` is expected but unproven: only `ryzen-smu-cli --get-pbo-scalar` is known to work here. |
| `co_read` | `{"co":[-26,-26,-26,-26,-25,-25,-25,-25,-21,-22,-22,-21,-24,-24,-21,-21]}` while profile C9 is live (`fixtures/json/live_tune.json`). Compare with `ryzen-smu-cli --get-offsets-terse` if it differs. |
| `pbo_read` | `{"ppt_w":null,"tdc_a":null,"edc_a":null,"scalar":7,"tctl_max_c":null,"boost_override_mhz":null}`. Only the scalar has a verified live source; see section 5. |
| `shaper_read` | `{"ok":false,"error":"Unsupported: SMU 0x84 answered UNKNOWN_CMD on SMU 98.82.0","status":"UNKNOWN_CMD"}`, never a grid of zeros. |
| `sensors` | About 96 readings with the board profile. CPU: `cpu.tctl`, `cpu.ccd0/1.temp`, `cpu.package_power`, `cpu.usage`, `cpu.vcore` (Super I/O), and for each of the **16** cores `clock`, `eff_clock` (with `"source"`: `hwinfo` when HWiNFO's shared memory is on, else `lhm`), `usage` (busiest of its 2 threads), `usage_min` (the less busy one) and, **only with HWiNFO running** (shared memory on), `vid` with `"source":"hwinfo"` (no `cpu.core.16+`), plus `cpu.vid` = the highest VID. Without HWiNFO there are no per-core VIDs and no `cpu.vid`: LHM's 0.2-0.3 V are wrong on Zen 5 and are left out. Memory: `mem.ram.used/total` (from Total Memory, about 62 GiB), `mem.dimm.A2/B2.temp`. GPUs: `gpu.0.*` = RTX 4070 Ti SUPER, `gpu.1.*` = iGPU. Drives: `drive.0/1.temp`. Board (profile `boards/asus-rog-strix-x870-f.json`): `fan.cpu`, `fan.cha4`, `fan.cha5`, `fan.pump` (`.rpm` and `.duty`), `board.mb.temp`. Absent on purpose: `fan.fan1/3/4` (0 rpm headers), `board.vrm.temp`, `board.chipset.temp`, `cpu.vsoc`, `cpu.vmisc`, `cpu.vddio`. The bridge log shows `board profile: ASUS ROG STRIX X870-F GAMING WIFI (9 rule(s))` and `topology: 32 logical processors on 16 cores (from the OS)`. |
| `status` | `{"pawnio":"ok","pawnio_detail":null,"hwinfo":{"state":"ok","poll_age_s":0,"running":null,"was_ok":true,"reason":null}}` with HWiNFO sharing; with HWiNFO closed `"state":"off","running":false,"reason":"there is no HWiNFO shared memory ..."`. `pawnio` equals `hello.pawnio`. `real-check.ps1` compares the state with the presence of `cpu.vid` |
| `set_co` (any other name) | `{"ok":false,"error":"refused"}` |

## 4. Calibrating the sensor map

```powershell
# elevated
.\bin\cb-bridge.exe --dump-sensors > $env:TEMP\lhm-dump.jsonl 2> $env:TEMP\lhm-dump.log
```

Every raw LHM sensor with `mapped_to` (null = dropped). Windows PowerShell's `>` writes UTF-16; convert to UTF-8 before replaying it with `--map-dump` (SENSOR-MAP.md). The board profile is `bin\boards\*.json` (copied by `build.ps1`; the bridge matches it to the board model in the registry). Fill gaps with `bin\sensor-overrides.json` as described in `SENSOR-MAP.md`, then rerun
`real-check.ps1` (it reads the file next to the exe, or pass `-Overrides <file>`). Please attach the dump to your report: it is also what is
needed to turn the `L / G` evidence marks in SENSOR-MAP.md into verified ones.

## 5. Optional: PPT / TDC / EDC / Tctl-max (`--pm-limits`)

ZenStates-Core has no verified live source for the BIOS-set PPT/TDC/EDC on Zen 5 (`GetPboFusedLimits` returns the *fused defaults*, not the BIOS
values), so by default `pbo_read` returns those four fields as `null` and `boost_override_mhz` always as `null` (the SMU only reports the effective
max boost clock, not the BIOS override offset). `--pm-limits` reads the first floats of the PM table as a candidate (`[0]` PPT limit, `[2]` TDC limit,
`[4]` THM limit, `[8]` EDC limit; layout from Zen 3/4 tables, **unverified for Granite Ridge tables 0x620105 / 0x620205**), with range checks:

```powershell
Start-Process powershell -Verb RunAs -ArgumentList '-NoProfile','-NoExit','-ExecutionPolicy','Bypass','-File','<path>\tools\real-check.ps1','-PmLimits'
```

The script then compares with 225 / 195 / 220 / 95 (BIOS C9). Only if all four match should benchd launch the bridge with `--pm-limits`; if they do not,
leave the flag off and consider the numbers wrong rather than approximately right.

## 6. What needs elevation, and what the bridge touches

| Needs elevated / driver | What |
|---|---|
| Opening PawnIO and loading its modules | `new Cpu()` (ZenStates-Core): CPUID, SMN reads, SMU mailbox (RyzenSMU module), SPD/SMBus (SmbusPIIX4), LpcIO; LibreHardwareMonitorLib: AMDFamily17, RyzenSMU, LpcIO, SmbusPIIX4, EC modules |
| Global mutexes (names confirmed in both DLLs) | `Global\Access_PCI`, `Global\Access_ISABUS.HTP.Method`, `Global\Access_SMBUS.HTP.Method`, and LibreHardwareMonitorLib also `Global\Access_EC`. HWiNFO and other monitors use the same names, so they can run side by side |
| SMU reads issued by the bridge | `GetDldoPsmMargin` (per-core CO, 16 calls), `GetPBOScalar`, message 0x84 `GetCurveShaperMargin` (UNKNOWN_CMD here), PM table read only with `--pm-limits` |
| Library start-up (not our code) | ZenStates-Core's constructor reads topology, fuses, APOB, memory config and the PM table, and (per the library source, a commit close to the vendored 1.93.770) sends an SMU test message plus one RSMU refresh command. It is the same constructor call the PowerShell prototypes made. |
| LibreHardwareMonitorLib | `Computer.Open()` then `IHardware.Update()` per `sensors` call: CPU, GPU (NVAPI / ADL), memory (+ DIMM SPD temperatures over SMBus), motherboard (Super I/O, EC), storage (SMART / NVMe log pages) |

ZenStates-Core writes `zenstates-core.crash.log` next to the exe if its constructor fails; that file is the first thing to read after a failed start.

## 7. Wiring notes for benchd

- Spawn `cb-bridge.exe` with the same rights as benchd (LocalSystem is fine), working directory = its folder, no arguments in production
  (`--pm-limits` and `--overrides` only if the checks above justify them). Read stdout as JSON lines, treat stderr as a log.
- First command after spawn: `hello` (can take several seconds). Then `probe` once and cache it; then `sensors` at the subscription interval.
  How long one `sensors` call takes on real hardware has not been measured; start at 1 s and look at the answer time.
- The bridge exits 0 on `quit` or when stdin closes. Any other exit is a crash; the contract's "restart once, then BridgeDown" applies.
- `--fake --fixtures <repo>\fixtures\json` is available everywhere, including CI and Linux-less test boxes with a .NET Framework, for benchd tests.
