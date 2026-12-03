# Third-party components

Curve Bench itself is GPL-3.0-or-later (`LICENSE`). This file lists everything that is not original to the project: what is vendored in the repository, what is embedded inside vendored binaries, what is pulled in at build time, and what is deliberately not included. Per-area detail is in `bridge/THIRD_PARTY.md`, `app/THIRD_PARTY.md`, `crates/benchd/THIRD_PARTY.md` and `packaging/PAWNIO.md`.

## 1. Vendored binaries (`bridge/lib/`)

The C# hardware bridge (`bridge/`, `cb-bridge.exe`) is built against these prebuilt .NET Framework libraries so that the build needs no NuGet and no network. They are copied unchanged from the upstream releases. `bridge/build.ps1` copies the DLLs and every `LICENSE*` file next to `cb-bridge.exe` (licence files go to `licenses\`).

| Component | Version | Licence | Licence file in this repo | Upstream source | SHA-256 of the vendored DLL |
|---|---|---|---|---|---|
| ZenStates-Core (`lib/zenstates/ZenStates-Core.dll`) | 1.93.770.0 (taken from SMU Debug Tool 1.44) | GPL-3.0 | `bridge/lib/zenstates/LICENSE` (plain GPL-3.0 text) | https://github.com/irusanov/ZenStates-Core (GitHub reports GPL-3.0) | `8c3d713312a3cff6d9dbab4323fe9457a3e083bb03c3a3bf3c02c3d39bcd0302` |
| LibreHardwareMonitorLib | 0.9.6 | MPL-2.0 | `bridge/lib/lhm/LICENSE-MPL-2.0.txt` | https://github.com/LibreHardwareMonitor/LibreHardwareMonitor, commit `3d331e3370efb858411f19511373eff65a218701` | `6ebc194316536ba61af5be24508ad9fcbb2ecc685e716c12e787c79530f66bf0` |
| DiskInfoToolkit | 1.1.2 | MPL-2.0 | `bridge/lib/lhm/LICENSE-MPL-2.0.txt` | https://github.com/Blacktempel/DiskInfoToolkit, commit `25319eae5781e75bcf141e844ceab2afe94d40ea` | `1acbf51b3c10c51c986cf43021680d34a2e38d9a5ba652bcfa9a1b5f7fc09800` |
| RAMSPDToolkit-NDD | 1.4.2 | MPL-2.0 | `bridge/lib/lhm/LICENSE-MPL-2.0.txt` | https://github.com/Blacktempel/RAMSPDToolkit, commit `3b47b960e0830fef344624ad5e389675d5f0a1ce` | `b6882354c7c8ec186617e421507743dbfae09c5c1fc24cef76a1d0c0c26651de` |
| BlackSharp.Core | 1.0.7 | MPL-2.0 | `bridge/lib/lhm/LICENSE-MPL-2.0.txt` | https://github.com/Blacktempel/BlackSharp, commit `c70b735c6cec123ee8a046ac4a0bc6c606f52cf0` | `cafb93afcc8d8a367e21f619673d05c06887d8964867fed1371f02ded1cd3e23` |
| HidSharp | 2.6.4 | Apache-2.0 | `bridge/lib/lhm/LICENSE-HidSharp-Apache-2.0.txt` (identical to the `LICENSE.txt` in the NuGet package) | https://www.nuget.org/packages/HidSharp (James F. Bellinger) | `d86690efde30ea9179f669320f39148853793b743a98b531afeaf30598e22f54` |
| System.Memory | 4.6.3 | MIT | `bridge/lib/lhm/LICENSE-dotnet-MIT.txt` | https://github.com/dotnet/maintenance-packages, commit `f62ca0009b038cab4725a720f386623a969d73ad` | `d5e8e4866f9cfa66f7765660f84b210198893e55335487afe5ebda342c0e913d` |
| System.Buffers | 4.6.1 | MIT | `bridge/lib/lhm/LICENSE-dotnet-MIT.txt` | https://github.com/dotnet/maintenance-packages, commit `6b84308c9ad012f53240d72c1d716d7e42546483` | `2d78d770c9cb997199154ae8c018b9f1d1efbc86729f7264dde6dbad2a12cac3` |
| System.Numerics.Vectors | 4.6.1 | MIT | `bridge/lib/lhm/LICENSE-dotnet-MIT.txt` | https://github.com/dotnet/maintenance-packages, commit `6b84308c9ad012f53240d72c1d716d7e42546483` | `20c2fa81b8c70d651099d762954f285fd4f942e63b2d7217c145dab8d4b2f4c9` |
| System.Runtime.CompilerServices.Unsafe | 6.1.2 | MIT | `bridge/lib/lhm/LICENSE-dotnet-MIT.txt` | https://github.com/dotnet/maintenance-packages, commit `f62ca0009b038cab4725a720f386623a969d73ad` | `08cbd7278b66f1e68425a82d4b97181a4130d93e3dd91831407aba7212ccdacf` |

How each licence was established: the MPL-2.0, MIT and Apache-2.0 entries come from the `license` element of each package's `.nuspec` (the NuGet package the DLL was taken from), cross-checked against the DLL's own version resource and the SHA-256 recorded when the file was vendored. ZenStates-Core has no licence statement inside the DLL (its resource says only "irusanov, Copyright (c) 2026"); GPL-3.0 comes from the upstream repository and from the `LICENSE` that shipped with the SMU Debug Tool copy.

Notes:

