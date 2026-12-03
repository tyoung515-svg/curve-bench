# MSI B850M GAMING PLUS WIFI6E (MS-7E81) - board profile

Collected 2026-12-03 on the Windows 11 Pro install of the board's owner. Everything below was read from the running machine; nothing was written. Serial numbers, MAC addresses, UUIDs, product keys and user names are deliberately left out.

## Platform

| Item | Value |
|---|---|
| Board | Micro-Star International **B850M GAMING PLUS WIFI6E (MS-7E81)**, version 1.0 (`Win32_BaseBoard.Product` = `B850M GAMING PLUS WIFI6E (MS-7E81)`, the string the native profile keys on) |
| Form factor / chipset | Micro-ATX, AMD **B850** (Promontory 21 class: PCI 1022:43F4 upstream/downstream switch ports, 1022:43F6 SATA AHCI, 1022:43FC USB 3.1) |
| Socket | AM5 |
| BIOS | American Megatrends International, **1.A20**, dated **2025-06-24**, SMBIOS 3.7 |
| CPU | AMD Ryzen 5 7500F (Raphael, Zen 4), 6 cores / 12 threads, 32 MB L3, no iGPU |
| RAM | 2 x 16 GB DDR5 **A-DATA AX5U6000C3616G-DTLABWH** (rated DDR5-6000 CL36) in DIMMA2 and DIMMB2 (2 of 4 slots used, max 128 GB) |
| RAM speed | SMBIOS `Speed` 4800, `ConfiguredClockSpeed` **4800** at 1.10 V; PM table MCLK 2400 MHz = DDR5-4800. **EXPO is off**; the kit runs at the JEDEC default, not its rated 6000 |
| GPU | NVIDIA GeForce RTX 5070 (driver 32.0.16.1692) |
| Drives | KINGSTON SNV3S1000G (1 TB NVMe), WD Blue SN580 1TB (NVMe) |
| Network | Realtek PCIe 2.5GbE, Realtek RZ616 Wi-Fi 6E 160 MHz |
| OS | Windows 11 Pro, build 26300 |
| Services that also talk to the Super I/O / EC | MSI Center (`MSI.CentralServer`, `MSI_Case_Service`); both must be allowed to finish a transaction, so every Curve Bench read holds `Global\Access_ISABUS.HTP.Method` |

## Super I/O

Detected through PawnIO's `LpcIO` module (`benchd sio-probe`):

| | |
|---|---|
| Chip | Nuvoton **NCT6687D-R** (chip id `0xD5`, revision `0x92`); LibreHardwareMonitor 0.9.6 names it `Nuvoton NCT6687D-R` too (it applies the "-R" layout to MSI B840/B850/B860/X870/Z890 boards) |
| Config port | **slot 1: 0x4E/0x4F** (slot 0, 0x2E, reads 0xFF here), so the detection tries both |
| Hardware-monitor base | **0x0A20**; the sensors are not in classic Nuvoton bank registers but in the chip's EC space: page register `base+4`, index `base+5`, data `base+6` |
| Monitor config `EC 0x180` | `0x80` (bit 7, "monitor started", is set by the firmware / MSI Center; benchd never writes it and emits nothing if it were clear) |

### Every channel, live values

Raw channel list from `benchd sio-probe` (EC registers at LibreHardwareMonitor's addresses, the names are LHM's), idle desktop, 2026-12-03:

| Channel | EC register | Value | Used |
|---|---|---|---|
| +12V (x12) | 0x120 | 12.12 V | no id in the contract |
| +5V (x5) | 0x122 | 5.04 V | no id |
| VIN2 "CPU Northbridge/SoC" | 0x124 | 1.020 V | `cpu.vsoc`, only when the SMU PM table gave none |
| VIN3 "DIMM" (x2) | 0x126 | 1.124 V | no id (matches SMBIOS ConfiguredVoltage 1.10 V) |
| VIN4 "Vcore" | 0x128 | 1.12 .. 1.28 V (moves with load) | `cpu.vcore` ("Vcore (Super I/O)") |
| VIN5 "Chipset" | 0x12A | 0.334 V | no (not verified what rail) |
| VIN6 "CPU System Agent" | 0x12C | 0.658 V | no (not verified, `cpu.vddio` stays absent) |
| VIN7 (unnamed in LHM) | 0x12E | 1.542 V | no |
| +3.3V | 0x130 | 3.280 V | no id |
| VREF | 0x13A | 2.044 V | no |
| +1.8V | 0x13E | 1.840 V | no id |
| +3V Standby | 0x136 | 3.380 V | no id |
| AVSB | 0x138 | 3.380 V | no id |
| CMOS battery | 0x13C | 3.188 V | no id |
| Temp "CPU" | 0x100 | 45 .. 52 C | no (duplicates `cpu.tctl` from SMN) |
| Temp "System" | 0x102 | 42.0 C | `board.mb.temp` |
| Temp "VRM MOS" | 0x104 | 40.5 C | `board.vrm.temp` |
| Temp "Chipset" (PCH) | 0x106 | 45.5 C | `board.chipset.temp` |
| Temp "CPU Socket" / "PCIE_1" / "M2_1" | 0x108 / 0x10A / 0x10C | read 0 (not connected) | no |
| Fan "CPU Fan" | 0x140 | 750 .. 1000 rpm, duty 35 .. 54 % | `fan.cpu.rpm`, `fan.cpu.duty` |
| Fan "Pump Fan #1" | 0x142 | ~1085 rpm, duty 100 % | `fan.pump.rpm`, `fan.pump.duty` |
| Fan "Chipset Fan", "EZ-Connect Fan", "System Fan #1" .. "#6" | 0x144, 0x146, 0x15E, 0x15C, 0x15A, 0x158, 0x156, 0x154 | 0 rpm (no fan) | `fan.sys1` .. `fan.sys6` only after a header has been seen spinning |

