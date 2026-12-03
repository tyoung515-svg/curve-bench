# Adapting Curve Bench to a new board or BIOS

This guide is written for an AI agent (Claude Code, Codex or similar) helping a user whose motherboard or BIOS version Curve Bench does not support yet. Follow it step by step. Every step says what was done for the one supported board (ASUS ROG STRIX X870-F GAMING WIFI, BIOS 1804 and 2604), what is known only for ASUS, and what nobody has checked for other vendors yet.

The user can also read this. If you are the user: an agent following this guide only reads. It never changes your BIOS or your CPU settings.

## 0. Rules that hold for every step

**Never:**
- Write to NVRAM (UEFI variables), the SMU or the BIOS. Curve Bench has no write path for any of them (`crates/bios/src/source.rs` has no write call, and a test scans for one; the bridge refuses every command that is not on its read list). Don't add one, don't use another tool to do it, and don't suggest the user "just try" a value through a third-party tool.
- Ask for, accept or send an SPI flash dump, a full NVRAM dump or any NVRAM variable other than the one setup variable named in the layout. These can hold serial numbers, MAC addresses, the SMBIOS UUID, the Windows product key (MSDM table), Secure Boot keys and password hashes. If the user offers one, say no and explain why.
- Put serial numbers, user names, machine names, file paths or email addresses in anything that leaves the user's PC: issue text, file names, logs, screenshots.
- Invent an offset, a variable name, a GUID, an encoding or a tool behaviour. If you have not read it from the vendor's BIOS file or seen it on the user's machine, write "unknown".

**Always:**
- Use the vendor's public BIOS file to build a layout, not the user's flash chip.
- Run elevated commands only when this guide says so, say why before you do, and let the user start them.
- Keep the user's own files (variable dumps, sensor dumps) on their PC. Share only what step 5 lists.

## What "supported" means

Two separate pieces. A board can have one without the other.

| Piece | What it gives | File | Who reads it |
|---|---|---|---|
| **Board profile** | Names for the board's generically named sensors: which "Fan #2" is the CPU fan, which "Temperature #2" is the motherboard sensor, DIMM slot names | `bridge/boards/<vendor>-<model>.json` | `cb-bridge` (sensor bridge) |
| **BIOS layout** | Where Curve Optimizer, Curve Shaper and the PBO limits sit in the BIOS settings variable, for one exact BIOS version | `layouts/<family>-<version>.json` | `cb-bios`, inside `benchd` (the helper) |

Without a board profile, sensors still work, but board fans and temperatures may be missing or unlabelled. Without a layout, the Tune page says the BIOS is not mapped and shows only live (SMU) values.

