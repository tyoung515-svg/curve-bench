//! Read-only SMU access on Windows through PawnIO (plan step 4: replaces cb-bridge's ZenStates-Core path).
//!
//! PawnIO is a signed kernel driver that runs small signed modules; benchd loads `PawnIOLib.dll` (installed with PawnIO,
//! `C:\Program Files\PawnIO`) at runtime and the `RyzenSMU` module from PawnIO.Modules (`RyzenSMU.bin`). The module talks
//! to the same RSMU mailbox ryzen_smu uses on Linux, so the message ids, the read allowlist and the decoders are shared
//! (`smu_core`). Every call holds the global `Access_PCI` mutex, as the module requires, so benchd never interleaves a
//! mailbox transaction with HWiNFO, LibreHardwareMonitor or ZenStates-based tools.
//!
//! Module ioctls used (PawnIO.Modules `RyzenSMU.p`): `ioctl_send_smu_command` (in: cmd + 6 args, out: 6 args; the SMU's
//! answer comes back as an NTSTATUS), `ioctl_get_smu_version`, `ioctl_get_code_name`, `ioctl_resolve_pm_table`,
//! `ioctl_update_pm_table`, `ioctl_read_pm_table`. Nothing else is called; there is no write path.
//!
//! DDR5 DIMM temperatures use the `SmbusPIIX4` module the same way, and only its `ioctl_smbus_xfer` with the read direction
//! (`spd_core::smbus_xfer_allowed`: SMBus READ of a few SPD5118 management registers). `ioctl_piix4_port_sel`,
//! `ioctl_clock_freq` and every write form of `ioctl_smbus_xfer` are never called. That module's doc asks callers to hold
//! `Access_SMBUS.HTP.Method` (what LibreHardwareMonitor/HWiNFO hold around SMBus access); because the module also reads
//! PCI config through the 0xCF8/0xCFC ports, benchd holds `Global\Access_PCI` as well for those calls.

use std::ffi::{c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::smu_core::{self, READ_ALLOWLIST};
use crate::spd_core;

type Handle = *mut c_void;
type FnOpen = unsafe extern "system" fn(*mut Handle) -> i32;
type FnLoad = unsafe extern "system" fn(Handle, *const u8, usize) -> i32;
type FnExecute = unsafe extern "system" fn(Handle, *const i8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type FnClose = unsafe extern "system" fn(Handle) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn CreateMutexW(attrs: *mut c_void, initial_owner: i32, name: *const u16) -> *mut c_void;
    fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    fn ReleaseMutex(h: *mut c_void) -> i32;
}

const WAIT_OBJECT_0: u32 = 0;
const WAIT_ABANDONED: u32 = 0x80;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// PawnIO HRESULT -> the ZenStates/contract status names. PawnIO reports the module's NTSTATUS as
/// HRESULT_FROM_WIN32(RtlNtStatusToDosError(status)) (seen live: SMU 0xFD -> 0x8007054F); the HRESULT_FROM_NT forms are
/// accepted too.
pub fn hresult_status(hr: i32) -> String {
    let nt = (hr as u32) & !0x1000_0000; // FACILITY_NT_BIT
    match (hr, nt) {
        (0, _) => "OK".into(),
        (_, 0x8007_0057) => "UNKNOWN_CMD".into(),         // ERROR_INVALID_PARAMETER  <- STATUS_INVALID_INFO_CLASS <- SMU 0xFE
        (_, 0x8007_00AA) => "CMD_REJECTED_BUSY".into(),   // ERROR_BUSY               <- STATUS_DEVICE_BUSY        <- SMU 0xFC
        (_, 0x8007_054F) => "CMD_REJECTED_PREREQ".into(), // ERROR_INTERNAL_ERROR     <- STATUS_INTERNAL_ERROR     <- SMU 0xFD
        (_, 0x8007_001F) => "FAILED".into(),              // ERROR_GEN_FAILURE        <- STATUS_UNSUCCESSFUL       <- SMU 0xFF
        (_, 0x8007_01B1) => "NO_SUCH_DEVICE".into(),      // ERROR_DEVICE_NOT_CONNECTED <- STATUS_NO_SUCH_DEVICE (SMBus: no ACK, seen live for an empty DIMM slot)
        (_, 0x8007_0079) => "TIMEOUT".into(),             // ERROR_SEM_TIMEOUT        <- STATUS_IO_TIMEOUT
        (_, 0xC000_0003) => "UNKNOWN_CMD".into(),         // STATUS_INVALID_INFO_CLASS <- SMU 0xFE
        (_, 0x8000_0011) => "CMD_REJECTED_BUSY".into(),   // STATUS_DEVICE_BUSY        <- SMU 0xFC
        (_, 0xC000_00E5) => "CMD_REJECTED_PREREQ".into(), // STATUS_INTERNAL_ERROR     <- SMU 0xFD
        (_, 0xC000_0001) => "FAILED".into(),              // STATUS_UNSUCCESSFUL       <- SMU 0xFF
        (_, 0xC000_00B5) => "TIMEOUT".into(),             // STATUS_IO_TIMEOUT
        _ => format!("HRESULT_0x{:08X}", hr as u32),
    }
}

/// "98.82.0" from the firmware header word, as ZenStates-Core prints it.
pub fn smu_version_text(v: u32) -> String {
    format!("{}.{}.{}", (v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF)
}

/// Where the module blobs live: $CB_PAWNIO_MODULES, else `<benchd folder>\pawnio\`.
pub fn modules_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CB_PAWNIO_MODULES") {
        return PathBuf::from(d);
    }
    std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("pawnio"))).unwrap_or_else(|| PathBuf::from("pawnio"))
}

