# PawnIO: licence, bundling, and what the installer does

Checked 2026-12-01: public GitHub pages and API, pawnio.eu, the winget manifests, and read-only looks at an existing PawnIO install. Nothing was downloaded to run, installed or changed. Not legal advice.

## What PawnIO is made of, and under which licence

| Part | Licence | Source |
|---|---|---|
| Driver (`PawnIO.sys`) | GPL-2.0-or-later **with a special exception**: it may be combined with LGPL libraries and with "independent modules that communicate with PawnIO solely through the device IO control interface". The exception does not cover programs that talk to PawnIO over the Pawn interface; modules loaded into PawnIO must be licence-compatible (LGPL-2.1 recommended). | https://github.com/namazso/PawnIO (README "License", `COPYING` is the GPLv2 text; GitHub reports `GPL-2.0`) |
| User-mode library `PawnIOLib` (`PawnIOLib.dll` + header) | LGPL-2.1-or-later (file headers in the repo) | https://github.com/namazso/PawnIO/tree/master/PawnIOLib |
| Modules (`AMDFamily17`, `LpcIO`, ...) | LGPL-2.1 (GitHub reports `LGPL-2.1`); signed builds are in the releases (latest 0.2.12, 2026-11-17, `release_0_2_12.zip`) | https://github.com/namazso/PawnIO.Modules |
| **Signed installer** `PawnIO_setup.exe` ("Official edition: identical to the open-source version, but digitally signed") | **Not stated.** The release repo says only "hosts PawnIO official releases" and has no licence file. The winget manifest calls it `License: Proprietary (Freeware)`, copyright 2025 namazso. pawnio.eu: "All rights reserved", "provided as is". | https://pawnio.eu , https://github.com/namazso/PawnIO.Setup , https://github.com/microsoft/winget-pkgs/tree/master/manifests/n/namazso/PawnIO |

The source being GPL does not by itself grant the right to redistribute the signed binary installer: the publisher's terms for that file are unclear. pawnio.eu also offers a separate "Licensed" edition by contacting the author (contact details are on pawnio.eu).

## Decision (default until confirmed)

1. **Do not bundle `PawnIO_setup.exe` in the Curve Bench installer.** Bundling needs the author's yes in writing. (The **modules** are a different matter: since 0.3 Curve Bench ships five of them, unchanged, LGPL-2.1, with their licence and source, in `pawnio\`; see `packaging/pawnio-modules/README.md`.)
2. The installer hook (`installer/nsis/hooks.nsh`) checks for PawnIO and, if it is missing, asks and then opens the official page `https://pawnio.eu` for the user. It never downloads, installs or uninstalls PawnIO, including on uninstall (it is shared with other programs on the PC, for example LibreHardwareMonitor and SMU Debug Tool, which the design notes say use it).
3. If PawnIO is missing at run time the bridge reports `"pawnio": "missing"` in `hello`; benchd logs it and the app should show "install PawnIO" instead of empty sensors (UI).

Options to take up once the licence question is answered:

- **A. Bundle and run silently:** `PawnIO_setup.exe -install -silent`, treat exit code `3010` (reboot required) as success.
- **B. winget:** `winget install --id namazso.PawnIO --silent --accept-package-agreements` (package exists for 2.0.1, 2.1.0, 2.2.0). Needs winget on the target PC and no bundling.
- **C. Fetch at install time** from `https://github.com/namazso/PawnIO.Setup/releases/latest/download/PawnIO_setup.exe` and verify a pinned SHA-256 before running. Pin one per tested version; do not accept "latest" unchecked.

## Facts for whoever wires option A, B or C

- Silent switches (from the winget installer manifest, not run by me): `-install -silent`; `InstallerSuccessCodes: 3010`; `ElevationRequirement: elevatesSelf`. 2.2.0 release notes: in silent mode `ERROR_SUCCESS_REBOOT_REQUIRED` is returned if a restart is needed; CLI exit codes are DOS errors (not NTSTATUS); upgrading from 2.1.0 needs no uninstall.
- Latest installer: 2.2.0, 2026-03-15, 3,410,960 bytes, SHA-256 `1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032` (winget manifest). **Cross-check done:** `C:\Program Files\PawnIO\uninstall.exe` on the reference machine hashes to exactly that value, has a valid Authenticode signature (subject `CN=namazso.eu, O=namazso`), and file version 2.2.0.0, so the installed PawnIO is the official 2.2.0 build.
- Detecting it: registry key `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO` (`DisplayVersion` 2.2.0.0, `InstallLocation` `C:\Program Files\PawnIO`); driver service `PawnIO` (`PawnIO.sys` in the DriverStore); files `PawnIOLib.dll`, `PawnIOLib.h`, `PawnIOUtil.exe`, `uninstall.exe`. Quiet uninstall string (not used by us): `"C:\Program Files\PawnIO\uninstall.exe" -uninstall -silent`.
- 2.2.0 added an option to expose the device to non-administrators ("not recommended"). The default stays administrators only, which fits the design: only benchd and the bridge (LocalSystem) open the device, the user-session app never does.
- The official edition is signed. The "Unrestricted edition" (unsigned, without signature checking, selectable in the installer per pawnio.eu) is not something Curve Bench should ever ship or recommend.

## Licence compatibility notes

Curve Bench is GPL-3.0-or-later. benchd links neither PawnIO nor PawnIOLib: it only spawns `cb-bridge.exe`, which (through ZenStates-Core, GPL-3.0, and LibreHardwareMonitorLib, MPL-2.0) reaches the driver. Those are separate programs talking over a device IO control interface, which the PawnIO exception explicitly allows. Open points: (1) the PawnIO modules (`.bin` files) the bridge's libraries load are embedded inside `LibreHardwareMonitorLib.dll` (AMDFamily17, LpcIO, RyzenSMU, SmbusPIIX4 and others) and `ZenStates-Core.dll` (AMDFamily17, LpcIO, RyzenSMU, SmbusPIIX4); they are PawnIO.Modules builds, LGPL-2.1 per that repository (see `THIRD_PARTY.md`); (2) whether a GPL-3.0 app loading the LGPL-2.1+ `PawnIOLib.dll` raises anything beyond the normal LGPL dynamic-linking terms (it should not).