Where they live in a portable install: board profiles in `cb-bridge\boards\`, layouts in `layouts\`, both next to `benchd.exe`. In the source tree: `bridge/boards/` (copied to `bridge/bin/boards/` by `bridge/build.ps1`) and `layouts/`.

## Known for ASUS, unknown for the rest

| Question | ASUS ROG STRIX X870-F (known) | MSI, Gigabyte, ASRock, other ASUS boards |
|---|---|---|
| BIOS file format | AMI Aptio capsule (`.CAP`) from the ASUS download page | unknown; check what the vendor ships |
| Setup module | DXE driver `899407D7-99FE-43D8-9A21-79EC328CAC21` (the ASUS setup) | unknown |
| Variable holding the OC settings | `VARSTORE_OCMR_SETTINGS_NAME`, GUID `A3A3B874-7636-4182-BA1E-F52C584494E3` (0x2813 bytes on 1804, 0x289E on 2604) | unknown; may be a different name, a different GUID, or split over several variables |
| Per-core CO encoding | a sign byte per core (one block) plus a 2-byte magnitude per core (another block), 0..60 | unknown |
| Curve Shaper | 15 cells x 3 one-byte fields: enable, sign, magnitude 0..100 | unknown; may not be exposed at all |
| PBO limits | 4-byte number field plus a UTF-16 typed-text twin; the text is what the user typed | unknown |
| Offsets between BIOS versions | move (2604 shifts everything from PPT on by one byte) | assume they move |
| Menu prompts the generator looks for | "Curve Optimizer", "Core N Curve Optimizer Sign/Magnitude", "Min Frequency - Low Temperature", "PPT Limit", ... | unknown; other vendors may word them differently |
| Super I/O | Nuvoton NCT6701D | unknown per board |

Other ASUS AM5 boards may use the same variable name and encodings, but nobody has checked. Treat every new board as unknown until step 4 passes.

## Step 1. Identify the board and BIOS, and check what exists

1. Read the board and BIOS version the same way the helper does (`crates/benchd/src/sysinfo.rs`: registry key `HKLM\HARDWARE\DESCRIPTION\System\BIOS`, SMBIOS data, no hardware access, no elevation). Select only these four values; the key holds other fields you don't need.

   ```powershell
   Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\BIOS' |
     Select-Object BaseBoardManufacturer, BaseBoardProduct, BIOSVersion, BIOSReleaseDate
   ```

   If Curve Bench is running, the same facts are in `system.info` (`board.vendor`, `board.model`, `board.bios_version`) and the status panel's **BIOS settings (NVRAM)** row says "no layout for this BIOS" when none matched. Also note the CPU (`system.info` `cpu.name`, `cores`, `ccds`) and the SMU version.

2. Check for a board profile: open each file in `bridge/boards/` and compare `match.models` with `BaseBoardProduct` (exact, case-insensitive) and `match.manufacturer` with `BaseBoardManufacturer` (contained in it).

3. Check for a layout. Layouts are chosen by vendor + board model + BIOS version, **exactly**; never the nearest version (`crates/bios/src/select.rs`). From a source checkout:

   ```powershell
   cargo build --release -p cb-bios
   .\target\release\cb-bios.exe layouts --layouts layouts
   .\target\release\cb-bios.exe select --layouts layouts --vendor "<BaseBoardManufacturer>" --board "<BaseBoardProduct>" --bios "<BIOSVersion>"
   ```

   `select` prints the layout id or `not mapped`.

4. If the user's BIOS is an older or newer version of a board that has a layout (for example an X870-F on a BIOS other than 1804 or 2604), you only need step 3 and 4 for the new version: same variable, same generator, new offsets. Do not copy offsets from a neighbouring version.

## Step 2. Board profile (sensor names)

The bridge reads sensors through LibreHardwareMonitorLib. On many boards LHM knows the Super I/O chip but not the board, so it reports generic names ("Fan #2", "Temperature #2"). The profile maps those to Curve Bench ids. Adding a board is adding a file; no code change (`bridge/SENSOR-MAP.md`, "Layers").

### 2a. Get a raw sensor dump (user runs it, elevated, read-only)

The bridge needs an elevated process and the PawnIO driver to read the Super I/O. Ask the user to close Curve Bench's helper window first (a precaution: two hardware readers at once were never tested), then run from an **elevated** PowerShell in the folder that holds `cb-bridge.exe`:

```powershell
.\cb-bridge.exe --dump-sensors > $env:TEMP\lhm-dump.jsonl 2> $env:TEMP\lhm-dump.log
# Windows PowerShell's > writes UTF-16; convert before replaying it
Get-Content $env:TEMP\lhm-dump.jsonl | Set-Content -Encoding utf8 $env:TEMP\lhm-dump-utf8.jsonl
```

Each line is one LHM sensor, like this line from the X870-F dump (`bridge/tests/data/lhm-dump-x870f-9950x.jsonl`):

```json
{"hw_kind":"SuperIO","hw_name":"Nuvoton NCT6701D","hw_id":"/lpc/nct6701d/0","name":"Fan #2","type":"Control","id":"/lpc/nct6701d/0/control/1","index":1,"value":41.17647171020508}
```

The dump holds hardware names (CPU, GPU, drive and memory models) but no serials. Still, only the `"hw_kind":"SuperIO"` lines are needed later; keep the rest on the user's PC.

### 2b. Match the generic names to real headers

This is how the X870-F profile was made (2026-12-01): one LHM dump compared **by value** with HWiNFO, which knows the board's header names.

- Open HWiNFO's sensor window at the same time as the dump (or right after it) and match fans by rpm and temperatures by value. Only map what matches unambiguously. On the X870-F, "Fan #5" and "Fan #6" both read about 800 rpm, so which one is "Chassis 4" stayed uncertain and the profile says so.
- To settle an ambiguous fan, ask the user to stop that one fan (unplug it with the PC off, or set it to 0 % in the BIOS) and dump again.
- A header that reads 0 rpm (nothing plugged in) is left out; the bridge's built-in rule reports an unlabelled header only after it has read above 0 rpm.
- If HWiNFO shows no VRM or chipset temperature from the Super I/O, leave `board.vrm.temp` / `board.chipset.temp` out. On the X870-F, HWiNFO's chipset temperature comes from "AMD Chipset (xHCI)", which LHM has no equivalent for, so it is absent.
- Voltages: don't map `cpu.vsoc`, `cpu.vmisc` or `cpu.vddio` from a by-value guess. The X870-F profile maps none of them on purpose; candidates are listed in `bridge/SENSOR-MAP.md`.
- `dimm_slots`: LHM numbers DIMMs by SPD bus position. On the X870-F, DIMM #1 and #3 are populated and the order `A1, A2, B1, B2` makes them A2 and B2 (not confirmed against HWiNFO). Check against the board manual and what HWiNFO shows.

### 2c. Write the profile

File format (from `bridge/src/BoardProfile.cs`; the example is `bridge/boards/asus-rog-strix-x870-f.json`):

```json
{
  "version": 1,
  "name": "ASUS ROG STRIX X870-F GAMING WIFI",
  "match": { "manufacturer": "ASUSTeK", "models": [ "ROG STRIX X870-F GAMING WIFI" ] },
  "dimm_slots": [ "A1", "A2", "B1", "B2" ],
  "notes": [ "free text: how each mapping was decided, and what is uncertain" ],
  "sensors": [
    { "hw_kind": "SuperIO", "hw_name": "Nuvoton NCT6701D", "type": "Fan",         "name": "Fan #2",         "id": "fan.cpu.rpm",   "label": "CPU fan" },
    { "hw_kind": "SuperIO", "hw_name": "Nuvoton NCT6701D", "type": "Control",     "name": "Fan #2",         "id": "fan.cpu.duty",  "label": "CPU fan duty" },
    { "hw_kind": "SuperIO", "hw_name": "Nuvoton NCT6701D", "type": "Temperature", "name": "Temperature #2", "id": "board.mb.temp", "label": "Motherboard" }
  ]
}
```

- `match.models`: exact `BaseBoardProduct` text (case-insensitive). `match.manufacturer`: a part of `BaseBoardManufacturer`.
- A rule needs `type` and `name`; `hw_kind` / `hw_name` narrow it. Or match one sensor by its LHM identifier: `{ "lhm_id": "/lpc/nct6701d/0/fan/1", "id": "fan.cpu.rpm", "label": "CPU fan" }`.
- `id` must be one of the sensor ids in `docs/CONTRACTS.md` ("Sensor id scheme") that need no unit conversion: `fan.<key>.rpm`, `fan.<key>.duty`, `board.mb.temp`, `board.vrm.temp`, `board.chipset.temp` and the CPU ids. Not `mem.ram.*`, `gpu.<i>.vram.*`, drive totals or `disk.*`. Anything else is skipped with a log line.
- Put every uncertain decision in `notes`.
- File name: `<vendor>-<model>.json`, lower case with hyphens.

### 2d. Check it offline, then live

No elevation needed for the offline check (from `bridge/` after `powershell -File build.ps1`):

```powershell
.\bin\cb-bridge.exe --map-dump $env:TEMP\lhm-dump-utf8.jsonl --boards boards `
  --board-vendor "<BaseBoardManufacturer>" --board-model "<BaseBoardProduct>" --topology pairs:<cores>
```