/// Global mutexes the module wants held: Access_PCI for the SMU/PCI/MSR modules; Access_SMBUS.HTP.Method (then Access_PCI,
/// since SmbusPIIX4 also reads PCI config) for the SMBus module. Nobody else nests them, so the fixed order cannot deadlock.
fn mutex_names(blob_name: &str) -> Vec<&'static str> {
    if blob_name.eq_ignore_ascii_case("SmbusPIIX4.bin") {
        vec!["Global\\Access_SMBUS.HTP.Method", "Global\\Access_PCI"]
    } else {
        vec!["Global\\Access_PCI"]
    }
}

struct Api {
    execute: FnExecute,
    close: FnClose,
}

pub struct PawnSmu {
    api: Api,
    handle: Handle,
    /// Global mutexes held around every module call, in this order.
    mutexes: Vec<*mut c_void>,
    lock: Mutex<()>,
}

// The handle and mutex are process-wide kernel objects; all use goes through `lock`.
unsafe impl Send for PawnSmu {}
unsafe impl Sync for PawnSmu {}

impl PawnSmu {
    /// Load PawnIOLib.dll, open the driver and load the RyzenSMU module from `modules`.
    pub fn open(modules: &Path) -> Result<Self, String> {
        Self::open_module(modules, "RyzenSMU.bin")
    }

    /// Same, with any module blob (e.g. AMDFamily17.bin for SMN reads).
    pub fn open_module(modules: &Path, blob_name: &str) -> Result<Self, String> {
        Self::open_with(modules, blob_name, mutex_names(blob_name).into_iter().map(String::from).collect())
    }

    /// Same, serialising on one named global mutex instead (the LpcIO module needs `Global\\Access_ISABUS.HTP.Method`).
    pub fn open_module_mutex(modules: &Path, blob_name: &str, mutex_name: &str) -> Result<Self, String> {
        Self::open_with(modules, blob_name, vec![mutex_name.to_string()])
    }

