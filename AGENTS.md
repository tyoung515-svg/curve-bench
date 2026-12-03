# AGENTS.md

Instructions for AI coding agents (Claude Code, Codex and similar) working in this repository or helping someone use Curve Bench.

## What this is

Curve Bench is a read-only monitor and bench tool for AMD Ryzen Zen 4 / Zen 5 on Windows 11.

- `app/`: Tauri 2 desktop app (Rust core + React UI). Never touches hardware.
- `crates/benchd/`: the helper. Runs elevated, owns all hardware access, the hard limits, the ledger and the test runner.
- `bridge/`: `cb-bridge`, a C# .NET Framework console process benchd starts. Reads the SMU through ZenStates-Core and sensors through LibreHardwareMonitorLib. Read commands only.
- `crates/bios/`: `cb-bios`, reads the BIOS settings variable through a per-BIOS layout (`layouts/*.json`). Read only.
- `crates/bench/`, `crates/events/`, `crates/ledger/`, `crates/cb-types/`: test runner, Windows event watch, SQLite ledger, shared types.
- `docs/CONTRACTS.md`: the spec for every method, type and sensor id. A contract change goes into this file, `crates/cb-types` and `fixtures/` in the same commit.

## Helping a user whose board or BIOS is not supported

Follow **[docs/ADAPT-YOUR-BOARD.md](docs/ADAPT-YOUR-BOARD.md)** step by step. In short:

1. Identify the board, vendor and BIOS version; check `bridge/boards/` and `layouts/` for an existing profile and layout.
2. Board profile: map the board's generic Super I/O sensors to Curve Bench ids by comparing a sensor dump with HWiNFO.
3. BIOS layout: from the vendor's own BIOS file for that exact version (hash checked), extract the setup forms and generate `layouts/<family>-<version>.json`. The generator only knows the ASUS variable today; other vendors need a generator change first.
4. Verify read-only: the layout's read must match a photo of the BIOS screen and the live SMU Curve Optimizer. Until then the layout is unverified.
5. Share back through a GitHub issue, after showing the user exactly what will be posted.

Only the ASUS ROG STRIX X870-F GAMING WIFI (BIOS 1804 and 2604) is mapped. Everything about MSI, Gigabyte, ASRock and other ASUS boards is unknown until someone checks it. Say "unknown"; don't guess offsets, variable names, GUIDs or encodings.

## Helping someone bench their own LLM server

Follow **[docs/LLM-BENCH.md](docs/LLM-BENCH.md)**, section "For agents helping someone link their models". In short: find the server they already run (their `systemd --user` units, launchers or listening ports), health-check it, then `benchd llm-bench --url http://127.0.0.1:PORT`. Don't start, stop or edit their model services without asking. The built-in bench (`benchd llm-bench --download`) uses a pinned Qwen3.5-0.8B file and is the only score comparable across machines; a linked score compares only with itself.

## Hard rules

- **Never write NVRAM, the SMU or the BIOS**, and don't add code that can. No SMU write method exists, the bridge refuses any command that is not on its read list, and `cb-bios` has no write call. Fan control and live tuning are not in this version.
- **Never ask for or send an SPI flash dump, a full NVRAM dump, or any NVRAM variable** other than the one setup variable a layout names. They can hold serials, MAC addresses, the SMBIOS UUID, the Windows key and Secure Boot keys.
- **Never put serial numbers, user names, machine names, paths or email addresses** in issues, commits, logs, fixtures or screenshots.
- Elevated commands (the helper, `cb-bridge --dump-sensors`, `cb-bios read`) are run by the user, with an explanation first. Don't start Ryzen Master or change HWiNFO's settings for the user.
- Don't stop a running helper or a running test without asking: the user may be in the middle of a long soak.
- The `low` probe load is the one thing that changes a Windows setting (the power plan's maximum processor state, restored at the end and at the next start). Don't add other system changes.
- Hardware-derived files (BIOS images, IFR dumps, NVRAM dumps, LHM dumps from a user) stay out of the repository unless they are already scrubbed and needed as a test fixture. Tests that need them read `CB_FIXTURES` and skip when it is unset.

## Build and test

```
cargo build --release -p benchd
npm --prefix app ci
npm --prefix app run tauri -- build --no-bundle
powershell -File bridge/build.ps1

cargo test -j 6 --workspace
npm --prefix app test
powershell -File bridge/test.ps1
```

None of the tests need administrator rights or touch hardware. The app's demo data (`CB_FAKE=1`) and `app/scripts/mock-benchd.mjs` let you run and screenshot the UI without a helper.
