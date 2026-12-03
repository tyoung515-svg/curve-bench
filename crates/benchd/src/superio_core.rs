//! OS-neutral Super I/O knowledge for the Windows PawnIO `LpcIO` path (`win_lpcio`): chip identification, the NCT6687D-R
//! embedded-controller register map, the pure decoders, the per-board profiles and the write guard. READ ONLY.
//!
//! Register map and decoders are ported from the READ side of LibreHardwareMonitor's `Nct677X.cs` (NCT6687D/-R sections)
//! and `SuperIOHardware.cs` (MSI AM5 board config); the write side (fan control, the `0x180`/`0x1BB..0x1BF` init writes)
//! is deliberately NOT ported.
//!
//! The write guard (`Lpc`) is the only way anything reaches the driver's out-ports. What it lets through, and nothing else:
//!   * config mode enter (`0x87, 0x87` to the register port) and exit (`0xAA`), which the LpcIO module needs for ID reads;
//!   * the logical-device select (`reg 0x07 <- 0x0B`, the hardware-monitor device), an index select;
//!   * the EC page register (`base+4`, value `0xFF` or a page `0x00..=0x0F`) and EC index register (`base+5`): these only
//!     choose which EC byte the next read returns. The EC DATA register (`base+6`) can never be written.
//! There is no function that sets a fan duty, a fan mode, a voltage or any other register.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

// ---- the guard --------------------------------------------------------------------------------------------------------

/// Super I/O config-mode register ports: slot 0 = 0x2E/0x2F, slot 1 = 0x4E/0x4F (the LpcIO module's two slots; MSI's NCT6687D-R
/// answers on slot 1 on the owner's board, LibreHardwareMonitor tries both).
pub const SLOT_PORTS: [u16; 2] = [0x2E, 0x4E];
pub const CONFIG_ENTER_KEY: u8 = 0x87;
pub const CONFIG_EXIT_KEY: u8 = 0xAA;
pub const REG_LDN_SELECT: u8 = 0x07;
pub const REG_CHIP_ID: u8 = 0x20;
pub const REG_CHIP_REV: u8 = 0x21;
pub const REG_BASE_ADDR: u8 = 0x60;
/// Nuvoton hardware-monitor logical device.
pub const LDN_HWM: u8 = 0x0B;
/// EC space port offsets from the hardware-monitor base address.
pub const EC_PAGE_OFFSET: u16 = 4;
pub const EC_INDEX_OFFSET: u16 = 5;
pub const EC_DATA_OFFSET: u16 = 6;
pub const EC_PAGE_IDLE: u8 = 0xFF;

/// May `val` be written to I/O `port` while the EC base is `ec_base`? (Out-port writes through `ioctl_pio_outb`.)
pub fn pio_write_allowed(ec_base: u16, port: u16, val: u8) -> bool {
    if ec_base == 0 {
        return false;
    }
    (port == ec_base + EC_PAGE_OFFSET && (val == EC_PAGE_IDLE || val <= 0x0F)) || port == ec_base + EC_INDEX_OFFSET
}

/// May this Super I/O register write (`ioctl_superio_outb`) go through? Only the logical-device select of the hwmon device.
pub fn sio_write_allowed(reg: u8, val: u8) -> bool {
    reg == REG_LDN_SELECT && val == LDN_HWM
}

/// May this byte go to the config register port? Enter key, exit key; index selects are done by the module's read ioctls.
pub fn reg_port_write_allowed(val: u8) -> bool {
    val == CONFIG_ENTER_KEY || val == CONFIG_EXIT_KEY
}

/// The raw driver surface (implemented over PawnIO's LpcIO module on Windows, by a fake in tests). Everything here is
/// wrapped by `Lpc`, which applies the guard; nothing else may call it.
pub trait RawLpc {
    fn outb(&mut self, port: u16, val: u8) -> Result<(), String>;
    fn inb(&mut self, port: u16) -> Result<u8, String>;
    /// `ioctl_superio_inb`: the module selects the register and reads the data port itself.
    fn sio_inb(&mut self, reg: u8) -> Result<u8, String>;
    /// `ioctl_superio_outb`. Only reachable through `Lpc::select_ldn`.
    fn sio_outb(&mut self, reg: u8, val: u8) -> Result<(), String>;
    fn find_bars(&mut self) -> Result<(), String>;
    /// `ioctl_select_slot`: which register port (0x2E or 0x4E) the module's Super I/O ioctls use. Resets its BAR list.
    fn select_slot(&mut self, slot: usize) -> Result<(), String>;
}

/// Guarded bus. Holds the register port of the selected slot and the EC base once known.
pub struct Lpc<B: RawLpc> {
    raw: B,
    reg_port: u16,
    ec_base: u16,
}

impl<B: RawLpc> Lpc<B> {
    pub fn new(raw: B) -> Self {
        Lpc { raw, reg_port: SLOT_PORTS[0], ec_base: 0 }
    }

    pub fn select_slot(&mut self, slot: usize) -> Result<(), String> {
        let port = *SLOT_PORTS.get(slot).ok_or("no such Super I/O slot")?;
        self.raw.select_slot(slot)?;
        self.reg_port = port;
        Ok(())
    }

    pub fn reg_port(&self) -> u16 {
        self.reg_port
    }