- `LICENSE-MPL-2.0.txt` is the MPL-2.0 text from the LibreHardwareMonitor repository. The three Blacktempel libraries are MPL-2.0 per their NuGet metadata and use the same standard text. The MPL files are used as binaries, unmodified; their source is at the repositories and commits above (MPL-2.0 section 3.2).
- Neither the licence text shipped here nor the NuGet metadata carries an "Incompatible With Secondary Licenses" notice (the upstream source files were not inspected one by one), so MPL-2.0 section 3.3 lets the libraries be combined with GPL code. The bridge binary (GPL code linked with GPL-3.0-only ZenStates-Core) is distributed under GPL-3.0.
- `LICENSE-dotnet-MIT.txt` is the .NET runtime `LICENSE.TXT` text ("Copyright (c) .NET Foundation and Contributors"); the four `System.*` packages are Microsoft MIT packages.

## 2. PawnIO modules

### 2a. Shipped for the built-in bridge (`packaging/pawnio-modules/`, `pawnio\` in the zip)

benchd's own Windows bridge loads five PawnIO modules from `pawnio\` next to `benchd.exe`: `AMDFamily17`, `IntelMSR`, `LpcIO`, `RyzenSMU` and `SmbusPIIX4`. They are copied unchanged from the signed release `release_0_2_12.zip` of https://github.com/namazso/PawnIO.Modules (tag `0.2.12`, commit `40a95f0c812b09f78e05b2d5aa4614cbcef67b0a`), LGPL-2.1-or-later. The release's `COPYING` and GitHub's source archive of the same tag (`PawnIO.Modules-0.2.12-source.zip`) ship next to them. SHA-256 of every file: `packaging/pawnio-modules/SHA256SUMS`; the build refuses files that do not match. benchd does not link them: it hands each blob to the PawnIO driver, which runs it.

### 2b. Embedded inside the vendored DLLs (optional plug-in)

`ZenStates-Core.dll` embeds the PawnIO modules AMDFamily17, LpcIO, RyzenSMU and SmbusPIIX4 as `.bin` resources. `LibreHardwareMonitorLib.dll` embeds AMDFamily0F, AMDFamily10, AMDFamily17, IntelMSR, IsaBridgeEC, LpcACPIEC, LpcCrOSEC, LpcIO, RyzenSMU, SmbusI801, SmbusNCT6793 and SmbusPIIX4. The names were read from each assembly's resource table.

These are PawnIO.Modules (https://github.com/namazso/PawnIO.Modules), LGPL-2.1-or-later according to the file headers there (GitHub reports `LGPL-2.1`). The licence text is `bridge/lib/lhm/LICENSE-LGPL-2.1-PawnIO-Modules.txt` (the repository's `COPYING`). The modules are not modified here and are not separately vendored; they travel inside the upstream DLLs. That the embedded binaries were built from the PawnIO.Modules sources is taken from the resource names and the upstream projects, not checked byte for byte.

## 3. Not vendored, but required at run time

- **PawnIO driver** (https://pawnio.eu): the driver itself is not included, not downloaded, not installed by this project. The driver source is GPL-2.0-or-later with an exception; the signed installer's redistribution terms are not stated, which is why it is not bundled. See `packaging/PAWNIO.md`.
- **WebView2 runtime**: provided by Windows 11; nothing is redistributed.
- **CoreCycler** and **Cinebench R23**: not included. A bench recipe can launch them if the user installs them and approves the recipe.

## 4. Fonts (`app/licenses/`)

| Font | Licence | Licence file | How it arrives |
|---|---|---|---|
| Inter (Inter Project Authors) | SIL OFL 1.1 | `app/licenses/Inter-OFL.txt` | npm package `@fontsource/inter`, bundled into the app by Vite at build time (latin subset). The font files are not stored in this repository. |
| JetBrains Mono (JetBrains Mono Project Authors) | SIL OFL 1.1 | `app/licenses/JetBrainsMono-OFL.txt` | npm package `@fontsource/jetbrains-mono`, same way. |

The app icon (`app/app-icon.svg` and the generated `app/src-tauri/icons/*`) is original to this project.

## 5. Dependencies fetched at build time (not vendored)

- **Rust**: 263 crates from crates.io in the Windows dependency graph (`Cargo.lock`). Licence expressions read from `cargo metadata`: MIT and Apache-2.0 (almost all), Unicode-3.0 (ICU data crates), Unlicense/MIT, Zlib, BSD-3-Clause, 0BSD/CC0 alternatives, and five MPL-2.0 crates (`cssparser`, `cssparser-macros`, `dtoa-short`, `option-ext`, `selectors`, pulled in by Tauri). No GPL-incompatible licence is in the graph. SQLite is compiled in through `rusqlite` (`libsqlite3-sys` bundled source, public domain). Details for `benchd` are in `crates/benchd/THIRD_PARTY.md`.
- **npm**: about 50 packages from `app/package-lock.json`: React, Tauri JS API/CLI, Vite, Vitest, TypeScript and their dependencies (MIT, Apache-2.0, ISC, BSD-3-Clause; the two OFL-1.1 font packages above; `lightningcss` is MPL-2.0 and is a build-time dev dependency only).

## 6. Data derived from third-party material

- `layouts/asus-ocmr-1804.json`, `layouts/asus-ocmr-2604.json`: BIOS setting layouts (setting names, option text, variable offsets) generated by this project's `cb-bios` tool from the UEFI setup forms of ASUS BIOS versions 1804 and 2604. The firmware itself and the intermediate extracts are not in this repository. Whether the setting names and option strings carried in these files need a licence from the BIOS vendor has not been established.
- `bridge/tests/data/lhm-dump-x870f-9950x.jsonl`: a sensor dump from one machine (hardware and sensor names, values).
- `crates/events/tests/data/*.xml`: Windows event-log records exported from one machine, with the computer name replaced by `TESTPC`.
- `crates/*/tests/data/catch-*.log`: breadcrumb logs from this project's own catch test.