It prints every reading with the id it got. Then copy the file into `cb-bridge\boards\` (portable) or `bridge\boards\` (source, rebuilt into `bin\boards\`), restart the helper, and check the Monitor page's **Board and fans** tile. The bridge logs `board:` and `board profile:` at start-up.

## Step 3. BIOS layout

A layout is generated from the setup forms (IFR) of the exact BIOS version, never typed by hand (`crates/bios/src/layout.rs`). It holds prompts, option names and offsets only, no firmware code.

### 3a. Get the vendor's BIOS file and check it

1. Download the BIOS for the exact board and version from the vendor's own support page. Not a mirror, not a forum attachment, not a file the user dumped from their chip.
2. Hash it and compare with the hash the vendor publishes, if it publishes one:

   ```powershell
   Get-FileHash .\<bios-file> -Algorithm SHA256
   ```

   The ASUS capsules for 1804 and 2604 matched the hashes on the ASUS page. If the vendor publishes no hash, record the download URL and your hash in the issue and say that it could not be checked.
3. Unpack the vendor's archive if it is zipped. The ASUS zips held a `.CAP` file (an AMI Aptio capsule, 33 558 528 bytes).

### 3b. Extract the setup forms

Tools used for ASUS (both are open source):
- **UEFIExtract** (part of UEFITool, "NE alpha 76" was used) unpacks the image.
- **IFRExtractor-RS** 1.6.1 turns the setup module's HII packages into readable IFR text.

What was run for ASUS:

```powershell
# 1804: full dump; writes bios-1804.cap.report.txt, bios-1804.cap.guids.csv and bios-1804.cap.dump\
UEFIExtract.exe bios-1804.cap