    pub fn config_enter(&mut self) -> Result<(), String> {
        debug_assert!(reg_port_write_allowed(CONFIG_ENTER_KEY));
        self.raw.outb(self.reg_port, CONFIG_ENTER_KEY)?;
        self.raw.outb(self.reg_port, CONFIG_ENTER_KEY)
    }

    pub fn config_exit(&mut self) -> Result<(), String> {
        debug_assert!(reg_port_write_allowed(CONFIG_EXIT_KEY));
        self.raw.outb(self.reg_port, CONFIG_EXIT_KEY)
    }

    pub fn sio_read(&mut self, reg: u8) -> Result<u8, String> {
        self.raw.sio_inb(reg)
    }

    pub fn sio_read_word(&mut self, reg: u8) -> Result<u16, String> {
        Ok(((self.sio_read(reg)? as u16) << 8) | self.sio_read(reg.wrapping_add(1))? as u16)
    }

    pub fn find_bars(&mut self) -> Result<(), String> {
        self.raw.find_bars()
    }

    /// Select the hardware-monitor logical device (an index select, the only Super I/O register write there is).
    pub fn select_hwm(&mut self) -> Result<(), String> {
        if !sio_write_allowed(REG_LDN_SELECT, LDN_HWM) {
            return Err("refused: Super I/O register write".into());
        }
        self.raw.sio_outb(REG_LDN_SELECT, LDN_HWM)?;
        match self.raw.sio_inb(REG_LDN_SELECT)? {
            LDN_HWM => Ok(()),
            other => Err(format!("logical device select did not stick (read back 0x{other:02X})")),
        }
    }

    pub fn raw(&self) -> &B {
        &self.raw
    }

    pub fn set_ec_base(&mut self, base: u16) {
        self.ec_base = base;
    }

    pub fn ec_base(&self) -> u16 {
        self.ec_base
    }

    fn guarded_out(&mut self, port: u16, val: u8) -> Result<(), String> {
        if !pio_write_allowed(self.ec_base, port, val) {
            return Err(format!("refused: port write 0x{port:X} <- 0x{val:02X} is not an EC page/index select"));
        }
        self.raw.outb(port, val)
    }

    /// One EC-space byte (NCT668x style): wait for the page register to read idle (0xFF), write page and index, read the
    /// data register, hand the page register back. Same sequence as LibreHardwareMonitor's `ReadByte`.
    pub fn ec_read(&mut self, addr: u16) -> Result<u8, String> {
        if self.ec_base == 0 {
            return Err("EC base address unknown".into());
        }
        let (page, index) = ((addr >> 8) as u8, (addr & 0xFF) as u8);
        let b = self.ec_base;
        let mut idle = false;
        for _ in 0..50 {
            if self.raw.inb(b + EC_PAGE_OFFSET)? == EC_PAGE_IDLE {
                idle = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if !idle {
            // LibreHardwareMonitor forces access after 500 ms; we give up this cycle instead of stealing the EC from MSI's service.
            return Err("EC page register busy (another reader holds it)".into());
        }
        self.guarded_out(b + EC_PAGE_OFFSET, page)?;
        self.guarded_out(b + EC_INDEX_OFFSET, index)?;
        let v = self.raw.inb(b + EC_DATA_OFFSET);
        // always release, even if the read failed
        let rel = self.guarded_out(b + EC_PAGE_OFFSET, EC_PAGE_IDLE);
        let v = v?;
        rel?;
        Ok(v)
    }
}

// ---- chip identification ----------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub chip_id: u8,
    pub revision: u8,
    /// `None` when the id is not one this module reads.
    pub chip: Option<Chip>,
    pub ec_base: u16,
    /// 0 = ports 0x2E/0x2F, 1 = 0x4E/0x4F
    pub slot: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    /// Nuvoton NCT6687D / NCT6687D-R: id 0xD5, revision 0x92 (the "-R" register layout is selected by the board profile).
    Nct6687d,
}

impl Chip {
    pub fn name(self) -> &'static str {
        match self {
            Chip::Nct6687d => "Nuvoton NCT6687D(-R)",
        }
    }
}

pub fn chip_from_id(id: u8, rev: u8) -> Option<Chip> {
    match (id, rev) {
        (0xD5, 0x92) => Some(Chip::Nct6687d),
        _ => None,
    }
}

/// A usable hwmon base: not 0, not 0xFFFF, not in the fixed legacy range, 8-port aligned (the module masks the low 3 bits).
pub fn plausible_base(v: u16) -> Option<u16> {
    let b = v & 0xFFF8;
    (v != 0 && v != 0xFFFF && b >= 0x100).then_some(b)
}