    fn open_with(modules: &Path, blob_name: &str, mutex_list: Vec<String>) -> Result<Self, String> {
        let dll_path = std::env::var("ProgramFiles").map(|p| format!("{p}\\PawnIO\\PawnIOLib.dll")).unwrap_or_else(|_| "PawnIOLib.dll".into());
        let lib = unsafe { LoadLibraryW(wide(&dll_path).as_ptr()) };
        let lib = if lib.is_null() { unsafe { LoadLibraryW(wide("PawnIOLib.dll").as_ptr()) } } else { lib };
        if lib.is_null() {
            return Err("PawnIO is not installed (PawnIOLib.dll not found)".into());
        }
        let sym = |n: &[u8]| -> Result<*mut c_void, String> {
            let p = unsafe { GetProcAddress(lib, n.as_ptr()) };
            if p.is_null() {
                Err(format!("PawnIOLib.dll has no {}", String::from_utf8_lossy(&n[..n.len() - 1])))
            } else {
                Ok(p)
            }
        };
        let open: FnOpen = unsafe { std::mem::transmute(sym(b"pawnio_open\0")?) };
        let load: FnLoad = unsafe { std::mem::transmute(sym(b"pawnio_load\0")?) };
        let api = Api { execute: unsafe { std::mem::transmute(sym(b"pawnio_execute\0")?) }, close: unsafe { std::mem::transmute(sym(b"pawnio_close\0")?) } };

        let blob_path = modules.join(blob_name);
        let blob = std::fs::read(&blob_path).map_err(|e| format!("cannot read {}: {e}", blob_path.display()))?;
        let mut handle: Handle = std::ptr::null_mut();
        let hr = unsafe { open(&mut handle) };
        if hr != 0 || handle.is_null() {
            return Err(format!("pawnio_open failed (HRESULT 0x{:08X}; benchd must run elevated)", hr as u32));
        }
        let hr = unsafe { load(handle, blob.as_ptr(), blob.len()) };
        if hr != 0 {
            unsafe { (api.close)(handle) };
            return Err(format!("loading {blob_name} failed (HRESULT 0x{:08X}; unsupported CPU or unsigned module)", hr as u32));
        }
        let mut mutexes = Vec::new();
        for name in &mutex_list {
            let m = unsafe { CreateMutexW(std::ptr::null_mut(), 0, wide(name).as_ptr()) };
            if m.is_null() {
                unsafe { (api.close)(handle) };
                return Err(format!("cannot open the {name} mutex"));
            }
            mutexes.push(m);
        }
        Ok(PawnSmu { api, handle, mutexes, lock: Mutex::new(()) })
    }

    /// One module call under the in-process lock and the module's global mutexes. Returns (HRESULT, out words written).
    pub(crate) fn exec(&self, name: &str, input: &[u64], out: &mut [u64]) -> Result<(i32, usize), String> {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut held: Vec<*mut c_void> = Vec::new();
        let release = |held: &[*mut c_void]| {
            for m in held.iter().rev() {
                unsafe { ReleaseMutex(*m) };
            }
        };
        for m in &self.mutexes {
            match unsafe { WaitForSingleObject(*m, 5000) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => held.push(*m),
                other => {
                    release(&held);
                    return Err(format!("global mutex busy (wait result {other})"));
                }
            }
        }
        let cname = match CString::new(name) {
            Ok(c) => c,
            Err(e) => {
                release(&held);
                return Err(e.to_string());
            }
        };
        let mut ret = 0usize;
        let hr = unsafe { (self.api.execute)(self.handle, cname.as_ptr(), input.as_ptr(), input.len(), out.as_mut_ptr(), out.len(), &mut ret) };
        release(&held);
        Ok((hr, ret))
    }

    /// One SMBus READ of an SPD5118 hub management register through SmbusPIIX4 (open this PawnSmu with
    /// `open_module(.., "SmbusPIIX4.bin")`). `word` = 16-bit read (low byte = the named register), else one byte. Only what
    /// `spd_core::smbus_xfer_allowed` passes; nothing here can write. `Err` = refused or the bus/mutex was unavailable;
    /// `Ok(Err(status))` = the module answered with a failure (e.g. no device at that address).
    pub fn smbus_read(&self, addr: u16, command: u8, word: bool) -> Result<Result<u16, String>, String> {
        let proto = if word { spd_core::PROTO_WORD_DATA } else { spd_core::PROTO_BYTE_DATA };
        if !spd_core::smbus_xfer_allowed(addr, spd_core::SMBUS_READ, command, proto) {
            return Err(format!("refused: SMBus read of 0x{addr:02X} register 0x{command:02X} is not on the read allowlist"));
        }
        let input = [addr as u64, spd_core::SMBUS_READ, command as u64, proto];
        let mut out = [0u64; 1];
        let (hr, _) = self.exec("ioctl_smbus_xfer", &input, &mut out)?;
        Ok(if hr == 0 { Ok(if word { out[0] as u16 } else { out[0] as u8 as u16 }) } else { Err(hresult_status(hr)) })
    }