# 2604: only the ASUS setup module, by its GUID, section bodies only
UEFIExtract.exe bios-2604.cap 899407D7-99FE-43D8-9A21-79EC328CAC21 -o x2604 -m body
#   -> x2604\body.bin, body_1.bin, body_2.bin; body_1 is the PE image (starts with "MZ")

# IFR text from the PE image (copied to .efi as in the ASUS work)
Copy-Item x2604\body_1.bin body_1.efi
ifrextractor.exe body_1.efi verbose
#   -> body_1.efi.0.0.en-US.uefi.ifr.txt
```

On a board where the setup module is not known:
- Read the UEFIExtract report (`<file>.report.txt`) and list the DXE drivers.
- On candidates, run `ifrextractor.exe <module> list` to see whether it has form packages, then `ifrextractor.exe <module> verbose`.
- Search the IFR text for `Curve Optimizer`, `Curve Shaper` and `PPT`. On ASUS 1804, four modules held forms; only `899407D7` held the Curve Optimizer questions.
- If no module has them, the board may not expose Curve Optimizer in its setup at all, or uses another mechanism. Stop and report that; don't guess.

### 3c. Find the variable and the fields

In the IFR text, each setting is a question that points into a variable store:

```
VarStore Guid: A3A3B874-7636-4182-BA1E-F52C584494E3, VarStoreId: 0x27, Size: 0x289E, Name: "VARSTORE_OCMR_SETTINGS_NAME"
OneOf Prompt: "Core 0 Curve Optimizer Sign", ... VarStoreId: 0x27, VarOffset: 0x6C0, Flags: 0x10, Size: 8, Min: 0x0, Max: 0x1, ...
Numeric Prompt: "PPT Limit", ... VarStoreId: 0x27, VarOffset: 0x470, Flags: 0x12, Size: 32, Min: 0x0, Max: 0xFFFF, ...
```

(2604, help text and raw bytes cut.) `Size` is in **bits**. Record for each field: form title, prompt, kind (OneOf / Numeric / CheckBox / String), VarStoreId, VarOffset, size, min, max and the option list.

What to find:
- the variable (name, GUID, size) that holds the Curve Optimizer questions;
- Curve Optimizer mode, all-core, per-core and per-CCD sign and magnitude;
- the Curve Shaper (on ASUS: 5 frequency tiers Min/Low/Med/High/Max x 3 temperature bands Low/Med/High, each an enable/sign/magnitude triplet; prompts `"<Tier> Frequency - <Temp> Temperature"`, plus `" Sign"` and `" Magnitude"`);
- the PBO limits: PPT, TDC, EDC, SoC TDC/EDC, the scalar, boost clock override, thermal limits.

Things that tripped the ASUS work, worth checking on any vendor:
- **Two copies of a value.** ASUS stores many settings twice: a number field and a UTF-16 text field with what the user typed (140 text fields on 1804). On the reference board PPT read 226 in the number field while the user had typed 225. Curve Bench reads PBO limits from the text twin and does not trust the number (`crates/bios/src/decode.rs`, `limit`).
- **Several variants of one question.** The IFR can hold the same prompt more than once under `SuppressIf` conditions (per CPU type), with different option lists. "Thermal Limit" decoded as "Level 2 (80 C)" while Ryzen Master showed 95 C. Treat option labels as unverified until checked. The generator refuses a prompt that points to two different offsets ("ambiguous") instead of picking one.
- **More slots than cores.** The ASUS IFR lists 64 per-core CO slots; the decoder uses the core count from `system.info`.
- **Offsets move between versions.** 1804 to 2604: Shaper 0x78A to 0x78B, PPT number 0x46F to 0x470, everything from PPT on one byte later. One layout per exact BIOS version.

As an offline cross-check you can also decode a saved variable against the IFR with the older script from the ASUS work (ASUS variable name hard-coded; read-only; not part of the repo):
`python -I bios-decode.py <ifr.txt> <variable.bin> [regex]` prints `form  offset  prompt = value [option text]` for every question in that variable.

### 3d. Generate the layout

**ASUS boards (variable `VARSTORE_OCMR_SETTINGS_NAME`):** the generator works as is. It takes either the IFR text or the raw `.efi` module:

```powershell
.\target\release\cb-bios.exe gen-layout body_1.efi.0.0.en-US.uefi.ifr.txt `
  --bios-version "<BIOSVersion exactly as the registry shows it>" `
  --board "<BaseBoardProduct>" `
  --out layouts\asus-ocmr-<version>.json
```

