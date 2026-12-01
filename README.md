# Curve Bench

*A [Canopy Seed](https://canopyseeds.com) project.*

An open monitor and bench tool for AMD Ryzen Zen 4 and Zen 5 processors on Windows.

## What it does that other tools don't

HWiNFO, Ryzen Master, ZenTimings, CoreCycler and OCCT each cover part of tuning a Ryzen. Curve Bench puts the pieces together, and adds a few things we have not found in any of them:

- **Reads what your BIOS has saved, not only what the CPU is running.** Per-core Curve Optimizer, Curve Shaper and PBO limits come straight from the BIOS settings store and sit beside the live SMU values, so you can see at a glance whether the BIOS, Ryzen Master or another tool changed something.
- **Points at the next step per core.** The core probe runs every core alone under the same load and measures how far each core's voltage sits above the weakest core of its CCD. The Core headroom tile turns that into "2 steps", "1 step" or "hold" per core, compares each probe with the last one, and says when going deeper has stopped lowering the voltage.
- **Errors tied to a core, a test and a profile.** A WHEA machine-check is decoded to the core and cache that raised it, tagged with the kind of load it happened under, and stored in a local ledger with the tuning profile it happened on. You get a history of which settings failed where, not just an error count.
- **Knows what was running after a freeze.** Built-in tests and overnight soaks write each step to disk before they run it, so after a hard reboot the next start can say which core, cycle and step were running, and when Windows logged the crash.
- **Clock stretching shown directly.** The per-core tile switches between reported clock, effective clock and the gap between them, and only judges the gap on cores whose two threads are both busy.
- **One place for the whole loop:** monitor, read the settings, run a test (built-in or an approved external tool such as CoreCycler), catch the error, log it against the profile.
- **Open source** (GPL-3.0), read-only.

![Core headroom tile on real hardware data, a probe of a Ryzen 9 9950X (shown through the demo helper): per-core VID margin above each CCD's floor, a suggested Curve Optimizer step or hold for each core, and the detail of core 4](docs/screenshots/core-headroom.png)

## Features

- **Monitor:** live CPU, per-core, memory, GPU, drive and board sensors, with 10 minutes of history and graph panels.
- **BIOS readout:** the Curve Optimizer values, Curve Shaper and PBO limits your BIOS has saved, read from the BIOS settings store, next to the values the CPU is running right now. Differences are flagged.
- **Core probe and core headroom:** every core alone under a spin, heavy (AVX2/FMA) or low-clock load; per-core VID margin, suggested next step, and a compare with the previous probe.
- **Bench runner:** built-in per-core tests, overnight soaks (light, idle-transition, heavy with an approved external tool), plus recipes that run external tools such as CoreCycler or Cinebench R23 and read their results.
- **Error watch:** reads Windows event-log records (WHEA machine-check errors, unexpected shutdowns), ties them to the test that was running, and guesses the load band they happened in.
- **Connection lamps:** one lamp each for the helper, the sensor bridge, the PawnIO driver, HWiNFO, the event log, the BIOS read and the SMU, with a plain reason for anything that is not green.
- **GPU memory:** used, total and free VRAM per GPU, and which processes hold it.
- **Memory tab (Preview):** the memory tuning loop, one change per boot: live clocks, timings, DIMM voltages and temperatures from HWiNFO, the next boot's BIOS settings, a check that the boot matches the plan, a memory-test window with the DIMM temperature peak, and a verdict. So far tested only against demo data and a copy of a real ledger, not yet on real hardware.
- **Ledger tab (Preview):** every run, event and profile in one read-only list, with filters, a CPU and memory timeline, the WHEA errors during each run, and JSON export. So far tested only against demo data and a copy of a real ledger.

![Monitor page (demo helper; the Core headroom tile and its compare with the previous probe are real hardware data from a Ryzen 9 9950X): all seven connection lamps green, CPU, CCD, voltage and memory tiles, per-core clocks in the gap view, and the Core headroom tile](docs/screenshots/monitor.png)

**This preview is read-only.** It does not write to the SMU, the BIOS or any fan header. It shows what is set and what the CPU is doing; you still change settings in your BIOS (the Memory tab tells you what to set and records what you did in Curve Bench's own ledger). The one Windows setting it changes is the power plan's **maximum processor state**, and only while a core probe runs with the `low` load: it is capped for the run (50 % by default) and put back when the probe ends, stops or fails, and at the next start if the helper was killed.

![Tune page on real hardware (screenshot from 0.1.0; this page has not changed): per-core Curve Optimizer, Curve Shaper and PBO limits read from the BIOS, compared with the live values](docs/screenshots/tune.png)

![Events drawer (demo data): WHEA errors tagged with the load band they happened in, idle/low or heavy load, with one line of advice each and what the guess was made from](docs/screenshots/fault-bands.png)

![Connection lamps and the status panel (demo data): helper, sensor bridge, PawnIO, HWiNFO, event log, BIOS settings and SMU, all green, with the reason for each](docs/screenshots/status-lamps.png)

![GPU graphs panel (demo data): VRAM used, total and free, temperatures, power, clocks, fans, and the top GPU memory users](docs/screenshots/gpu-memory.png)

![Memory tab, Preview (demo data): live clocks, timings, DIMM voltages and temperatures, the kit card, and the next boot's BIOS settings with only the two changed rows highlighted](docs/screenshots/memory-tab.png)

![Ledger tab, Preview (demo data): the CPU and memory timeline, every run, event and profile newest first, and the detail of a failed probe whose live Curve Optimizer differed from its profile](docs/screenshots/ledger-tab.png)

## An agent to help (on the roadmap)

The **Approve / Auto / YOLO** switch in the header is where an AI agent plugs in. The hooks are already in the design: recipes record who approved them, and every step is logged to the ledger. The agent itself is not in this preview.

Curve Bench is complete without it. Everything works by hand, and people who know their way around Curve Optimizer will be fine on their own. The agent is for people who would rather not learn every setting: it proposes the next step, runs the test, reads the errors and explains what they mean.

- **Approve:** it asks before every step.
- **Auto:** it runs the steps inside a plan you approved, and asks for anything outside it.
- **YOLO:** it runs without asking. For people who know what they are risking.

Safety limits apply whatever the mode. When live tuning arrives, changes last only until the next reboot unless you commit them to the BIOS yourself.

## Status

Preview 0.2.0. No installer. Windows 11 only. What changed since 0.1.0 is in `CHANGELOG.md`.

Tested on one machine: Ryzen 9 9950X on an ASUS ROG STRIX X870-F GAMING WIFI, BIOS 1804 and 2604 mapped. Nothing else has been tried. Expect rough edges. Some 0.2 parts have only run against test fakes so far (the `low` probe's power-plan change, the soak keep-awake, freeze attribution after a real freeze); the changelog lists them. The **Memory** and **Ledger** tabs are Preview: they have run only against the demo helper, unit tests and a copy of a real ledger, not yet on real hardware.

## Run the portable preview

1. Install the PawnIO driver from <https://pawnio.eu> (needed to read the CPU and board sensors).
2. Unzip the preview anywhere.
3. Right-click `start-helper.cmd` and choose **Run as administrator**. Leave that window open. It is the helper that talks to the hardware.
4. Run `Curve Bench.exe` (a normal, non-administrator window).
5. To stop, close the app, then close the helper window.

Without PawnIO the app starts, but the helper cannot read the CPU, board or memory sensors; the PawnIO lamp turns red and says why.

**HWiNFO (optional).** On Zen 5, per-core VID and per-thread effective clocks come from HWiNFO's shared memory (HWiNFO > Settings > Shared Memory Support). Without it the Core headroom tile cannot rank cores. The free HWiNFO switches sharing off after 12 hours; the HWiNFO lamp shows the steps to switch it back on. Curve Bench never changes HWiNFO itself.

## Not working yet

- **Other boards and BIOS versions.** The BIOS readout needs a layout file for your exact board and BIOS version. Only the two above exist. On anything else the BIOS tab says the BIOS is not mapped yet. Sensors and the bench still work, but some board sensors (fans, VRM and chipset temperatures) may not be mapped on other boards. Want to add yours? `docs/ADAPT-YOUR-BOARD.md` is a step-by-step guide (written so an AI agent such as Claude Code or Codex can follow it with you), and `AGENTS.md` points agents to it. Share what you made through a [Board or BIOS support issue](https://github.com/tyoung515-svg/curve-bench/issues/new?template=board-support.md).
- **Fan control.** Fans are shown, not controlled.
- **Live tuning.** No writes to the SMU or the BIOS.
- **Installer and service.** There is an installer script, but it is not part of this preview.
- **Linux.** Only partly written, never run.

## Safety

- The built-in tests and soaks put load on the CPU. Do not run them on a system you have not already tested for stability, and do not leave the full-load tests running unattended. Overnight soaks are meant to run unattended; start them only on a profile that has passed shorter tests.
- A built-in run stops itself at 95 °C (Tctl) and stops if it loses the temperature sensor for 5 seconds. These are safety nets, not a reason to skip watching it. Stop a run yourself if anything looks wrong.
- If the machine freezes or reboots during a test or soak, the error watch uses the test's own log to say which core and step were running.
- Other bench tools (CoreCycler, Cinebench) are not included. Curve Bench only launches them if you point it at them and approve the recipe.
- No warranty (see the licence). You are responsible for your own hardware.

## Build from source

You need Rust (stable, MSVC toolchain), Node.js 22 or newer, and Windows 11 (the C# bridge is built with the .NET Framework compiler that ships with Windows, so there is no SDK or NuGet step).

```
cargo build --release -p benchd
npm --prefix app ci
npm --prefix app run tauri -- build --no-bundle
powershell -File bridge/build.ps1
```

`packaging/portable/make-portable.ps1` builds the portable zip (`dist/`). `packaging/stage.ps1` shows how the helper, the bridge and the BIOS layouts are laid out next to each other. `docs/CONTRACTS.md` describes how the app, the helper, the bridge and the readers talk to each other.

### Tests

```
cargo test -j 6 --workspace
npm --prefix app ci
npm --prefix app test
powershell -File bridge/build.ps1
powershell -File bridge/test.ps1
```

None of these need administrator rights or touch hardware. A few tests need data that is not in this repository (BIOS firmware dumps, old logs). They look for it through environment variables (`CB_FIXTURES`, `CB_LEDGER_EXPORT`, `CB_CATCH_LOGS`, `CB_CORECYCLER_LOGS`, `CB_R23_LOGS`) and skip when those are not set.

## BIOS layout files

`layouts/asus-ocmr-1804.json` and `layouts/asus-ocmr-2604.json` map setting names to their places in the BIOS settings store. They were generated by Curve Bench's own reader from the setup screens of ASUS BIOS 1804 and 2604 for the ROG STRIX X870-F GAMING WIFI. They hold setting names, option text and offsets only; no ASUS firmware or code is included. ASUS is not involved with this project.

## Licence

A [Canopy Seed](https://canopyseeds.com) project. GPL-3.0-or-later, see `LICENSE`. Third-party components and their licences are listed in `THIRD_PARTY.md`. PawnIO is a separate program with its own terms; see `packaging/PAWNIO.md`.
