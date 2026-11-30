# Curve Bench

*A [Canopy Seed](https://canopyseeds.com) project.*

An open monitor and bench tool for AMD Ryzen Zen 4 and Zen 5 processors on Windows.

- **Monitor**: live CPU, per-core, memory, GPU, drive and board sensors, with a short history.
- **BIOS readout**: the Curve Optimizer values, Curve Shaper and PBO limits your BIOS has saved, read from the BIOS settings store, next to the values the CPU is running right now. Differences are flagged.
- **Bench runner**: built-in per-core tests, plus recipes that run external tools such as CoreCycler or Cinebench R23 and read their results.
- **Error watch**: reads Windows event-log records (WHEA machine-check errors, unexpected shutdowns) and ties them to the test that was running.

![Monitor: live sensors with min / avg / max, per-core clock vs effective clock, and a decoded WHEA error](docs/screenshots/monitor.png)

**This preview is read-only.** It does not write to the SMU, the BIOS or any fan header. It shows what is set and what the CPU is doing; you still change settings in your BIOS.

## What it does that other tools don't

HWiNFO, Ryzen Master, ZenTimings, CoreCycler and OCCT each cover part of tuning a Ryzen. Curve Bench puts the pieces together, and adds a few things we have not found in any of them:

- **Reads what your BIOS has saved, not only what the CPU is running.** Per-core Curve Optimizer, Curve Shaper and PBO limits come straight from the BIOS settings store and sit beside the live SMU values, so you can see at a glance whether the BIOS, Ryzen Master or another tool changed something.
- **Errors tied to a core, a test and a profile.** A WHEA machine-check is decoded to the core and cache that raised it, and stored in a local ledger with the tuning profile it happened on. You get a history of which settings failed where, not just an error count.
- **Knows which core was under test after a freeze.** Built-in tests write a flushed crumb before each step, so after a hard reboot the next boot can say which core and step were running.
- **Clock stretching shown directly.** The per-core tile switches between reported clock, effective clock and the gap between them, and only judges the gap on cores that are actually loaded.
- **One place for the whole loop:** monitor, read the settings, run a test (built-in or an approved external tool such as CoreCycler), catch the error, log it against the profile.
- **Open source** (GPL-3.0), read-only in this preview.

![Tune: per-core Curve Optimizer, Curve Shaper and PBO limits read from the BIOS, compared with live values](docs/screenshots/tune.png)

## An agent to help (on the roadmap)

The **Approve / Auto / YOLO** switch in the header is where an AI agent plugs in. The hooks are already in the design: recipes record who approved them, and every step is logged to the ledger. The agent itself is not in this preview.

Curve Bench is complete without it. Everything works by hand, and people who know their way around Curve Optimizer will be fine on their own. The agent is for people who would rather not learn every setting: it proposes the next step, runs the test, reads the errors and explains what they mean.

- **Approve:** it asks before every step.
- **Auto:** it runs the steps inside a plan you approved, and asks for anything outside it.
- **YOLO:** it runs without asking. For people who know what they are risking.

Safety limits apply whatever the mode. When live tuning arrives, changes last only until the next reboot unless you commit them to the BIOS yourself.

![Fan curves: fans are shown with their current speed; fan control is planned with a safety floor and handover to the BIOS](docs/screenshots/fan-curves.png)

## Status

Preview 0.1.0. No installer. Windows 11 only.

Tested on one machine: Ryzen 9 9950X on an ASUS ROG STRIX X870-F GAMING WIFI, BIOS 1804 and 2604 mapped. Nothing else has been tried. Expect rough edges.

## Run the portable preview

1. Install the PawnIO driver from <https://pawnio.eu> (needed to read the CPU and board sensors).
2. Unzip the preview anywhere.
3. Right-click `start-helper.cmd` and choose **Run as administrator**. Leave that window open. It is the helper that talks to the hardware.
4. Run `Curve Bench.exe` (a normal, non-administrator window).
5. To stop, close the app, then close the helper window.

Without PawnIO the app starts, but the helper cannot read the CPU, board or memory sensors, so most readings are missing. The app does not yet say why.

## Not working yet

- **Other boards and BIOS versions.** The BIOS readout needs a layout file for your exact board and BIOS version. Only the two above exist. On anything else the BIOS tab says the BIOS is not mapped yet. Sensors and the bench still work, but some board sensors (fans, VRM and chipset temperatures) may not be mapped on other boards.
- **Fan control.** Fans are shown, not controlled.
- **Live tuning.** No writes of any kind.
- **Installer and service.** There is an installer script, but it is not part of this preview.
- **Linux.** Only partly written, never run.

## Safety

- The built-in tests put full load on the CPU. Do not run them on a system you have not already tested for stability, and do not leave them running unattended.
- A built-in run stops itself at 95 °C (Tctl) and stops if it loses the temperature sensor for 5 seconds. These are safety nets, not a reason to skip watching it. Stop a run yourself if anything looks wrong.
- If the machine freezes or reboots during a test, the error watch uses the test's own log to say which core was under test.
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