/// Try both register ports. On each: enter config mode, read the id, and for a supported chip find the hwmon base. Always
/// leaves config mode. The first slot that answers with a real chip id wins.
pub fn detect<B: RawLpc>(lpc: &mut Lpc<B>) -> Result<Detected, String> {
    let mut last = String::from("no Super I/O slot answered");
    for slot in 0..SLOT_PORTS.len() {
        lpc.select_slot(slot)?;
        match detect_slot(lpc, slot) {
            Ok(Some(d)) => {
                if d.ec_base != 0 {
                    lpc.set_ec_base(d.ec_base);
                }
                return Ok(d);
            }
            Ok(None) => {}
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// `Ok(None)` = nothing there (chip id 0x00 / 0xFF).
fn detect_slot<B: RawLpc>(lpc: &mut Lpc<B>, slot: usize) -> Result<Option<Detected>, String> {
    lpc.config_enter()?;
    let r = (|| {
        let id = lpc.sio_read(REG_CHIP_ID)?;
        let rev = lpc.sio_read(REG_CHIP_REV)?;
        if id == 0 || id == 0xFF {
            return Ok(None);
        }
        let chip = chip_from_id(id, rev);
        let mut base = 0;
        if chip.is_some() {
            lpc.find_bars()?;
            lpc.select_hwm()?;
            let a = lpc.sio_read_word(REG_BASE_ADDR)?;
            std::thread::sleep(std::time::Duration::from_millis(1));
            let b = lpc.sio_read_word(REG_BASE_ADDR)?;
            if a != b {
                return Err(format!("hardware-monitor base address unstable (0x{a:04X} vs 0x{b:04X})"));
            }
            base = plausible_base(a).ok_or_else(|| format!("hardware-monitor base address 0x{a:04X} is not usable"))?;
        }
        Ok(Some(Detected { chip_id: id, revision: rev, chip, ec_base: base, slot }))
    })();
    let exit = lpc.config_exit();
    let d = r?;
    exit?;
    Ok(d)
}

// ---- NCT6687D-R decoders ----------------------------------------------------------------------------------------------

/// EC hardware-monitor config register; bit 7 = monitoring started (Linux nct6687d "HWM_CFG"). LibreHardwareMonitor sets it
/// if clear; we never write, so without it we emit nothing.
pub const EC_REG_HWM_CFG: u16 = 0x180;
pub const HWM_CFG_STARTED: u8 = 0x80;

/// Fan tach: big-endian 16-bit rpm. 0 = stopped / not connected. Counts above 30000 are not a fan.
pub fn decode_fan_rpm(hi: u8, lo: u8) -> Option<f64> {
    let v = ((hi as u32) << 8) | lo as u32;
    (v <= 30_000).then_some(v as f64)
}

/// PWM output register 0..=255 -> percent, rounded as LibreHardwareMonitor does (value / 2.55).
pub fn decode_duty(raw: u8) -> f64 {
    (raw as f64 / 2.55).round()
}

/// Voltage input: 1 mV units, 12 bit: `16 * hi + (lo >> 4)`.
pub fn decode_volt_mv(hi: u8, lo: u8) -> f64 {
    16.0 * hi as f64 + (lo >> 4) as f64
}

/// Temperature: signed integer degrees in `hi`, +0.5 when bit 7 of `lo`. `None` unless 0 < t <= 125 C (a dead / floating input
/// reads 0 or negative; a board sensor is never below freezing in a running PC).
pub fn decode_temp(hi: u8, lo: u8) -> Option<f64> {
    let c = (hi as i8) as f64 + if lo & 0x80 != 0 { 0.5 } else { 0.0 };
    ((0.0..=125.0).contains(&c) && c != 0.0).then_some(c)
}

// ---- board profiles ---------------------------------------------------------------------------------------------------

pub struct FanDef {
    /// contract key: `fan.<key>.rpm` / `fan.<key>.duty`
    pub key: &'static str,
    pub label: &'static str,
    pub rpm_reg: u16,
    pub duty_reg: u16,
    /// Report only after the header has read above 0 rpm at least once (empty headers read 0 forever and would clutter).
    pub when_seen: bool,
}

pub struct VoltDef {
    pub id: &'static str,
    pub label: &'static str,
    pub reg: u16,
    /// multiplier applied to the 1 mV-unit decode (divider on the board)
    pub mult: f64,
    /// plausible range in V; outside = no reading
    pub range: (f64, f64),
    /// Emit only when no earlier source (the SMU PM table) already provided this id.
    pub fallback: bool,
}

pub struct TempDef {
    pub id: &'static str,
    pub label: &'static str,
    pub reg: u16,
}

pub struct SioProfile {
    /// DMI board product string (Win32_BaseBoard.Product / registry BaseBoardProduct), exact after trim
    pub board: &'static str,
    pub chip: Chip,
    pub fans: &'static [FanDef],
    pub volts: &'static [VoltDef],
    pub temps: &'static [TempDef],
}

/// MSI B850M GAMING PLUS WIFI6E (MS-7E81), Nuvoton NCT6687D-R (id D5 rev 92). Layout is LibreHardwareMonitor's NCT6687DR
/// table for MSI AM5 boards; names are LHM's, headers confirmed live by comparing against an LHM dump (docs/boards).
///   fans:  CPU Fan 0x140, Pump Fan #1 0x142, System Fan #1..#6 0x15E,0x15C,0x15A,0x158,0x156,0x154
///   duty:  0x160, 0x161, 0xE05..0xE00 (BIOS-commanded PWM output, read only)
///   volts: VIN2 0x124 CPU Northbridge/SoC (x1), VIN4 0x128 Vcore (x1; LHM doubles it in the chip driver and halves it again
///          in the board config), VIN3 0x126 x2 = DIMM is 1.12 V against the kit's 1.1 V configured voltage (SMBIOS).
///   temps: CPU 0x100, System 0x102, VRM MOS 0x104, Chipset (PCH) 0x106.
/// Not mapped: Chipset Fan / EZ-Connect (no header populated, no contract key), +12V/+5V/+3.3V rails (no contract id),
/// VIN5 "Chipset" 0.34 V and VIN6 "CPU System Agent" 0.66 V (names not verified, cpu.vddio left absent), CPU-socket,
/// PCIe and M.2 temperatures (no contract id; EC "CPU" temperature duplicates cpu.tctl).
pub static PROFILES: &[SioProfile] = &[SioProfile {
    board: "B850M GAMING PLUS WIFI6E (MS-7E81)",
    chip: Chip::Nct6687d,
    fans: &[
        FanDef { key: "cpu", label: "CPU fan", rpm_reg: 0x140, duty_reg: 0x160, when_seen: false },
        FanDef { key: "pump", label: "Pump fan", rpm_reg: 0x142, duty_reg: 0x161, when_seen: false },
        FanDef { key: "sys1", label: "System fan 1", rpm_reg: 0x15E, duty_reg: 0xE05, when_seen: true },
        FanDef { key: "sys2", label: "System fan 2", rpm_reg: 0x15C, duty_reg: 0xE04, when_seen: true },
        FanDef { key: "sys3", label: "System fan 3", rpm_reg: 0x15A, duty_reg: 0xE03, when_seen: true },
        FanDef { key: "sys4", label: "System fan 4", rpm_reg: 0x158, duty_reg: 0xE02, when_seen: true },
        FanDef { key: "sys5", label: "System fan 5", rpm_reg: 0x156, duty_reg: 0xE01, when_seen: true },
        FanDef { key: "sys6", label: "System fan 6", rpm_reg: 0x154, duty_reg: 0xE00, when_seen: true },
    ],
    volts: &[
        VoltDef { id: "cpu.vcore", label: "Vcore (Super I/O)", reg: 0x128, mult: 1.0, range: (0.2, 2.5), fallback: false },
        VoltDef { id: "cpu.vsoc", label: "CPU SoC (Super I/O)", reg: 0x124, mult: 1.0, range: (0.4, 1.6), fallback: true },
    ],
    temps: &[
        TempDef { id: "board.mb.temp", label: "Motherboard (System)", reg: 0x102 },
        TempDef { id: "board.vrm.temp", label: "VRM MOS", reg: 0x104 },
        TempDef { id: "board.chipset.temp", label: "Chipset", reg: 0x106 },
    ],
}];

pub fn profile_for(board_product: &str) -> Option<&'static SioProfile> {
    let b = board_product.trim();
    PROFILES.iter().find(|p| p.board == b)
}

/// Raw EC bytes read for one cycle, by address (a failed read is simply missing).
pub type EcImage = BTreeMap<u16, u8>;

/// Every EC address a profile needs (the byte after a pair where the decoder uses it, and the config register), sorted.
pub fn registers_needed(p: &SioProfile) -> Vec<u16> {
    let mut r = vec![EC_REG_HWM_CFG];
    for f in p.fans {
        r.extend([f.rpm_reg, f.rpm_reg + 1, f.duty_reg]);
    }
    for v in p.volts {
        r.extend([v.reg, v.reg + 1]);
    }
    for t in p.temps {
        r.extend([t.reg, t.reg + 1]);
    }
    r.sort_unstable();
    r.dedup();
    r
}

fn reading(id: String, label: &str, group: &str, unit: &str, value: f64) -> Value {
    json!({ "id": id, "label": label, "group": group, "unit": unit, "value": value, "source": "superio" })
}

fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

/// Profile + EC image -> contract readings. `seen` carries the fan keys that have spun (for `when_seen` headers);
/// `have` is the set of ids already produced by an earlier source (for `fallback` voltages). Absent or implausible
/// inputs produce no reading, never 0 - except a fan the profile says is populated, whose 0 rpm is real.
pub fn readings(p: &SioProfile, img: &EcImage, seen: &mut HashSet<&'static str>, have: &HashSet<String>) -> Vec<Value> {
    let mut out = Vec::new();
    // The EC must be running its monitor; otherwise every byte is stale or zero.
    if !matches!(img.get(&EC_REG_HWM_CFG), Some(c) if c & HWM_CFG_STARTED != 0) {
        return out;
    }
    let pair = |reg: u16| Some((*img.get(&reg)?, *img.get(&(reg + 1))?));
    for f in p.fans {
        let rpm = pair(f.rpm_reg).and_then(|(hi, lo)| decode_fan_rpm(hi, lo));
        if let Some(r) = rpm {
            if r > 0.0 {
                seen.insert(f.key);
            }
        }
        if f.when_seen && !seen.contains(f.key) {
            continue;
        }
        if let Some(r) = rpm {
            out.push(reading(format!("fan.{}.rpm", f.key), f.label, "fans", "rpm", r));
            if let Some(d) = img.get(&f.duty_reg) {
                out.push(reading(format!("fan.{}.duty", f.key), &format!("{} duty", f.label), "fans", "%", decode_duty(*d)));
            }
        }
    }
    for v in p.volts {
        if v.fallback && have.contains(v.id) {
            continue;
        }
        if let Some(volts) = pair(v.reg).map(|(hi, lo)| decode_volt_mv(hi, lo) / 1000.0 * v.mult).filter(|x| (v.range.0..=v.range.1).contains(x)) {
            out.push(reading(v.id.into(), v.label, "volt", "V", round(volts, 3)));
        }
    }
    for t in p.temps {
        if let Some(c) = pair(t.reg).and_then(|(hi, lo)| decode_temp(hi, lo)) {
            out.push(reading(t.id.into(), t.label, "board", "C", c));
        }
    }
    out
}

/// Full read cycle: profile registers -> `readings`. A failed EC read leaves that byte out.
pub fn read_cycle<B: RawLpc>(lpc: &mut Lpc<B>, p: &SioProfile, seen: &mut HashSet<&'static str>, have: &HashSet<String>) -> Vec<Value> {
    let mut img = EcImage::new();
    for addr in registers_needed(p) {
        if let Ok(b) = lpc.ec_read(addr) {
            img.insert(addr, b);
        }
    }
    readings(p, &img, seen, have)
}

/// Every channel the NCT6687D-R EC exposes at LibreHardwareMonitor's addresses, with LHM's names, for bring-up on a new
/// board (`benchd sio-probe`). Raw values only: no id, no mapping, no judgement about what is plugged in.
pub fn channel_dump<B: RawLpc>(lpc: &mut Lpc<B>) -> String {
    const VOLTS: [(&str, u16, f64); 14] = [
        ("VIN0 +12V (x12)", 0x120, 12.0),
        ("VIN1 +5V (x5)", 0x122, 5.0),
        ("VIN2 CPU Northbridge/SoC", 0x124, 1.0),
        ("VIN3 DIMM (x2)", 0x126, 2.0),
        ("VIN4 Vcore", 0x128, 1.0),
        ("VIN5 Chipset", 0x12A, 1.0),
        ("VIN6 CPU System Agent", 0x12C, 1.0),
        ("VIN7 (unnamed)", 0x12E, 1.0),
        ("+3.3V", 0x130, 1.0),
        ("VREF", 0x13A, 1.0),
        ("+1.8V", 0x13E, 1.0),
        ("+3V Standby", 0x136, 1.0),
        ("AVSB", 0x138, 1.0),
        ("CMOS Battery", 0x13C, 1.0),
    ];
    const TEMPS: [(&str, u16); 7] = [("CPU", 0x100), ("System", 0x102), ("VRM MOS", 0x104), ("Chipset", 0x106), ("CPU Socket", 0x108), ("PCIE_1", 0x10A), ("M2_1", 0x10C)];
    const FANS: [(&str, u16, u16); 11] = [
        ("CPU Fan", 0x140, 0x160),
        ("Pump Fan #1", 0x142, 0x161),
        ("Chipset Fan", 0x144, 0x162),
        ("EZ-Connect Fan", 0x146, 0x163),
        ("System Fan #7", 0x152, 0xC93),
        ("System Fan #1", 0x15E, 0xE05),
        ("System Fan #2", 0x15C, 0xE04),
        ("System Fan #3", 0x15A, 0xE03),
        ("System Fan #4", 0x158, 0xE02),
        ("System Fan #5", 0x156, 0xE01),
        ("System Fan #6", 0x154, 0xE00),
    ];
    let mut s = String::new();
    let cfg = lpc.ec_read(EC_REG_HWM_CFG).ok();
    s += &format!("EC 0x180 (monitor config): {}\n", cfg.map_or("unreadable".into(), |c| format!("0x{c:02X}, monitor {}", if c & HWM_CFG_STARTED != 0 { "started" } else { "NOT started" })));
    let pair = |lpc: &mut Lpc<B>, reg: u16| Some((lpc.ec_read(reg).ok()?, lpc.ec_read(reg + 1).ok()?));
    for (name, reg, mult) in VOLTS {
        match pair(lpc, reg) {
            Some((hi, lo)) => s += &format!("  volt  {name:<28} 0x{reg:03X}  {:.3} V\n", decode_volt_mv(hi, lo) / 1000.0 * mult),
            None => s += &format!("  volt  {name:<28} 0x{reg:03X}  unreadable\n"),
        }
    }
    for (name, reg) in TEMPS {
        match pair(lpc, reg) {
            Some((hi, lo)) => s += &format!("  temp  {name:<28} 0x{reg:03X}  {:.1} C{}\n", (hi as i8) as f64 + if lo & 0x80 != 0 { 0.5 } else { 0.0 }, if decode_temp(hi, lo).is_none() { "  (implausible / not connected)" } else { "" }),
            None => s += &format!("  temp  {name:<28} 0x{reg:03X}  unreadable\n"),
        }
    }
    for (name, reg, duty) in FANS {
        let rpm = pair(lpc, reg).and_then(|(hi, lo)| decode_fan_rpm(hi, lo));
        let d = lpc.ec_read(duty).ok().map(decode_duty);
        s += &format!("  fan   {name:<28} 0x{reg:03X}  {} rpm, duty reg 0x{duty:03X} = {} %\n", rpm.map_or("?".into(), |r| format!("{r:.0}")), d.map_or("?".into(), |d| format!("{d:.0}")));
    }
    s
}

/// Human-readable dump of a profile's channels for `benchd sio-probe` and the board docs.
pub fn probe_text(detected: &Detected, board: &str, profile: Option<&SioProfile>, readings: &[Value]) -> String {
    let mut s = format!(
        "Super I/O: id 0x{:02X} rev 0x{:02X} -> {} (slot {}, hwmon base 0x{:04X})\nboard: {board} -> profile {}\n",
        detected.chip_id,
        detected.revision,
        detected.chip.map_or("not supported", Chip::name),
        detected.slot,
        detected.ec_base,
        profile.map_or("none", |p| p.board)
    );
    for r in readings {
        s += &format!("  {:<22} {:>9} {:<4} {}\n", r["id"].as_str().unwrap_or(""), r["value"], r["unit"].as_str().unwrap_or(""), r["label"].as_str().unwrap_or(""));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A tiny NCT6687-like chip: config mode, id/rev, hwmon LDN with base 0x0A20, EC space at base+4..6.
    #[derive(Default)]
    struct FakeChip {
        in_config: bool,
        enter_count: u8,
        ldn: u8,
        ec: BTreeMap<u16, u8>,
        page: u8,
        index: u8,
        writes: Vec<(u16, u8)>,
        sio_writes: Vec<(u8, u8)>,
        id: (u8, u8),
        base: u16,
        /// slot the chip sits on, slot selected by the driver
        chip_slot: usize,
        slot: usize,
        slot_log: Vec<usize>,
    }

    struct Fake(Rc<RefCell<FakeChip>>);

    impl RawLpc for Fake {
        fn outb(&mut self, port: u16, val: u8) -> Result<(), String> {
            let mut c = self.0.borrow_mut();
            c.writes.push((port, val));
            if port == SLOT_PORTS[c.slot] {
                match val {
                    0x87 => {
                        c.enter_count += 1;
                        c.in_config = c.enter_count >= 2;
                    }
                    0xAA => {
                        c.in_config = false;
                        c.enter_count = 0;
                    }
                    _ => {}
                }
            } else if port == c.base + 4 {
                c.page = val;
            } else if port == c.base + 5 {
                c.index = val;
            }
            Ok(())
        }
        fn inb(&mut self, port: u16) -> Result<u8, String> {
            let c = self.0.borrow();
            if port == c.base + 4 {
                return Ok(0xFF);
            }
            if port == c.base + 6 {
                return Ok(*c.ec.get(&(((c.page as u16) << 8) | c.index as u16)).unwrap_or(&0));
            }
            Ok(0)
        }
        fn sio_inb(&mut self, reg: u8) -> Result<u8, String> {
            let c = self.0.borrow();
            if !c.in_config || c.slot != c.chip_slot {
                return Ok(0xFF);
            }
            Ok(match reg {
                0x20 => c.id.0,
                0x21 => c.id.1,
                0x07 => c.ldn,
                0x60 => (c.base >> 8) as u8,
                0x61 => c.base as u8,
                _ => 0,
            })
        }
        fn sio_outb(&mut self, reg: u8, val: u8) -> Result<(), String> {
            let mut c = self.0.borrow_mut();
            c.sio_writes.push((reg, val));
            if reg == 0x07 {
                c.ldn = val;
            }
            Ok(())
        }
        fn find_bars(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn select_slot(&mut self, slot: usize) -> Result<(), String> {
            let mut c = self.0.borrow_mut();
            c.slot = slot;
            c.slot_log.push(slot);
            c.in_config = false;
            c.enter_count = 0;
            Ok(())
        }
    }

    fn fake_board() -> (Rc<RefCell<FakeChip>>, Lpc<Fake>) {
        let st = Rc::new(RefCell::new(FakeChip { id: (0xD5, 0x92), base: 0x0A20, chip_slot: 1, ..Default::default() }));
        let mut ec = BTreeMap::new();
        let mut put = |a: u16, b: u8| {
            ec.insert(a, b);
        };
        put(0x180, 0x80);
        // CPU fan 1004 rpm = 0x03EC, pump 1088 = 0x0440, sys fans 0
        put(0x140, 0x03);
        put(0x141, 0xEC);
        put(0x142, 0x04);
        put(0x143, 0x40);
        // duty cpu 54 % = 138/255, pump 100 % = 255
        put(0x160, 138);
        put(0x161, 255);
        // Vcore reg 0x128: 1276 mV = 16*79 + 12
        put(0x128, 79);
        put(0x129, 12 << 4);
        // SoC reg 0x124: 1020 mV = 16*63 + 12
        put(0x124, 63);
        put(0x125, 12 << 4);
        // temps: system 41.5, VRM 42, chipset 45.5, CPU 62
        put(0x100, 62);
        put(0x102, 41);
        put(0x103, 0x80);
        put(0x104, 42);
        put(0x106, 45);
        put(0x107, 0x80);
        st.borrow_mut().ec = ec;
        let lpc = Lpc::new(Fake(st.clone()));
        (st, lpc)
    }

    #[test]
    fn decoders() {
        assert_eq!(decode_fan_rpm(0x03, 0xEC), Some(1004.0));
        assert_eq!(decode_fan_rpm(0, 0), Some(0.0));
        assert_eq!(decode_fan_rpm(0xFF, 0xFF), None);
        assert_eq!(decode_duty(255), 100.0);
        assert_eq!(decode_duty(138), 54.0);
        assert_eq!(decode_duty(0), 0.0);
        assert_eq!(decode_volt_mv(79, 12 << 4), 1276.0);
        assert_eq!(decode_volt_mv(79, 0x0F), 1264.0, "low nibble of lo is not part of the value");
        assert_eq!(decode_temp(41, 0x80), Some(41.5));
        assert_eq!(decode_temp(42, 0x00), Some(42.0));
        assert_eq!(decode_temp(0, 0), None, "0 is a floating input");
        assert_eq!(decode_temp(0xFF, 0), None, "-1 C");
        assert_eq!(decode_temp(200, 0), None, "-56 C");
        assert_eq!(decode_temp(126, 0), None);
    }

    #[test]
    fn chip_ids() {
        assert_eq!(chip_from_id(0xD5, 0x92), Some(Chip::Nct6687d));
        assert_eq!(chip_from_id(0xD5, 0x00), None);
        assert_eq!(chip_from_id(0xD8, 0x02), None, "NCT6799D is not read by this module yet");
        assert_eq!(plausible_base(0x0A20), Some(0x0A20));
        assert_eq!(plausible_base(0x0A27), Some(0x0A20));
        assert_eq!(plausible_base(0), None);
        assert_eq!(plausible_base(0xFFFF), None);
        assert_eq!(plausible_base(0x0080), None);
    }

    #[test]
    fn write_guard_allows_only_selects_and_enter_exit() {
        let base = 0x0A20;
        // EC page / index selects
        assert!(pio_write_allowed(base, base + 4, 0xFF));
        assert!(pio_write_allowed(base, base + 4, 0x0E));
        assert!(!pio_write_allowed(base, base + 4, 0x40), "not a page");
        assert!(pio_write_allowed(base, base + 5, 0xAB));
        // the EC data register and everything else
        assert!(!pio_write_allowed(base, base + 6, 0x00), "EC data register is never written");
        assert!(!pio_write_allowed(base, base + 6, 0xFF));
        assert!(!pio_write_allowed(base, base, 0));
        assert!(!pio_write_allowed(base, base + 7, 0));
        assert!(!pio_write_allowed(base, SLOT_PORTS[0], 0x87) && !pio_write_allowed(base, SLOT_PORTS[1], 0xAA), "config keys go through reg_port_write_allowed");
        assert!(!pio_write_allowed(base, 0x25C, 0), "ASUS EC ports are not ours");
        assert!(!pio_write_allowed(0, 4, 0xFF), "no base, no writes");
        // config-mode register port
        assert!(reg_port_write_allowed(0x87) && reg_port_write_allowed(0xAA));
        assert!(!reg_port_write_allowed(0x07) && !reg_port_write_allowed(0x00) && !reg_port_write_allowed(0x2F));
        // Super I/O register writes: only the hwmon LDN select
        assert!(sio_write_allowed(0x07, 0x0B));
        assert!(!sio_write_allowed(0x07, 0x0A));
        assert!(!sio_write_allowed(0x30, 0x01), "device enable");
        assert!(!sio_write_allowed(0x2A, 0xFF));
    }

    #[test]
    fn lpc_refuses_writes_outside_the_guard() {
        let (st, mut lpc) = fake_board();
        lpc.set_ec_base(0x0A20);
        assert!(lpc.guarded_out(0x0A26, 0x55).is_err());
        assert!(lpc.guarded_out(0x0A24, 0x55).is_err());
        assert!(st.borrow().writes.is_empty(), "nothing reached the driver");
    }

    #[test]
    fn detection_enters_and_leaves_config_mode_and_finds_the_base() {
        let (st, mut lpc) = fake_board();
        let d = detect(&mut lpc).unwrap();
        assert_eq!(d, Detected { chip_id: 0xD5, revision: 0x92, chip: Some(Chip::Nct6687d), ec_base: 0x0A20, slot: 1 });
        assert_eq!(lpc.ec_base(), 0x0A20);
        let s = st.borrow();
        assert!(!s.in_config, "config mode left");
        assert_eq!(
            s.writes,
            vec![(0x2E, 0x87), (0x2E, 0x87), (0x2E, 0xAA), (0x4E, 0x87), (0x4E, 0x87), (0x4E, 0xAA)],
            "only enter, enter, exit, per slot tried (nothing answered on slot 0)"
        );
        assert_eq!(s.sio_writes, vec![(0x07, 0x0B)], "only the logical-device select");
    }

    #[test]
    fn detection_leaves_config_mode_on_errors_and_unknown_chips() {
        let (st, mut lpc) = fake_board();
        st.borrow_mut().id = (0xD8, 0x02);
        st.borrow_mut().chip_slot = 0;
        let d = detect(&mut lpc).unwrap();
        assert_eq!(d.chip, None);
        assert_eq!(d.slot, 0);
        assert_eq!(d.ec_base, 0);
        assert!(!st.borrow().in_config);
        assert!(st.borrow().sio_writes.is_empty());
        st.borrow_mut().id = (0xFF, 0xFF);
        assert!(detect(&mut lpc).is_err(), "no chip on either slot");
        assert!(!st.borrow().in_config);
        st.borrow_mut().id = (0xD5, 0x92);
        st.borrow_mut().chip_slot = 1;
        st.borrow_mut().base = 0;
        assert!(detect(&mut lpc).unwrap_err().contains("not usable"));
        assert!(!st.borrow().in_config);
    }

    #[test]
    fn ec_read_uses_page_and_index_only() {
        let (st, mut lpc) = fake_board();
        detect(&mut lpc).unwrap();
        st.borrow_mut().writes.clear();
        assert_eq!(lpc.ec_read(0x0140).unwrap(), 0x03);
        let w = st.borrow().writes.clone();
        assert_eq!(w, vec![(0x0A24, 0x01), (0x0A25, 0x40), (0x0A24, 0xFF)]);
        assert!(w.iter().all(|(p, _)| *p != 0x0A26));
    }

    #[test]
    fn the_msi_profile_matches_the_live_lhm_dump() {
        let p = profile_for("B850M GAMING PLUS WIFI6E (MS-7E81)\r\n").unwrap();
        assert!(profile_for("Some Other Board").is_none());
        let (st, mut lpc) = fake_board();
        detect(&mut lpc).unwrap();
        st.borrow_mut().writes.clear();
        let mut seen = HashSet::new();
        let r = read_cycle(&mut lpc, p, &mut seen, &HashSet::new());
        let get = |id: &str| r.iter().find(|x| x["id"] == id).map(|x| x["value"].as_f64().unwrap());
        assert_eq!(get("fan.cpu.rpm"), Some(1004.0));
        assert_eq!(get("fan.cpu.duty"), Some(54.0));
        assert_eq!(get("fan.pump.rpm"), Some(1088.0));
        assert_eq!(get("fan.pump.duty"), Some(100.0));
        assert_eq!(get("cpu.vcore"), Some(1.276));
        assert_eq!(get("cpu.vsoc"), Some(1.02));
        assert_eq!(get("board.mb.temp"), Some(41.5));
        assert_eq!(get("board.vrm.temp"), Some(42.0));
        assert_eq!(get("board.chipset.temp"), Some(45.5));
        // unplugged system fans stay absent, never 0
        assert!(r.iter().all(|x| !x["id"].as_str().unwrap().starts_with("fan.sys")));
        // no write other than page/index selects happened during the cycle
        assert!(st.borrow().writes.iter().all(|(port, _)| *port == 0x0A24 || *port == 0x0A25));
        // every id is a contract id
        for x in &r {
            assert_eq!(crate::sensors::expected_unit(x["id"].as_str().unwrap()), x["unit"].as_str(), "{} is not a contract id / unit", x["id"]);
        }
    }

    #[test]
    fn fallback_voltage_yields_to_the_smu_and_sys_fans_appear_once_they_spin() {
        let p = &PROFILES[0];
        let (st, mut lpc) = fake_board();
        detect(&mut lpc).unwrap();
        let mut seen = HashSet::new();
        let have: HashSet<String> = ["cpu.vsoc".to_string()].into();
        let r = read_cycle(&mut lpc, p, &mut seen, &have);
        assert!(r.iter().all(|x| x["id"] != "cpu.vsoc"));
        assert!(r.iter().any(|x| x["id"] == "cpu.vcore"));
        // sys fan 1 (0x15E) starts to spin at 812 rpm = 0x032C
        st.borrow_mut().ec.insert(0x15E, 0x03);
        st.borrow_mut().ec.insert(0x15F, 0x2C);
        st.borrow_mut().ec.insert(0xE05, 153);
        let r = read_cycle(&mut lpc, p, &mut seen, &have);
        let get = |id: &str| r.iter().find(|x| x["id"] == id).map(|x| x["value"].as_f64().unwrap());
        assert_eq!(get("fan.sys1.rpm"), Some(812.0));
        assert_eq!(get("fan.sys1.duty"), Some(60.0));
        // it stalls: now it is reported as 0 (a stalled fan matters)
        st.borrow_mut().ec.insert(0x15E, 0);
        st.borrow_mut().ec.insert(0x15F, 0);
        let r = read_cycle(&mut lpc, p, &mut seen, &have);
        assert_eq!(r.iter().find(|x| x["id"] == "fan.sys1.rpm").map(|x| x["value"].as_f64().unwrap()), Some(0.0));
    }

    #[test]
    fn nothing_is_reported_while_the_ec_monitor_is_not_started() {
        let p = &PROFILES[0];
        let (st, mut lpc) = fake_board();
        detect(&mut lpc).unwrap();
        st.borrow_mut().ec.insert(0x180, 0x00);
        assert!(read_cycle(&mut lpc, p, &mut HashSet::new(), &HashSet::new()).is_empty());
    }

    #[test]
    fn implausible_inputs_are_dropped() {
        let p = &PROFILES[0];
        let (st, mut lpc) = fake_board();
        detect(&mut lpc).unwrap();
        {
            let mut s = st.borrow_mut();
            s.ec.insert(0x128, 0); // Vcore reads 0 V
            s.ec.insert(0x129, 0);
            s.ec.insert(0x104, 0); // VRM floats at 0
            s.ec.insert(0x105, 0);
        }
        let r = read_cycle(&mut lpc, p, &mut HashSet::new(), &HashSet::new());
        assert!(r.iter().all(|x| x["id"] != "cpu.vcore" && x["id"] != "board.vrm.temp"));
        assert!(r.iter().any(|x| x["id"] == "board.mb.temp"));
    }

    #[test]
    fn registers_needed_has_no_duplicates() {
        let r = registers_needed(&PROFILES[0]);
        assert_eq!(r.iter().collect::<HashSet<_>>().len(), r.len());
        assert!(r.contains(&0x180) && r.contains(&0x141) && r.contains(&0xE00));
    }
}
