# PawnIO modules shipped with Curve Bench

benchd's own Windows bridge (`crates/benchd/src/win_bridge.rs`) talks to the PawnIO driver through these module blobs. It looks for them in `<folder of benchd.exe>\pawnio\` (or `%CB_PAWNIO_MODULES%`). The portable zip puts this folder there.

| File | What benchd uses it for |
|---|---|
| `RyzenSMU.bin` | SMU mailbox reads: Curve Optimizer, PBO limits and scalar, the PM table (read-only commands only, see `docs/CONTRACTS.md`) |
| `AMDFamily17.bin` | SMN reads (Tctl, CCD temperatures, fuse map) and MSRs on AMD Zen |
| `SmbusPIIX4.bin` | DIMM temperature sensors over SMBus (AMD chipsets) |
| `LpcIO.bin` | Super I/O chip detection and reads |
| `IntelMSR.bin` | MSRs on Intel CPUs |

- **Upstream:** https://github.com/namazso/PawnIO.Modules, release `0.2.12` (2026-11-17), tag object `34be4e1f`, commit `40a95f0c812b09f78e05b2d5aa4614cbcef67b0a`.
- **Binaries:** copied unchanged from the signed release asset `release_0_2_12.zip` (SHA-256 `09698897ce19b92f1043a2e322cfcf0b1fe823e0b576971b178a65244fb0af9d`). Only the five modules above are taken; the other 24 in that release are not shipped.
- **Licence:** LGPL-2.1-or-later (file headers upstream). `COPYING` is the release's licence file.
- **Source:** `PawnIO.Modules-0.2.12-source.zip` is GitHub's source archive of tag `0.2.12`, shipped next to the binaries so the corresponding source travels with them (LGPL-2.1 section 4).
- **Hashes:** `SHA256SUMS`. `packaging/portable/make-portable.ps1` refuses to build if any file differs.

The PawnIO **driver** itself is not shipped: users install it from https://pawnio.eu (see `packaging/PAWNIO.md`).

To move to a newer module release: replace the five `.bin` files, `COPYING` and the source zip from the same tag, regenerate `SHA256SUMS`, update this file, and re-run the live checks (`benchd smu-probe`, `benchd pm-dump`, a `sensors.snapshot` against HWiNFO) before shipping.