    /// Send one allowlisted read message (same contract as the Linux `Smu::rsmu_read`).
    pub fn rsmu_read(&self, msg: u32, arg0: u32) -> Result<(String, [u32; 6]), String> {
        if !READ_ALLOWLIST.contains(&msg) {
            return Err(format!("refused: SMU message 0x{msg:02X} is not on the read allowlist"));
        }
        let input = [msg as u64, arg0 as u64, 0, 0, 0, 0, 0];
        let mut out = [0u64; 6];
        let (hr, _) = self.exec("ioctl_send_smu_command", &input, &mut out)?;
        let mut ans = [0u32; 6];
        for (a, o) in ans.iter_mut().zip(out) {
            *a = o as u32;
        }
        Ok((hresult_status(hr), ans))
    }

    /// One SMN dword through the AMDFamily17 module (open this PawnSmu with `open_module(.., "AMDFamily17.bin")`).
    /// Only the fuse addresses `smu_core::smn_read_allowed` names.
    pub fn smn_read(&self, addr: u32) -> Option<u32> {
        if !smu_core::smn_read_allowed(addr) {
            return None;
        }
        let mut out = [0u64; 1];
        matches!(self.exec("ioctl_read_smn", &[addr as u64], &mut out), Ok((0, _))).then_some(out[0] as u32)
    }

    /// One MSR on the CPU this thread runs on, through AMDFamily17 (pin the thread first for per-core MSRs). Only
    /// `smu_core::MSR_READ_ALLOWLIST`.
    pub fn msr_read(&self, msr: u32) -> Option<u64> {
        if !smu_core::MSR_READ_ALLOWLIST.contains(&msr) {
            return None;
        }
        let mut out = [0u64; 1];
        matches!(self.exec("ioctl_read_msr", &[msr as u64], &mut out), Ok((0, _))).then_some(out[0])
    }

    /// One Intel MSR on the CPU this thread runs on, through the IntelMSR module (open with `open_module(.., "IntelMSR.bin")`).
    /// Only `intel_core::INTEL_MSR_READ_ALLOWLIST`.
    pub fn msr_read_intel(&self, msr: u32) -> Option<u64> {
        if !crate::intel_core::INTEL_MSR_READ_ALLOWLIST.contains(&msr) {
            return None;
        }
        let mut out = [0u64; 1];
        matches!(self.exec("ioctl_read_msr", &[msr as u64], &mut out), Ok((0, _))).then_some(out[0])
    }

    pub fn smu_version(&self) -> Option<String> {
        let mut out = [0u64; 1];
        match self.exec("ioctl_get_smu_version", &[], &mut out) {
            Ok((0, _)) => Some(smu_version_text(out[0] as u32)),
            _ => None,
        }
    }

    /// The module's CodeName enum value (diagnostics).
    pub fn code_name(&self) -> Option<u64> {
        let mut out = [0u64; 1];
        matches!(self.exec("ioctl_get_code_name", &[], &mut out), Ok((0, _))).then_some(out[0])
    }

    /// (table version, table bytes): refresh the PM table, then read up to 4 KiB of it.
    pub fn pm_table(&self) -> Result<(u32, Vec<u8>), String> {
        let mut vb = [0u64; 2];
        let (hr, _) = self.exec("ioctl_resolve_pm_table", &[], &mut vb)?;
        if hr != 0 {
            return Err(format!("resolve_pm_table: {}", hresult_status(hr)));
        }
        let (hr, _) = self.exec("ioctl_update_pm_table", &[], &mut [])?;
        if hr != 0 {
            return Err(format!("update_pm_table: {}", hresult_status(hr)));
        }
        let mut words = vec![0u64; 512];
        let (hr, n) = self.exec("ioctl_read_pm_table", &[], &mut words)?;
        if hr != 0 {
            return Err(format!("read_pm_table: {}", hresult_status(hr)));
        }
        let n = if n == 0 { words.len() } else { n.min(words.len()) };
        Ok((vb[0] as u32, words[..n].iter().flat_map(|w| w.to_le_bytes()).collect()))
    }
}

