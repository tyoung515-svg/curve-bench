# Changelog

All versions are previews.

## 0.3.0-preview

Still read-only: nothing is written to the SMU, the BIOS or any fan header.

### No more extra programs on Windows
- **Built-in hardware bridge.** The helper now reads the hardware itself through the PawnIO driver. HWiNFO, LibreHardwareMonitor, ZenStates-Core and .NET are no longer needed. The only thing to install besides Curve Bench is PawnIO (<https://pawnio.eu>). The five PawnIO modules it uses ship in the `pawnio` folder, with their LGPL-2.1 licence and source.
- **What it reads:**
  - From the SMU: Curve Optimizer per core and the PBO scalar; the core map comes from the fuses, so CPUs with 6-core CCDs work.
  - From the PM table: FCLK, UCLK and MCLK, SoC and MISC voltages; on Ryzen 9000 (table 0x620205) also the package VID and per-core temperature, power and voltage.
  - Tctl and CCD temperatures, package power, and effective clock per core: the busier thread's, from APERF, as HWiNFO measures it.
  - DIMM temperatures (SPD5118 over SMBus).
  - Drive temperatures and lifetime read and write totals.
  - NVIDIA GPUs through NVML, Intel Arc GPUs through Level Zero.
  - The values were checked against HWiNFO on a Ryzen 9 9950X; they match to within about 1 °C, and the VID to within 5 mV.
- **Per-core VID without HWiNFO** on Ryzen 9000 with all cores enabled. A loaded core reads the package VID, the same number HWiNFO shows for every core. An idle core reads its own lower voltage. A spin core probe on the 9950X gave every core a VID from the SMU; on the cores that ran the same clock as an earlier probe with HWiNFO, the VID was within 5 mV.
- **Optional plug-in for fans and board sensors.** The old sensor bridge (`cb-bridge`, LibreHardwareMonitor and HWiNFO on .NET Framework 4.8) is now a plug-in: it only adds readings the built-in bridge does not have. On boards without a built-in profile these are fans, the pump, motherboard temperature and Vcore; with HWiNFO running it also adds memory timings and DIMM PMIC rails. It is in the `cb-bridge` folder; delete the folder to run without it. A slow plug-in never holds up the monitor.
- **Board support:**
  - Built-in Super I/O profile for the MSI B850M GAMING PLUS WIFI6E (NCT6687D-R): fans and board voltages without the plug-in.
  - A board guide in `docs/boards/`.
- **Intel CPUs (first support):** per-core and package temperatures, package and integrated-GPU power, and effective clocks. Tested on a Core Ultra 7 258V (Lunar Lake). Curve Optimizer and PBO stay AMD-only.

### Linux (first build, from source)
- No package yet: build from source (see the README). The systemd unit in `packaging/linux` has not been tested yet.
- benchd runs on Linux and reads:
  - Curve Optimizer and the PBO scalar through the `ryzen_smu` kernel module.
  - FCLK, UCLK and MCLK, SoC and MISC voltages from the PM table.
  - Effective clocks from APERF.
  - Fans, Vcore and motherboard temperature through `nct6775`.
  - NVIDIA GPUs through NVML.
- Events from the kernel journal:
  - machine checks (corrected and uncorrected);
  - EDAC memory errors;
  - boots that ended without a clean shutdown;
  - NVIDIA Xid driver faults (new event kind `gpu_xid`).
- Stress recipes for `stress-ng` (all cores, or one core at a time). External tools run as the desktop user, never as root.
- Tested on CachyOS with the 9950X and X870-F; CO and scalar match what the BIOS has set.

### LLM bench
- Measures how fast the PC runs a language model, so a CPU, memory or GPU tune can be judged on a real workload.
  - A built-in, pinned model (Qwen3.5-0.8B, downloaded only when asked), or a link to your own llama.cpp server.
  - Prefill and decode tok/s, time to first token, watts, J per token, effective memory bandwidth and its use of the peak.
  - Electricity cost per 1M tokens at your $/kWh.
- The "AI workload" card on the Bench page. Details in `docs/LLM-BENCH.md`.

### Fixes
- About one sensor snapshot in three lost the package power, effective clocks and usage when two snapshots were asked for back to back.
- In the combined mode, a timeout killed the plug-in while it was still starting. It restarted every few seconds and never added a reading.
- The Fan panel no longer says the board reports no fans while it lists them.
- The portable zip uses `/` in its file names, so it unpacks correctly outside Windows.

### Not yet tried on real hardware
- The Linux systemd service and any Linux package.

## 0.2.0-preview

Still read-only: nothing is written to the SMU, the BIOS or any fan header. The one Windows setting Curve Bench now changes is the power plan's maximum processor state, and only during a `low` core probe (see "Core probe loads").

### Status lamps and the HWiNFO guide
- Seven connection lamps in the title bar: helper, sensor bridge, PawnIO driver, HWiNFO shared memory, event log watch, BIOS settings (NVRAM) and SMU access. Click any lamp for a panel with each one's state, since when, and a plain-language reason; "Check again" re-checks everything now.
- Optional parts (HWiNFO) show grey when absent, never amber or red.
- The SMU lamp is green when the app can read what it needs: Curve Optimizer and PBO limits from the SMU, and the Curve Shaper from the SMU or, where the SMU cannot read it (SMU 98.82), from the BIOS settings.
- HWiNFO guide: when HWiNFO stops sharing (the free version switches shared memory off after 12 hours), the panel shows the three steps to switch it back on and a "Check again" button. Curve Bench never changes or restarts HWiNFO itself.
- New methods `status.get` / `status.subscribe`; new bridge read command `status`.

### Overnight soaks
- Three built-in soaks in a new Bench group: **light** (catch rounds on every core, then idle), **idle-transition** (short bursts then idle, crossing the low Curve Shaper bands) and **heavy** (an approved external recipe such as CoreCycler, again and again). Stop at a clock time or after N hours (at most 16).
- **Keep-awake:** the PC is kept from sleeping while a soak runs (the screen may still turn off). The request is released on every way out (end, stop, abort, an internal error in the run).
- **Power-plan note:** at the end, a soak says if the plan's sleep timeout means the PC may go to sleep right after the run.
- **Freeze attribution:** each step is written to disk before it runs. After a hard reboot, the next start closes the soak with the cycle, phase and second it was in, when the last line was written and when Windows logged the unclean shutdown.
- **Heartbeat** every 10 s with Tctl, each CCD temperature and each DIMM temperature, so a frozen soak's summary still has CCD and DIMM peaks (they can be below the true peak, since the heartbeat is every 10 s).
- A run summary per soak: hours, cycles, WHEA count per core, unclean shutdowns, peak temperatures.
- The heavy soak checks the recipe's approval before every iteration: the recipe can't be edited while a soak uses it, and re-approving different content ends the soak instead of launching it.

### GPU memory panel
- GPU tile and detail panel show VRAM used / total and free per GPU, with what "used" means (the driver's total minus free; it reads 0.35 to 0.65 GB above what applications hold).
- Top GPU memory users per process, from the Windows GPU counters (new read-only method `gpu.memory`). Shared memory counts under each process. Process names are shown on screen only.

### Monitor
- 10 minutes of sensor history and graph panels for CPU package, CCD temperatures, voltages, GPU and drives (1 / 5 / 10 min, crosshair readout, keyboard support).
- New sensors: per-core power, GPU core and memory clock, GPU core voltage, memory junction temperature, GPU fans, drive lifetime read/write totals, per-disk read/write rate and busy time.
- Device names on CPU, GPU and drive readings; an integrated GPU is hidden behind a "Show integrated GPU" toggle.
- **Measurement fix (Zen 5, SMT on):** LibreHardwareMonitor's per-core effective clock is the average of the core's two threads and its per-core VID is wrong on Zen 5. Clock stretching is now judged only when both threads of a core are busy, the bogus VID is never shown, and when HWiNFO shares its data the per-core VID and the busier thread's effective clock come from HWiNFO (HWiNFO stays optional).

### Core probe and core headroom
- New built-in test **Core probe**: every core alone under the same load on both of its threads, recording effective clock, VID, power and temperatures per core.
- **Probe loads:** `spin` (default), `heavy` (an AVX2/FMA vector loop with a scalar fallback; its per-core power draw has not been measured yet) and `low` (the spin with the power plan's maximum processor state capped, default 50 %, so the cores sit in a low frequency band). The `low` load writes a note to disk before it changes the plan, puts the original value back on every way out (end, stop, WHEA, temperature stop, sensor loss, a crash of the run), and repairs it at the next start if the helper itself died. Probes are only compared with probes of the same load.
- **Core headroom v2** (Monitor tile): each core's VID margin above its CCD's floor (the lowest VID, or the VID of a core with error history), in mV at the same clock. Margin of 30 mV or more suggests 2 CO steps, 10 mV or more 1 step, less is hold; a WHEA or failed test on a core always holds; clock stretching holds; without a per-core VID nothing is ranked. Each card shows the suggested CO and why, and the tile says it is an estimate, not proof of stability.
- **Idle offset:** the core detail shows CO plus the Curve Shaper's Min and Low rows, now and at the suggested CO.
- **Probe compare:** against the previous probe of the same load: change in CO, VID and power per core, mV of VID per CO step, "near the end of CO" when deeper steps stop lowering the voltage, and stretching appeared / cleared.
- **Fault bands:** each WHEA or crash is tagged idle/low, mid or heavy load from what the busiest core was doing around it, with one line of advice (raise the Shaper's low rows, or back off that core's CO). It is a heuristic and says so.

### Memory tab (Preview)
Preview: built and tested against the demo helper, unit tests and a copy of a real ledger, but **not yet run on real hardware**. It follows one method (one change per boot) and has been planned against one kit.
- **Live panel** from HWiNFO's shared memory: data rate, memory clock, UCLK (1:1 / 1:2), FCLK; tCL, tRCD, tRP, tRAS, tRC, tRFC and command rate; each stick's VDD / VDDQ / VPP, VSOC, CPU VDDIO and VDD_MISC with a tag from the voltage guard; DIMM temperatures (warn 50 °C, stop 60 °C), power per stick and the PMIC flags; DRAM read and write bandwidth. tREFI and the subtimings are not in HWiNFO: they show "from BIOS / enter by hand", never 0. Without HWiNFO the panel says why instead of showing zeros.
- **Kit card:** part, sticks, rank, die, rated profile and kit maximum voltage. Editing it adds a new ledger row; the old one stays.
- **Next boot:** the BIOS settings for the next step, with only the changed rows highlighted and every other row "leave as is", the reason for the step, its sources, and a caution line for rails above the advised value. A rail above its ceiling needs an explicit "Accept the risk" before that boot can be recorded. After a failure the sheet becomes the revert to the last good boot.
- **Record this boot:** compares the live readings with the plan (exact for clocks and timings, ±0.015 V for voltages) and flags differences; the boot can still be recorded, with the differences saved. "It didn't boot" records a failed POST.
- **Memory test window:** the steps for TestMem5 (anta777 Extreme, 3 cycles) with sources, the live DIMM temperature peak while the window is open, and a result form (pass/fail, errors, test number, minutes, cycles). Starting the window resets the min / avg / max statistics, the Monitor's too, and the UI says so. A "Run TestMem5" button appears only when an approved TestMem5 recipe exists; none ships, so this path is untested.
- **Verdict and test set:** the verdict on the current boot, what happens next (the next change, or revert and freeze), the memory ledger (boots newest first) and the full list of steps. The rules are ported, with their tests, from an earlier web version of Curve Bench; where the method gives no source for a step, the UI says so.

### Ledger tab (Preview)
Preview: read-only, tested against the demo helper and a copy of a real ledger, not yet against a live helper.
- Every run, event and profile benchd has written, newest first, 200 at a time; filters for kind, profile, domain (CPU / memory) and dates.
- A timeline with a CPU lane and a memory lane, the entry in effect now outlined. Planned and draft profiles are not on it.
- Run rows show their result, the WHEA errors inside the run's window, and a flag when the live Curve Optimizer differed from the profile.
- Row detail with the raw JSON; "Export N as JSON" and "Copy JSON" for the filtered rows. Whether the export's file download works inside the app window has not been checked; "Copy JSON" is the fallback.

### Ledger fixes
- A profile with status "planned" (like "draft") is no longer counted as in effect, in the helper and in the app. Memory boots are kept off the CPU profile timeline.
- Runs are tagged with the profile's name, not the ledger row id (a revision "C12-r2" now tags runs as "C12").
- Every run row records the live Curve Optimizer read at its start and compares it with the profile's CO (`match`, `differs` with the cores, or `unknown`). Ryzen Master's Apply resends its own per-core CO, so this catches a run that was not on the profile it claims.
- A failed, stopped or aborted probe keeps its per-core data; only passing probes are scored or compared.
- Probes record the order the cores ran in. The default order (on more than 8 cores the upper half first, so CCD1 first on a 9950X) is deliberate and now documented.
- An append-only correction row retags a run's profile (the ledger never rewrites a row); `cb-ledger retag <run> <profile> --reason ... --db <path>` writes one and refuses to run without an explicit `--db`.
- Memory data uses the existing run / event / profile rows (`data.domain: "memory"`): no schema change and no migration.

### Other changes
- Bench page: built-in tests grouped (quick tests, overnight soaks, a Memory group that stays empty until a memory-test recipe is added); the approval prompt sits at the top of the page.
- GPU tile: memory clock, with the effective GDDR rate on discrete NVIDIA cards (other makers: MHz only).
- DRAM read / write bandwidth sensors (`mem.bw.read`, `mem.bw.write`) from HWiNFO.
- `AGENTS.md` and `docs/ADAPT-YOUR-BOARD.md`: a step-by-step guide for an AI agent helping a user add a board profile and a BIOS layout for a board that is not supported yet, and a GitHub issue template for sharing them. The layout generator still knows only the ASUS variable and prompts; a `--var` flag and a per-vendor prompt table are not in this version.
- Safety text: 0.1.0 said not to leave tests running unattended. In 0.2 the overnight soaks are designed to run unattended (keep-awake, freeze attribution, heartbeat); the full-load built-in tests still should not be.

### Not yet tried on real hardware
These were built and tested against fakes only; first real use may find problems:
- the `low` probe's power-plan write and restore;
- the `heavy` probe kernel's power draw;
- the soak keep-awake request, the power-plan and last-input reads, and freeze attribution after a real freeze;
- `gpu.memory` adapter names under the Windows service (session 0);
- the bridge `status` command and the 12-hour HWiNFO behaviour on the free version;
- the Memory tab and the Ledger tab as a whole: the HWiNFO memory labels come from a real HWiNFO layout dump, but no live read was done; the PMIC flags have never been seen set; the per-run live CO snapshot was tested with fakes; the TestMem5 recipe path and the JSON export download are untested.

## 0.1.0-preview (2026-12-01)

First public preview, read-only.
- **Monitor:** live CPU, per-core, memory, GPU, drive and board sensors with min / avg / max.
- **BIOS readout:** Curve Optimizer, Curve Shaper and PBO limits read from the BIOS settings store and shown next to the live SMU values, with differences flagged. Layouts for ASUS ROG STRIX X870-F GAMING WIFI BIOS 1804 and 2604.
- **Bench runner:** built-in per-core tests (catch test, quick per-core screen, idle-transition test, voltage / clock map) with a crumb on disk before every step; recipes for external tools (CoreCycler, Cinebench R23) that must be approved before they run.
- **Error watch:** WHEA machine checks decoded to core and bank, unexpected shutdowns, all logged to a local ledger with the profile they happened on.
- Safety: a built-in run stops at 95 °C Tctl and when the temperature sensor is lost for 5 seconds.
- Portable zip; the helper runs elevated in its own window and needs the PawnIO driver.