PWM duty read-back registers: CPU 0x160, pump 0x161, chipset 0x162, EZ-Connect 0x163, System Fan #1 .. #6 = 0xE05 .. 0xE00. The unplugged headers report their BIOS default duty (60 % on #1 .. #3 and EZ-Connect), which is a setting, not a spinning fan.

### Fan headers populated

Two: **CPU fan** (~750-1000 rpm) and **pump fan** (~1085 rpm at 100 %, an AIO pump or a header hub). The six System Fan headers, the chipset-fan header and the EZ-Connect header read 0 rpm (nothing connected, or nothing that reports a tach). Labels are the names LibreHardwareMonitor gives MSI's headers; no other tool could be cross-checked (see below).

## Ground truth

HWiNFO could not be obtained: hwinfo.com answers every automated request (page and `/files/hwi_*.zip`) with HTTP 403, from this PC and from a Linux box. LibreHardwareMonitor 0.9.6 (official GitHub release zip, extracted to a folder, never installed) was used instead: its library was loaded from PowerShell and the motherboard group dumped. LHM and benchd were alternated back to back (same moment, +/- 2 s):

| id | benchd (native LpcIO) | LibreHardwareMonitor |
|---|---|---|
| fan.cpu.rpm | 761 / 753 | 746 / 753 |
| fan.cpu.duty | 36 / 35 % | 35 / 35 % |
| fan.pump.rpm | 1084 / 1084 | 1083 / 1084 |
| fan.pump.duty | 100 / 100 % | 100 / 100 % |
| cpu.vcore | 1.154 / 1.116 V | 1.142 / 1.168 V (a load-dependent rail, polled at different instants) |
| cpu.vsoc | 1.015 V (SMU PM table wins; Super I/O VIN2 reads 1.020 V) | 1.02 V |
| board.mb.temp | 42.0 / 42.0 C | 42.0 / 42.0 C |
| board.vrm.temp | 40.5 / 40.5 C | 40.5 / 40.5 C |
| board.chipset.temp | 45.5 / 45.5 C | 45.5 / 45.5 C |

Two independent checks of the voltage assignment: the SMU PM table's `cpu.vsoc` (SVI telemetry, 1.015 V) matches VIN2, and SMBIOS's DIMM configured voltage (1.10 V) matches VIN3 x 2 (1.12 V).

Note: LibreHardwareMonitor itself writes to the EC when it opens an NCT6687D (`0x180` bit 7 and `0x1BB..0x1BF`, "enable SIO voltage") and can set fan control. Curve Bench does none of that; it was run only as a reference reader.

## Native mapping in benchd (`crates/benchd/src/superio_core.rs`, `PROFILES`)

Keyed by `BaseBoardProduct` = `B850M GAMING PLUS WIFI6E (MS-7E81)`. Key names follow the existing profile (`cpu`, `pump`, `sys<n>`) and the cb-bridge generic rule.

| Contract id | Source | Notes |
|---|---|---|
| `fan.cpu.rpm`, `fan.cpu.duty` | EC 0x140 / 0x160 | always reported (0 rpm would be a stall) |
| `fan.pump.rpm`, `fan.pump.duty` | EC 0x142 / 0x161 | always reported |
| `fan.sys1..sys6.rpm`, `.duty` | EC 0x15E..0x154 / 0xE05..0xE00 | appear only after the header has read above 0 rpm |
| `cpu.vcore` | EC 0x128 | label "Vcore (Super I/O)": the board's view of Vcore, not SVI telemetry |
| `cpu.vsoc` | EC 0x124 | fallback only: skipped when the PM table already supplied `cpu.vsoc` (it does on this CPU) |
| `board.mb.temp`, `board.vrm.temp`, `board.chipset.temp` | EC 0x102 / 0x104 / 0x106 | |

Skipped on purpose: `cpu.vddio` / `cpu.vmisc` (VIN6 and VIN5 are not identified), the +12V / +5V / +3.3V / +1.8V / standby rails (no contract id), the CPU-socket / PCIe / M.2 temperatures (read 0, no id), the Chipset-fan and EZ-Connect headers (no contract key, no fan), EC "CPU" temperature (duplicates `cpu.tctl`). Absent or implausible inputs produce no reading, never 0 (a voltage must be inside a plausible range, a temperature must be 0 < t <= 125 C).

## Safety

The Super I/O path is read only. The only writes that exist (`superio_core::Lpc`) are: config-mode enter / exit (`0x87 0x87` / `0xAA` on the register port), the hardware-monitor logical-device select (register `0x07` <- `0x0B`), and the EC page (`base+4`, `0xFF` or `0x00..=0x0F`) / index (`base+5`) selects. The EC data register (`base+6`) can never be written; there is no fan-control, PWM, mode or voltage write. Unit tests assert the exact write sequences (`detection_enters_and_leaves_config_mode_and_finds_the_base`, `ec_read_uses_page_and_index_only`, `write_guard_allows_only_selects_and_enter_exit`).

Reproduce: `benchd sio-probe` (elevated, `CB_PAWNIO_MODULES` pointing at the signed PawnIO.Modules, needs `LpcIO.bin`).