`--vendor` defaults to `ASUSTeK COMPUTER INC.`. It prints `co=true shaper=true pbo=true` and any warnings (a missing prompt, an ambiguous prompt, an offset past the end of the variable). A clean generation has no warnings. The new file has `"verified": {"features": [], "settings": []}` until step 4.

Layout format (see `layouts/asus-ocmr-2604.json`): `schema`, `id` (`<family>/<version>`), `vendor`, `boards`, `bios_version`, `source` (generator and IFRExtractor header with the module's SHA-256), `var` (name, GUID, id, size), `co` (`mode`, `all_core`, `cores[]`, `ccds[]`, each `sign` + `magnitude` field), `shaper.cells[]` (`tier`, `temp`, `enable`, `sign`, `magnitude`), `pbo` (`mode`, `ppt`, `tdc`, `edc`, `soc_tdc`, `soc_edc`, `scalar_mode`, `scalar`, `boost_override_mode`, `boost_plus_mhz`, `boost_minus_mhz`, `thermal_mode`, `thermal_c`, `thermal_level`), `verified`, `warnings`, `form_paths` and `questions[]` (every named question in the variable). A field is `{qid, prompt, offset, bytes, min, max, options?, text?}`; `text` is the typed-text twin `{offset, max_chars}`.

**Other vendors: the generator needs code first.** Today it is ASUS-specific in three places, and a layout for another vendor cannot be generated without changing them:
- the variable name is fixed to `VARSTORE_OCMR_SETTINGS_NAME` (`GenOptions::asus`, `layout::OCMR_VAR`; the CLI has no flag for it, and the `.efi` path uses it too);
- the form titles (`"Curve Optimizer"`, `"Curve Shaper"`, `"Precision Boost Overdrive"`) and prompts are ASUS wording (`crates/bios/src/layout.rs`, `generate`);
- the decoder expects CO as a sign option ("pos"/"neg" in the option text) plus a magnitude, and the Shaper as exactly 15 enable/sign/magnitude cells (`crates/bios/src/decode.rs`).

So for MSI, Gigabyte, ASRock or anything else:
1. Do steps 3a-3c and write down what the IFR really says: variable, GUID, every field with offset, size and options. Mark anything you could not find as unknown.
2. If the fields fit the existing schema (sign + magnitude CO, the same PBO set), propose a small generator change: a vendor table of form titles and prompts plus a `--var` option, keeping the layout schema (neither exists yet, as of 0.3.0-preview; this is a known gap). Name the family `<vendor>-<variable short name>` and the file `layouts/<family>-<version>.json`, and set `vendor` to the exact `BaseBoardManufacturer` text (layout matching compares vendor names letters-and-digits only, except that anything containing "asus" counts as ASUS).
3. If they don't fit (a single signed CO number, a Shaper with another shape, CO spread over several variables), stop at a written description in the issue. A schema change goes through `docs/CONTRACTS.md` first; don't bend the data to fit.
4. Never hand-edit offsets into a JSON file.

## Step 4. Verify, read-only

A new layout is **unverified** until three readings of the same settings agree:

1. **The layout's read of the user's variable.** Read only the one variable the layout names (user runs it, elevated; read-only; the dump stays on their PC):

   ```powershell
   .\target\release\cb-bios.exe read layouts\<new-layout>.json --out $env:TEMP\setup-var.bin
   .\target\release\cb-bios.exe decode layouts\<new-layout>.json $env:TEMP\setup-var.bin --cores <cores> --no-settings
   ```

   Or put the layout into `layouts\` next to `benchd.exe`, restart the helper and open the Tune page. (benchd's `--nvram-file <file>` option reads the BIOS settings from a saved dump instead of firmware.)
2. **A photo of the user's BIOS screen** for the same boot: the per-core Curve Optimizer page, the Curve Shaper page and the PBO limits. Ask the user to photograph them (or read them out). The photo must not show a serial number or other personal data; the setup pages normally don't, but check before it is attached anywhere.
3. **The live SMU Curve Optimizer** for that boot: the Tune page's live column (`tune.live`). Ryzen Master's Apply changes the live CO without changing the BIOS, so make sure nothing applied a live change since boot.

What counts as a match:
- per-core CO: the decoded values equal the BIOS screen and the live SMU read, every core (on the reference 1804 board they matched exactly);
- Curve Shaper: equals the BIOS screen, cell by cell (the SMU cannot read it on SMU 98.82, so the screen is the only check there);
- PBO limits: equal the typed values on the BIOS screen;
- any setting with option labels (thermal limit, modes): equals the screen.

A mismatch means the layout is wrong for that field. Don't adjust a value until it matches; find the cause in the IFR (wrong variant, wrong field, text twin vs number).

When they match, regenerate with the checked parts marked (this is how 1804 was marked):

```powershell
.\target\release\cb-bios.exe gen-layout <ifr.txt> --bios-version <v> --board "<model>" `
  --verify co --verify shaper `
  --verify-setting "Precision Boost Overdrive|PPT Limit" --verify-setting "Precision Boost Overdrive|TDC Limit" --verify-setting "Precision Boost Overdrive|EDC Limit" `
  --verify-note "co and shaper checked against the live SMU read and a BIOS photo on <date>" `
  --out layouts\<new-layout>.json
```

Only mark what was really compared. The Tune page tags every other BIOS setting `unverified` (decoded, not yet checked against a screen for this BIOS version). Of the two shipped layouts, 1804 has CO, Shaper and PPT/TDC/EDC verified; 2604 has nothing marked verified yet.

## Step 5. Share it back

Curve Bench has no "Share your BIOS" button yet (it is on the backlog). For now: a GitHub issue on <https://github.com/tyoung515-svg/curve-bench/issues>, using the **Board or BIOS support** template (`.github/ISSUE_TEMPLATE/board-support.md`), which has one section for each item below.

What goes in the issue:
- board vendor, model and BIOS version (the three registry values from step 1), the CPU model, and the SMU version if known;
- the BIOS file's download URL, file name and SHA-256, and whether it matched the vendor's published hash;
- the layout JSON (step 3d), or for a non-ASUS board the written field list from 3c;
- the board profile JSON (step 2c) and, if useful, only the `SuperIO` lines of the sensor dump;
- the verification result (step 4): which features matched and how, and anything that did not.

What never goes in it:
- the variable dump (`setup-var.bin`) or any other NVRAM content, SPI dumps, full sensor dumps;
- serial numbers, user names, machine names, paths (check every pasted line for `C:\Users\...`), email addresses;
- the vendor's BIOS file itself (link to it instead).

Before posting:
1. Put the full issue text and every attachment in one place and show it to the user, file by file.
2. Point out anything that could identify them, and remove it.
3. Ask the user to post it themselves, or to say yes before you run anything that posts it (for example `gh issue create --repo tyoung515-svg/curve-bench --title "..." --body-file <file>`).

On the project side, a received layout goes into `layouts/` marked unverified and becomes verified after a read-back on that board matches the user's BIOS screen.

## Where the ASUS facts come from

- `layouts/asus-ocmr-1804.json`, `layouts/asus-ocmr-2604.json`: the generated layouts.
- `bridge/boards/asus-rog-strix-x870-f.json` and `bridge/SENSOR-MAP.md`: the board profile and how each mapping was decided.
- `crates/bios/` (`layout.rs`, `decode.rs`, `select.rs`, `source.rs`, `main.rs`): generator, decoder, layout choice, read-only variable sources, the `cb-bios` CLI.
- `docs/CONTRACTS.md`: `system.info` and `caps` (`nvram_read`, `ifr_layout`), `tune.bios` (`BiosTune`) and `tune.live`, the status lamps for BIOS and SMU, the hard limits (no SMU or NVRAM writes).
- The original ASUS investigation (UEFIExtract and IFRExtractor runs on the 1804 and 2604 capsules, a PowerShell NVRAM reader and the Python decoder) was done outside this repository; its results are what the layouts and this guide record.
