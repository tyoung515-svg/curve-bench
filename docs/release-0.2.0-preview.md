# Curve Bench 0.2.0-preview

Second public preview of Curve Bench, an open monitor and bench tool for AMD Ryzen Zen 4 and Zen 5 on Windows 11. Still **read-only**: nothing is written to the SMU, the BIOS or any fan header. Tested on one machine (Ryzen 9 9950X, ASUS ROG STRIX X870-F GAMING WIFI, BIOS 1804 and 2604).

## What's new

- **Core probe and Core headroom v2.** Every core alone under the same load (`spin`, `heavy` AVX2/FMA, or `low`), then each core's VID margin above its CCD's floor turned into "2 steps", "1 step" or "hold", a compare with the previous probe, and "near the end of CO" when deeper steps stop lowering the voltage.
- **Fault bands.** Each WHEA error or crash is tagged idle/low, mid or heavy load, with one line of advice. A heuristic, and it says so.
- **Overnight soaks** that are meant to run unattended: light, idle-transition and heavy (an approved external recipe), with keep-awake, a heartbeat with CCD and DIMM temperatures, and freeze attribution after a hard reboot.
- **Connection lamps** for the helper, sensor bridge, PawnIO, HWiNFO, event log, BIOS read and SMU, each with a plain reason, plus a guide to switch HWiNFO's shared memory back on.
- **GPU memory panel:** used / total / free VRAM per GPU and the top GPU memory users.
- **Monitor:** 10 minutes of history with graph panels, more sensors, and a measurement fix for per-core effective clock and VID on Zen 5 with SMT.
- **Memory tab (Preview)** and **Ledger tab (Preview).** Both have run only against the demo helper, unit tests and a copy of a real ledger, not yet on real hardware.
- **Ledger fixes:** planned profiles are no longer "in effect", runs are tagged by profile name, every run records the live Curve Optimizer at its start, failed probes keep their data, and runs can be retagged with an append-only correction.
- **Adapt it to your board:** `AGENTS.md` and `docs/ADAPT-YOUR-BOARD.md`, a step-by-step guide an AI agent (Claude Code, Codex and similar) can follow with you to map a new board's sensors and BIOS layout, and a **Board or BIOS support** issue template to share the result.

The full list is in `CHANGELOG.md`.

## The one Windows setting it changes

A core probe with the `low` load caps the power plan's **maximum processor state** (50 % by default) for the run, and puts it back when the probe ends, stops or fails, and at the next start if the helper was killed. Nothing else in Windows is changed.

## Not yet tried on real hardware

Built and tested against fakes only so far: the `low` probe's power-plan write and restore, the `heavy` kernel's power draw, the soak keep-awake and freeze attribution after a real freeze, GPU adapter names under the Windows service, the 12-hour HWiNFO behaviour, and the Memory and Ledger tabs as a whole.

## Known gaps

- Only the ASUS ROG STRIX X870-F GAMING WIFI (BIOS 1804 and 2604) has a BIOS layout and a board profile. The layout generator knows only the ASUS variable and prompts; a `--var` flag and a per-vendor prompt table are not in this version.
- No fan control, no live tuning, no installer, no Linux build.

## Download

`curve-bench-0.2.0-preview-win64.zip` (portable, no installer)

SHA-256: `93fb7e40a4fab62449cc3d61c71d7e698f366dffe6f6700c40da911b7fbc31e7`

1. Install the PawnIO driver from <https://pawnio.eu>.
2. Unzip anywhere.
3. Right-click `start-helper.cmd` and choose **Run as administrator**; leave that window open.
4. Run `Curve Bench.exe` (normal, not as administrator).

HWiNFO is optional; with its shared memory on, the Core headroom tile can rank cores (per-core VID on Zen 5 comes from HWiNFO).

No warranty. The built-in tests and soaks load the CPU: run them only on a system you have already tested for stability, and watch the first runs.