impl PawnSmu {
    /// Hold all of this module's global mutexes (in order) across several `exec` calls: a Super I/O config-mode sequence
    /// must not be interleaved with another tool's. Windows mutexes are recursive for the owning thread, so `exec`
    /// inside is fine; call it from one thread only.
    pub(crate) fn hold(&self, ms: u32) -> Result<MutexHold, String> {
        let mut held = Vec::new();
        for m in &self.mutexes {
            match unsafe { WaitForSingleObject(*m, ms) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => held.push(*m),
                other => {
                    drop(MutexHold(held));
                    return Err(format!("global mutex busy (wait result {other})"));
                }
            }
        }
        Ok(MutexHold(held))
    }
}

/// Releases (in reverse order) the mutexes taken by `PawnSmu::hold`.
pub(crate) struct MutexHold(Vec<*mut c_void>);

impl Drop for MutexHold {
    fn drop(&mut self) {
        for m in self.0.iter().rev() {
            unsafe { ReleaseMutex(*m) };
        }
    }
}

impl Drop for PawnSmu {
    fn drop(&mut self) {
        unsafe { (self.api.close)(self.handle) };
    }
}

/// `benchd pm-dump <samples> <interval ms> <out.jsonl>`: read the SMU PM table `samples` times and write one JSON line per
/// read: `{"t": unix ms, "v": table version, "f": [every 4-byte word as f32]}`. Read only. For mapping a new table layout
/// (per-core VID / power) against HWiNFO sampled at the same time.
pub fn pm_dump(samples: u32, interval_ms: u64, out: &Path) -> Result<String, String> {
    use std::io::Write;
    let smu = PawnSmu::open(&modules_dir())?;
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?);
    let mut version = 0;
    for _ in 0..samples {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let (v, bytes) = smu.pm_table()?;
        version = v;
        let floats: Vec<f32> = bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let line = serde_json::json!({ "t": t as u64, "v": v, "f": floats });
        writeln!(f, "{line}").map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
    }
    Ok(format!("{samples} PM table reads (version 0x{version:06X}) written to {}\n", out.display()))
}

