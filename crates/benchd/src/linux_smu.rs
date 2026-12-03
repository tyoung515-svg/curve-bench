//! Read-only SMU access on Linux through the ryzen_smu kernel module (/sys/kernel/ryzen_smu_drv).
//!
//! Same messages the Windows bridge sends through ZenStates-Core (Zen 4 / Zen 5 RSMU table, ZenStates-Core
//! `Hardware/Smu/Settings/Zen4Settings.cs`, which `Zen5Settings` inherits for RSMU):
//!   0xD5  GetDldoPsmMargin       per-core Curve Optimizer, arg0 = core mask, answer arg0 low 16 bits (two's complement)
//!   0x6D  GetPBOScalar           answer arg0 = IEEE-754 f32
//!   0x84  GetCurveShaperMargin   probed only (UNKNOWN_CMD on SMU 98.82.0, see bridge/REAL-CHECK.md)
//!
//! CONTRACTS "Hard limits": no SMU write method exists. `rsmu_read` refuses any message id outside READ_ALLOWLIST
//! before touching the driver, so nothing in benchd can send a Set* message through this module.
//!
//! ryzen_smu protocol: write the six u32 args (little-endian, 24 bytes) to `smu_args`, write the u32 message id to
//! `rsmu_cmd` (the driver sends it and waits), read `rsmu_cmd` back for the status, read `smu_args` for the answer.
//! The files are root-only; benchd runs as root under systemd. As a normal user every read reports a permission error
//! and the capabilities stay false.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub use crate::smu_core::{core_mask, decode_co, decode_scalar, status_name, MSG_GET_CURVE_SHAPER_MARGIN, MSG_GET_DLDO_PSM_MARGIN, MSG_GET_PBO_SCALAR, READ_ALLOWLIST};

pub const DRV_DIR: &str = "/sys/kernel/ryzen_smu_drv";

pub struct Smu {
    dir: PathBuf,
    // args -> cmd -> status -> args is one transaction; never interleave two of them.
    lock: Mutex<()>,
}

impl Smu {
    pub fn new() -> Self {
        Smu { dir: PathBuf::from(DRV_DIR), lock: Mutex::new(()) }
    }

    pub fn present(&self) -> bool {
        self.dir.join("rsmu_cmd").exists()
    }

    /// The status lamp's driver state, in the contract's `pawnio` vocabulary: "ok" | "missing" | "error", plus why.
    /// Cheap and sends nothing: it only opens `rsmu_cmd` for writing (and closes it) to learn whether benchd may use it.
    pub fn driver_state(&self) -> (&'static str, Option<String>) {
        if !self.present() {
            return ("missing", Some("the ryzen_smu module is not loaded (modprobe ryzen_smu)".into()));
        }
        match std::fs::OpenOptions::new().write(true).open(self.dir.join("rsmu_cmd")) {
            Ok(_) => ("ok", None),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => ("error", Some("benchd is not running as root".into())),
            Err(e) => ("error", Some(e.to_string())),
        }
    }

    /// SMU firmware version as the driver reports it, e.g. "98.82.0".
    pub fn version(&self) -> Option<String> {
        let raw = std::fs::read(self.dir.join("version")).ok()?;
        let s = String::from_utf8_lossy(&raw).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
        (!s.is_empty()).then_some(s)
    }

    /// Read one SMN dword through ryzen_smu's `smn` file (write the address, read the value back). Only the fuse
    /// addresses `smu_core::smn_read_allowed` names; anything else is refused before the driver is touched.
    pub fn smn_read(&self, addr: u32) -> Option<u32> {
        if !crate::smu_core::smn_read_allowed(addr) {
            return None;
        }
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        write(&self.dir.join("smn"), &addr.to_le_bytes()).ok()?;
        let b = std::fs::read(self.dir.join("smn")).ok()?;
        Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
    }

    /// Send one allowlisted read message. Ok((status name, answer args)); Err(text) when the driver files fail.
    pub fn rsmu_read(&self, msg: u32, arg0: u32) -> Result<(String, [u32; 6]), String> {
        if !READ_ALLOWLIST.contains(&msg) {
            return Err(format!("refused: SMU message 0x{msg:02X} is not on the read allowlist"));
        }
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut args = [0u32; 6];
        args[0] = arg0;
        let bytes: Vec<u8> = args.iter().flat_map(|a| a.to_le_bytes()).collect();
        write(&self.dir.join("smu_args"), &bytes)?;
        write(&self.dir.join("rsmu_cmd"), &msg.to_le_bytes())?;
        let st = std::fs::read(self.dir.join("rsmu_cmd")).map_err(|e| io_text("rsmu_cmd", e))?;
        let status = u32::from_le_bytes(st.get(..4).and_then(|b| b.try_into().ok()).ok_or("short status from rsmu_cmd")?);
        let out = std::fs::read(self.dir.join("smu_args")).map_err(|e| io_text("smu_args", e))?;
        if out.len() < 24 {
            return Err(format!("short answer from smu_args ({} bytes)", out.len()));
        }
        let mut ans = [0u32; 6];
        for (i, a) in ans.iter_mut().enumerate() {
            *a = u32::from_le_bytes(out[i * 4..i * 4 + 4].try_into().unwrap());
        }
        Ok((status_name(status), ans))
    }
}

impl Default for Smu {
    fn default() -> Self {
        Self::new()
    }
}

fn write(p: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(p, bytes).map_err(|e| io_text(&p.file_name().unwrap_or_default().to_string_lossy(), e))
}

fn io_text(what: &str, e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        format!("ryzen_smu {what}: permission denied (SMU reads need benchd to run as root)")
    } else {
        format!("ryzen_smu {what}: {e}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_is_reads_only_and_refuses_writes() {
        // Set* ids from the same ZenStates table must never get through.
        let smu = Smu { dir: PathBuf::from("/nonexistent"), lock: Mutex::new(()) };
        for set in [0x06u32, 0x07, 0x5B, 0x56, 0x57, 0x58, 0x59, 0xA6, 0x5D, 0x5F, 0x60, 0x61] {
            assert!(smu.rsmu_read(set, 0).unwrap_err().starts_with("refused"), "0x{set:02X}");
        }
        assert_eq!(READ_ALLOWLIST, [0xD5, 0x6D, 0x84]);
    }
}
