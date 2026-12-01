---
name: Board or BIOS support
about: Share a board profile and/or a BIOS layout for a motherboard or BIOS version Curve Bench does not support yet
title: "Board support: <vendor> <model>, BIOS <version>"
labels: board-support
---

<!--
How to make these files: docs/ADAPT-YOUR-BOARD.md (an AI agent such as Claude Code or Codex can follow it with you).

Before you post, read the whole issue and every attachment once more:
- NO serial numbers, user names, machine names, paths (look for C:\Users\...) or email addresses.
- NO variable dump (setup-var.bin), NO other NVRAM content, NO SPI/flash dump, NO full sensor dump.
- NO BIOS file. Link to the vendor's download page instead.
Anything you are not sure about: write "unknown". Please don't guess offsets, variable names, GUIDs or encodings.
-->

## Board and BIOS (step 1)

From the registry key `HKLM\HARDWARE\DESCRIPTION\System\BIOS`:

- BaseBoardManufacturer:
- BaseBoardProduct:
- BIOSVersion:
- CPU model:
- SMU version (Tune page or status panel, if known):

## The vendor's BIOS file (step 3a)

- Download page URL:
- File name:
- SHA-256:
- Matches the hash the vendor publishes? (yes / no / the vendor publishes none):

## BIOS layout (step 3d)

Attach `layouts/<family>-<version>.json`, or for a board the generator cannot handle yet, write the field list from step 3c here (variable name and GUID, and for each field: offset, size, options). Mark what you could not find as unknown.

## Board profile (step 2c)

Attach `bridge/boards/<vendor>-<model>.json`. If it helps, paste only the `SuperIO` lines of the sensor dump, not the whole dump.

## Verification (step 4)

Which features were compared with a photo of the BIOS screen and with the live SMU Curve Optimizer, and did they match?

- [ ] Per-core Curve Optimizer: matches the BIOS screen and the live SMU read on every core
- [ ] Curve Shaper: matches the BIOS screen, cell by cell
- [ ] PBO limits (PPT / TDC / EDC): match the typed values on the BIOS screen
- Anything that did not match, and what you found:

## Checked before posting

- [ ] I read the full text and every attachment, and nothing in it identifies me or my PC (serials, user names, machine names, paths, emails).
- [ ] No NVRAM, variable, SPI or full sensor dump and no BIOS file is attached.