/// `benchd smu-probe`: open PawnIO and print what the SMU answers, read only. For bring-up on a new machine.
pub fn probe_report(cores: u32, ccds: u32) -> String {
    let mut r = String::new();
    let smu = match PawnSmu::open(&modules_dir()) {
        Ok(s) => s,
        Err(e) => return format!("PawnIO: {e}\n"),
    };
    r += &format!("PawnIO RyzenSMU loaded; code name {:?}; SMU version {:?}\n", smu.code_name(), smu.smu_version());
    let cn = smu_core::cpuid_family_model().and_then(|(f, m)| smu_core::code_name(f, m));
    r += &format!("CPUID: {:?} -> {cn:?}\n", smu_core::cpuid_family_model().map(|(f, m)| format!("family 0x{f:X} model 0x{m:X}")));
    let fuse_map = match (cn, PawnSmu::open_module(&modules_dir(), "AMDFamily17.bin")) {
        (Some(cn), Ok(amd)) => match smu_core::read_core_map(cn, &mut |a| amd.smn_read(a)) {
            Ok(m) => {
                r += &format!("core fuses: {:?} -> {} cores\n", m.iter().map(|(c, d)| format!("CCD{c} disabled {d:08b}")).collect::<Vec<_>>(), smu_core::fuse_core_count(&m));
                (smu_core::fuse_core_count(&m) == cores).then_some(m)
            }
            Err(e) => {
                r += &format!("core fuses: {e}\n");
                None
            }
        },
        (_, Err(e)) => {
            r += &format!("AMDFamily17: {e}\n");
            None
        }
        (None, _) => None,
    };
    match PawnSmu::open_module(&modules_dir(), "SmbusPIIX4.bin") {
        Err(e) => r += &format!("SmbusPIIX4: {e}\n"),
        Ok(bus) => {
            r += "SPD hubs (SMBus reads only):\n";
            for a in spd_core::HUB_ADDR_FIRST..=spd_core::HUB_ADDR_LAST {
                let ty = bus.smbus_read(a, spd_core::MR_TYPE, true);
                let line = match &ty {
                    Ok(Ok(w)) if spd_core::is_spd5118(*w) => {
                        let cap = bus.smbus_read(a, spd_core::MR_CAPABILITY, false);
                        let t = bus.smbus_read(a, spd_core::MR_TEMP, true);
                        format!("SPD5118 MR5 {cap:?} temp word {t:?} -> {:?} C", t.as_ref().ok().and_then(|x| x.as_ref().ok()).and_then(|w| spd_core::temp_from_word(*w)))
                    }
                    other => format!("{other:?}"),
                };
                r += &format!("  0x{a:02X} ({}): {line}\n", spd_core::dimm_slot_for_addr(a).unwrap_or("-"));
            }
        }
    }
    let mut co = Vec::new();
    for c in 0..cores {
        let mask = smu_core::core_mask(c, cores, ccds).or_else(|| fuse_map.as_ref().and_then(|m| smu_core::core_mask_from_fuses(c, m)));
        match mask {
            None => {
                r += &format!("CO: cannot address core {c} (no usable core-fuse map for {cores} cores)\n");
                break;
            }
            Some(m) => match smu.rsmu_read(smu_core::MSG_GET_DLDO_PSM_MARGIN, m) {
                Ok((st, a)) if st == "OK" => co.push(smu_core::decode_co(a[0]).map_or(format!("?0x{:X}", a[0]), |v| v.to_string())),
                Ok((st, _)) => co.push(st),
                Err(e) => co.push(e),
            },
        }
    }
    r += &format!("CO per core: [{}]\n", co.join(", "));
    match smu.rsmu_read(smu_core::MSG_GET_PBO_SCALAR, 0) {
        Ok((st, a)) => r += &format!("PBO scalar: {st} {:?}\n", smu_core::decode_scalar(a[0])),
        Err(e) => r += &format!("PBO scalar: {e}\n"),
    }
    match smu.rsmu_read(smu_core::MSG_GET_CURVE_SHAPER_MARGIN, 0) {
        Ok((st, a)) => r += &format!("Curve Shaper 0x84: {st} words {a:08X?}\n"),
        Err(e) => r += &format!("Curve Shaper 0x84: {e}\n"),
    }
    match smu.pm_table() {
        Ok((v, t)) => {
            r += &format!("PM table: version 0x{v:06X}, {} bytes read\n", t.len());
            for (id, label, unit, val) in smu_core::decode_pm(v, &t) {
                r += &format!("  {id:<10} {val:>9} {unit:<3}  {label}\n");
            }
        }
        Err(e) => r += &format!("PM table: {e}\n"),
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_and_version_mapping() {
        assert_eq!(hresult_status(0), "OK");
        assert_eq!(hresult_status((0xC000_0003u32 | 0x1000_0000) as i32), "UNKNOWN_CMD");
        assert_eq!(hresult_status((0xC000_00E5u32 | 0x1000_0000) as i32), "CMD_REJECTED_PREREQ");
        assert_eq!(hresult_status(0x8007_054Fu32 as i32), "CMD_REJECTED_PREREQ", "seen live on a 7500F for 0x84");
        assert_eq!(hresult_status(0x8007_0057u32 as i32), "UNKNOWN_CMD");
        assert_eq!(hresult_status(0x8007_01B1u32 as i32), "NO_SUCH_DEVICE");
        assert_eq!(smu_version_text(0x0062_5200), "98.82.0");
    }

    #[test]
    fn smbus_module_takes_the_smbus_mutex_first() {
        assert_eq!(mutex_names("SmbusPIIX4.bin"), ["Global\\Access_SMBUS.HTP.Method", "Global\\Access_PCI"]);
        assert_eq!(mutex_names("RyzenSMU.bin"), ["Global\\Access_PCI"]);
    }
}
