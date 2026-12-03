# Curve Bench 0.3.0-preview

Third public preview of Curve Bench, an open monitor and bench tool for AMD Ryzen Zen 4 and Zen 5. Still **read-only**: nothing is written to the SMU, the BIOS or any fan header.

## What's new

- **No more extra programs on Windows.** The helper now reads the hardware itself through the PawnIO driver: Curve Optimizer and PBO scalar from the SMU, Tctl and CCD temperatures, package power, effective clocks, FCLK / UCLK / MCLK and SoC / MISC from the PM table, DIMM and drive temperatures, NVIDIA and Intel Arc GPUs. HWiNFO, LibreHardwareMonitor, ZenStates-Core and .NET are no longer needed; PawnIO is the only other thing to install. Checked against HWiNFO on a Ryzen 9 9950X.
- **Per-core VID without HWiNFO** on Ryzen 9000 (all cores enabled), from the SMU's PM table.
- **Optional plug-in** (`cb-bridge` folder): fans, pump, motherboard temperature and Vcore on boards without a built-in sensor profile, and with HWiNFO running the Memory tab's timings and DIMM rails. It only fills what the helper does not read itself. Delete the folder to run without it.
- **More hardware:** a built-in Super I/O profile for the MSI B850M GAMING PLUS WIFI6E; first Intel CPU support (tested on a Core Ultra 7 258V); Ryzen 7000 with 6-core CCDs.
- **Linux, first build from source:** Curve Optimizer and PBO scalar through `ryzen_smu`, sensors from sysfs, machine checks and NVIDIA Xid faults from the kernel journal, `stress-ng` recipes. Tested on one CachyOS PC. No package yet.
- **LLM bench:** prefill and decode tok/s, watts, J per token and cost per 1M tokens, with a pinned built-in model or your own llama.cpp server.
- **Fixes:** incomplete sensor snapshots (about one in three lost package power and effective clocks), the Fan panel's "no fans" note, and the zip's file names.

The full list is in `CHANGELOG.md`.

## Not yet tried on real hardware

The Linux systemd service and any Linux package. (A spin core probe on the built-in bridge has been run: every core got its VID from the SMU, within 5 mV of an earlier HWiNFO probe on the cores that ran the same clock.)

## Known gaps

- Only the ASUS ROG STRIX X870-F GAMING WIFI (BIOS 1804 and 2604) has a BIOS layout. The layout generator knows only the ASUS variable.
- No fan control, no live tuning, no installer.

## Download

`curve-bench-0.3.0-preview-win64.zip` (portable, no installer)

SHA-256: `0c7e6ac1fcab048e6419666b2f75a979b0c28e686116ad078a2acfc3b87549e2`

1. Install the PawnIO driver from <https://pawnio.eu>.
2. Unzip anywhere.
3. Right-click `start-helper.cmd` and choose **Run as administrator**; leave that window open.
4. Run `Curve Bench.exe` (normal, not as administrator).

The `pawnio` folder holds the five PawnIO modules the helper loads (LGPL-2.1, unchanged from PawnIO.Modules 0.2.12, with their source). The PawnIO driver itself is a separate program and is not included.

Linux: build from source, see the README.

No warranty. The built-in tests and soaks load the CPU: run them only on a system you have already tested for stability, and watch the first runs.
