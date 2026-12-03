//! Read-only Super I/O (board fans, voltages, board temperatures) on Windows through PawnIO's `LpcIO` module.
//!
//! benchd loads `LpcIO.bin` the same way `win_pawnio` loads the SMU modules and uses only these module ioctls:
//! `ioctl_select_slot` (slot 0 = ports 0x2E/0x2F, slot 1 = 0x4E/0x4F), `ioctl_find_bars`, `ioctl_superio_inb` (read), `ioctl_pio_inb` (read),
//! and, behind the write guard in `superio_core`, `ioctl_pio_outb` / `ioctl_superio_outb` for exactly: config-mode enter
//! and exit, the hardware-monitor logical-device select, and the EC page / index selects. No fan, PWM or other register
//! write exists. Every sequence holds the global `Access_ISABUS.HTP.Method` mutex (the one LibreHardwareMonitor, HWiNFO and
//! MSI's own services take for the Super I/O bus), so benchd never interleaves with them.

use std::collections::HashSet;
use std::sync::Mutex;

use serde_json::Value;

use crate::superio_core::{self as core, Chip, Detected, Lpc, RawLpc, SioProfile};
use crate::win_pawnio::{modules_dir, PawnSmu};

pub const ISA_BUS_MUTEX: &str = "Global\\Access_ISABUS.HTP.Method";
const WAIT_MS: u32 = 1000;

struct Raw(PawnSmu);

impl Raw {
    fn call(&self, name: &str, input: &[u64], out: &mut [u64]) -> Result<(), String> {
        match self.0.exec(name, input, out)? {
            (0, _) => Ok(()),
            (hr, _) => Err(format!("{name}: {}", crate::win_pawnio::hresult_status(hr))),
        }
    }
}

impl RawLpc for Raw {
    fn outb(&mut self, port: u16, val: u8) -> Result<(), String> {
        self.call("ioctl_pio_outb", &[port as u64, val as u64], &mut [])
    }
    fn inb(&mut self, port: u16) -> Result<u8, String> {
        let mut o = [0u64; 1];
        self.call("ioctl_pio_inb", &[port as u64], &mut o)?;
        Ok(o[0] as u8)
    }
    fn sio_inb(&mut self, reg: u8) -> Result<u8, String> {
        let mut o = [0u64; 1];
        self.call("ioctl_superio_inb", &[reg as u64], &mut o)?;
        Ok(o[0] as u8)
    }
    fn sio_outb(&mut self, reg: u8, val: u8) -> Result<(), String> {
        self.call("ioctl_superio_outb", &[reg as u64, val as u64], &mut [])
    }
    fn find_bars(&mut self) -> Result<(), String> {
        self.call("ioctl_find_bars", &[], &mut [])
    }
    fn select_slot(&mut self, slot: usize) -> Result<(), String> {
        self.call("ioctl_select_slot", &[slot as u64], &mut [])
    }
}

pub struct LpcIo {
    lpc: Mutex<Lpc<Raw>>,
    pub detected: Detected,
    pub board: String,
    pub profile: Option<&'static SioProfile>,
    seen: Mutex<HashSet<&'static str>>,
}

impl LpcIo {
    /// Load LpcIO, detect the chip on slot 0 and pick the board profile. `board` is the DMI board product string.
    pub fn open(board: &str) -> Result<Self, String> {
        let dev = PawnSmu::open_module_mutex(&modules_dir(), "LpcIO.bin", ISA_BUS_MUTEX)?;
        let mut lpc = Lpc::new(Raw(dev));
        let detected = {
            let _bus = lpc.raw().0.hold(WAIT_MS)?;
            core::detect(&mut lpc)?
        };
        let profile = core::profile_for(board).filter(|p| Some(p.chip) == detected.chip);
        Ok(LpcIo { lpc: Mutex::new(lpc), detected, board: board.to_string(), profile, seen: Mutex::new(HashSet::new()) })
    }

    pub fn chip_name(&self) -> String {
        match self.detected.chip {
            Some(c) => c.name().to_string(),
            None => format!("unsupported Super I/O (id 0x{:02X} rev 0x{:02X})", self.detected.chip_id, self.detected.revision),
        }
    }

    /// One read cycle: the board profile's channels as contract readings. Empty without a profile, when the bus mutex is
    /// busy, or when the EC is not monitoring. `have` = ids already produced (fallback voltages yield to them).
    pub fn readings(&self, have: &HashSet<String>) -> Vec<Value> {
        let Some(profile) = self.profile else { return Vec::new() };
        let mut lpc = self.lpc.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(_bus) = lpc.raw().0.hold(WAIT_MS) else { return Vec::new() };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        core::read_cycle(&mut lpc, profile, &mut seen, have)
    }

    /// Every NCT6687D-R channel, raw (bring-up). Empty for other chips.
    pub fn channel_dump(&self) -> String {
        if self.detected.chip != Some(Chip::Nct6687d) {
            return String::new();
        }
        let mut lpc = self.lpc.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(_bus) = lpc.raw().0.hold(WAIT_MS) else { return "Super I/O bus mutex busy\n".into() };
        core::channel_dump(&mut lpc)
    }
}

/// `benchd sio-probe`: detect the Super I/O and print what the board profile reads, plus the raw channel list. Read only.
pub fn probe_report() -> String {
    let board = crate::sysinfo::board_from_registry().map(|b| b.model).unwrap_or_default();
    let io = match LpcIo::open(&board) {
        Ok(io) => io,
        Err(e) => return format!("LpcIO: {e}\n"),
    };
    let mut r = core::probe_text(&io.detected, &board, io.profile, &io.readings(&HashSet::new()));
    r += &io.channel_dump();
    r
}
