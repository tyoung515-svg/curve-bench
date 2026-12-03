//! Windows hardware bridge in benchd itself (plan step 4): replaces cb-bridge's ZenStates-Core / LibreHardwareMonitor path
//! with our own code over PawnIO, like `linux_bridge` does over the Linux kernel. Read-only; no write command exists.
//!
//! Sources (all through `win_pawnio`, which holds the global Access_PCI mutex around every driver call):
//!   SMU (RyzenSMU module)      hello / probe / co_read / pbo_read, PM table -> mem.fclk/uclk/mclk, cpu.vsoc/vmisc
//!   SMN (AMDFamily17 module)   cpu.tctl (THM_TCON_CUR_TMP), cpu.ccd<k>.temp, core fuses (6-core CCDs)
//!   MSR (AMDFamily17 module)   cpu.package_power (energy counter), per-thread APERF -> cpu.core.<n>.eff_clock (source "msr")
//!   Windows                    per-thread usage (NtQuerySystemInformation), cores (GetLogicalProcessorInformation), RAM
//!   NVML (nvml.dll)            gpu.<i>.* for NVIDIA cards (shared with Linux, `gpu_nvml`)
//!   Storage IOCTLs             drive.<i>.temp / read_total / write_total (`win_drives`, no driver, no admin, query-only)
//!   SMBus (SmbusPIIX4 module)  mem.dimm.<slot>.temp from the DDR5 SPD5118 hubs (`spd_core`: SMBus READS only, never a write)
//!   Super I/O (LpcIO module)   fan.<key>.rpm / .duty, cpu.vcore, cpu.vsoc (only when the PM table has none), board.{mb,vrm,chipset}.temp
//!                              for boards with a profile in `superio_core::PROFILES` (read only, see `win_lpcio`); boards
//!                              without a profile are not probed at all (CB_SIO_PROBE=1 forces detection for bring-up)
//! Not here yet (the optional cb-bridge plug-in fills them when installed, see `merged_bridge`): board fans/voltages on
//! boards without a Super I/O profile, the AMD iGPU, per-core VID.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::backends::{BridgeCmd, BridgeError, BridgeStatus, HwBridge};
use crate::gpu_nvml::NvGpu;
use crate::smu_core::{self, CodeName};
use crate::win_drives::WinDrives;
use crate::spd_core;
use crate::win_lpcio::LpcIo;
use crate::win_pawnio::{modules_dir, PawnSmu};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcPerf {
    idle: i64,
    kernel: i64, // includes idle
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupt_count: u32,
}

#[repr(C)]
struct LogicalProcInfo {
    mask: usize,
    relationship: u32,
    _union: [u64; 2],
}

#[repr(C)]
struct MemStatusEx {
    length: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page: u64,
    avail_page: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_ext_virtual: u64,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(class: u32, info: *mut c_void, len: u32, ret_len: *mut u32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize;
    fn GetLogicalProcessorInformation(buf: *mut LogicalProcInfo, len: *mut u32) -> i32;
    fn GlobalMemoryStatusEx(buf: *mut MemStatusEx) -> i32;
}

/// (busy, total) 100 ns ticks per logical CPU.
fn proc_times(n: usize) -> Option<Vec<(u64, u64)>> {
    let mut buf = vec![ProcPerf::default(); n];
    let len = (std::mem::size_of::<ProcPerf>() * n) as u32;
    let mut ret = 0u32;
    let st = unsafe { NtQuerySystemInformation(8, buf.as_mut_ptr() as *mut c_void, len, &mut ret) };
    if st != 0 {
        return None;
    }
    Some(buf.iter().map(|p| ((p.kernel + p.user - p.idle).max(0) as u64, (p.kernel + p.user).max(0) as u64)).collect())
}

/// Physical cores as lists of logical CPUs (SMT siblings), in the OS's order.
pub fn core_groups() -> Vec<Vec<u32>> {
    let mut len = 0u32;
    unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len) };
    let n = len as usize / std::mem::size_of::<LogicalProcInfo>();
    if n == 0 {
        return Vec::new();
    }
    let mut buf: Vec<LogicalProcInfo> = (0..n).map(|_| LogicalProcInfo { mask: 0, relationship: 0, _union: [0; 2] }).collect();
    if unsafe { GetLogicalProcessorInformation(buf.as_mut_ptr(), &mut len) } == 0 {
        return Vec::new();
    }
    buf.iter()
        .filter(|i| i.relationship == 0) // RelationProcessorCore
        .map(|i| (0..usize::BITS).filter(|b| i.mask & (1usize << b) != 0).collect())
        .collect()
}

fn ram() -> Option<(f64, f64)> {
    let mut m = MemStatusEx { length: std::mem::size_of::<MemStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page: 0, avail_page: 0, total_virtual: 0, avail_virtual: 0, avail_ext_virtual: 0 };
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then(|| ((m.total_phys - m.avail_phys) as f64, m.total_phys as f64))
}

fn reading(id: String, label: String, group: &str, unit: &str, value: f64) -> Value {
    json!({ "id": id, "label": label, "group": group, "unit": unit, "value": value })
}

fn with(mut r: Value, k: &str, v: Value) -> Value {
    r[k] = v;
    r
}

/// One per-core PM-table value as a reading; only the VID carries `source` (CONTRACTS: source is set on clocks and VIDs).
fn pm_core_reading((core, tail, label, unit, val): (u32, &str, &str, &str, f64)) -> Value {
    let r = with(reading(format!("cpu.core.{core}.{tail}"), format!("Core {core} {label}"), "cores", unit, val), "core", json!(core));
    if tail == "vid" { with(r, "source", json!("pm_table")) } else { r }
}

#[derive(Default)]
struct Prev {
    times: Option<(Vec<(u64, u64)>, Instant)>,
    aperf: BTreeMap<u32, (u64, Instant)>,
    energy: Option<(u32, Instant)>,
}

struct Inner {
    smu: Result<PawnSmu, String>,
    amd: Result<PawnSmu, String>,
    smbus: Result<PawnSmu, String>,
    /// SPD5118 hub addresses found on the first successful scan (`None` until then; a busy bus is retried).
    dimm_hubs: Mutex<Option<Vec<u16>>>,
    cn: Option<CodeName>,
    cores: Vec<Vec<u32>>,
    nv: NvGpu,
    drives: WinDrives,
    sio: Result<LpcIo, String>,
    prev: Mutex<Prev>,
    fuse_map: OnceLock<Option<Vec<(u32, u32)>>>,
    energy_unit: Option<f64>,
    /// Intel CPUs: temperatures / RAPL / APERF through PawnIO's IntelMSR module (win_intel). `None` on AMD.
    intel: Option<crate::win_intel::IntelSensors>,
    intel_err: Option<String>,
}

pub struct WinBridge {
    inner: Arc<Inner>,
}

impl WinBridge {
    pub fn new() -> Self {
        let dir = modules_dir();
        let is_intel = crate::intel_core::is_intel();
        let cores = core_groups();
        let (smu, amd) = if is_intel {
            let no = || Err("Unsupported: this is an Intel CPU (Curve Optimizer, PBO and the SMU are AMD features)".to_string());
            (no(), no())
        } else {
            (PawnSmu::open(&dir), PawnSmu::open_module(&dir, "AMDFamily17.bin"))
        };
        let (intel, intel_err) = if is_intel {
            match crate::win_intel::IntelSensors::open(&cores) {
                Ok(i) => (Some(i), None),
                Err(e) => {
                    crate::log_warn!("PawnIO IntelMSR: {e}");
                    (None, Some(e))
                }
            }
        } else {
            (None, None)
        };
        if !is_intel {
            if let Err(e) = &smu {
                crate::log_warn!("PawnIO RyzenSMU: {e}");
            }
            if let Err(e) = &amd {
                crate::log_warn!("PawnIO AMDFamily17: {e}");
            }
        }
        // AMD chipsets only (PIIX4-style SMBus); Intel mobile parts like the Claw have soldered LPDDR5X without SPD hubs
        let smbus = if is_intel { Err("SMBus DIMM sensors: AMD chipsets only".to_string()) } else { PawnSmu::open_module(&dir, "SmbusPIIX4.bin") };
        if let Err(e) = &smbus {
            crate::log_warn!("PawnIO SmbusPIIX4 (no DIMM temperatures): {e}");
        }
        let board = crate::sysinfo::board_from_registry().map(|b| b.model).unwrap_or_default();
        // Super I/O detection writes the standard config-mode bytes to 0x2E/0x4E: only on boards with a known profile, never
        // on a laptop/handheld whose EC may sit on those ports (CB_SIO_PROBE=1 forces it for bring-up on a new desktop board).
        let sio = if crate::superio_core::profile_for(&board).is_some() || std::env::var("CB_SIO_PROBE").is_ok_and(|v| v == "1") {
            LpcIo::open(&board)
        } else {
            Err(format!("no Super I/O profile for board {board:?}; ports not probed"))
        };
        match &sio {
            Ok(io) => crate::log_info!("Super I/O: {} (hwmon base 0x{:04X}), board profile: {}", io.chip_name(), io.detected.ec_base, io.profile.map_or("none (no Super I/O readings)", |p| p.board)),
            Err(e) => crate::log_warn!("PawnIO LpcIO: {e}"),
        }
        let energy_unit = amd.as_ref().ok().and_then(|a| a.msr_read(smu_core::MSR_PWR_UNIT)).map(smu_core::energy_unit_j);
        let cn = smu_core::cpuid_family_model().and_then(|(f, m)| smu_core::code_name(f, m));
        WinBridge {
            inner: Arc::new(Inner { smu, amd, smbus, dimm_hubs: Mutex::new(None), cn, cores, nv: NvGpu::new(), drives: WinDrives::new(), sio, prev: Mutex::new(Prev::default()), fuse_map: OnceLock::new(), energy_unit, intel, intel_err }),
        }
    }

    async fn blocking<T: Send + 'static>(&self, f: impl FnOnce(&Inner) -> T + Send + 'static) -> Result<T, BridgeError> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || f(&inner)).await.map_err(|e| BridgeError::Command { error: format!("bridge task failed: {e}"), status: None })
    }
}

impl Default for WinBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl Inner {
    fn fuse_map(&self) -> Option<&Vec<(u32, u32)>> {
        self.fuse_map
            .get_or_init(|| {
                let (cn, amd) = (self.cn?, self.amd.as_ref().ok()?);
                smu_core::read_core_map(cn, &mut |a| amd.smn_read(a)).ok()
            })
            .as_ref()
    }

    fn core_mask(&self, core: u32) -> Option<u32> {
        let map = self.fuse_map()?;
        (smu_core::fuse_core_count(map) == self.cores.len() as u32).then(|| smu_core::core_mask_from_fuses(core, map)).flatten()
    }

    fn smu(&self) -> Result<&PawnSmu, BridgeError> {
        self.smu.as_ref().map_err(|e| BridgeError::Command { error: format!("Unsupported: {e}"), status: Some("NO_DRIVER".into()) })
    }

    fn hello(&self) -> Value {
        json!({
            "bridge_version": "win-pawnio/0.1",
            "cpu_name": smu_core::cpuid_brand().unwrap_or_else(|| "unknown".into()),
            "codename": match self.cn {
                Some(CodeName::Raphael) => "Raphael",
                Some(CodeName::GraniteRidge) => "GraniteRidge",
                None => smu_core::cpuid_family_model().filter(|_| self.intel.is_some()).map_or("unknown", |(f, m)| crate::intel_core::codename(f, m)),
            },
            "cores": self.cores.len(),
            "ccds": self.fuse_map().map(|m| m.len()).unwrap_or(0),
            "smu_version": self.smu.as_ref().ok().and_then(|s| s.smu_version()).unwrap_or_default(),
            "pawnio": if self.smu.is_ok() || self.intel.is_some() { "ok" } else { "missing" },
            "superio": self.sio.as_ref().map(|s| s.chip_name()).unwrap_or_else(|e| e.clone()),
        })
    }

    fn probe(&self) -> Value {
        let Ok(smu) = &self.smu else {
            return json!({ "co_read": false, "pbo_read": false, "shaper_read": false, "statuses": {} });
        };
        let mut statuses = serde_json::Map::new();
        let mut run = |name: &str, msg: u32, arg0: u32| -> bool {
            let st = smu.rsmu_read(msg, arg0).map(|(s, _)| s).unwrap_or_else(|e| format!("ERROR: {e}"));
            let ok = st == "OK";
            statuses.insert(name.into(), json!(st));
            ok
        };
        let co = match self.core_mask(0) {
            Some(m) => run("GetDldoPsmMargin", smu_core::MSG_GET_DLDO_PSM_MARGIN, m),
            None => false,
        };
        let pbo = run("GetPBOScalar", smu_core::MSG_GET_PBO_SCALAR, 0);
        if run("GetAllCurveShaperMargins", smu_core::MSG_GET_CURVE_SHAPER_MARGIN, 0) {
            statuses.insert("GetAllCurveShaperMargins".into(), json!("OK, but there is no verified Curve Shaper decode yet"));
        }
        json!({ "co_read": co, "pbo_read": pbo, "shaper_read": false, "statuses": statuses })
    }

    fn co_read(&self) -> Result<Value, BridgeError> {
        let smu = self.smu()?;
        let mut co = Vec::new();
        for c in 0..self.cores.len() as u32 {
            let m = self.core_mask(c).ok_or_else(|| BridgeError::Command { error: format!("Unsupported: cannot address core {c}: no usable core-fuse map"), status: None })?;
            let (st, a) = smu.rsmu_read(smu_core::MSG_GET_DLDO_PSM_MARGIN, m).map_err(|e| BridgeError::Command { error: e, status: None })?;
            if st != "OK" {
                return Err(BridgeError::Command { error: format!("Unsupported: SMU GetDldoPsmMargin answered {st} for core {c}"), status: Some(st) });
            }
            co.push(smu_core::decode_co(a[0]).ok_or_else(|| BridgeError::Command { error: format!("Curve Optimizer value out of range for core {c}: raw 0x{:08X}", a[0]), status: Some(st) })?);
        }
        Ok(json!({ "co": co }))
    }

    fn pbo_read(&self) -> Result<Value, BridgeError> {
        let (st, a) = self.smu()?.rsmu_read(smu_core::MSG_GET_PBO_SCALAR, 0).map_err(|e| BridgeError::Command { error: e, status: None })?;
        if st != "OK" {
            return Err(BridgeError::Command { error: format!("Unsupported: GetPBOScalar answered {st}"), status: Some(st) });
        }
        Ok(json!({ "ppt_w": null, "tdc_a": null, "edc_a": null, "scalar": smu_core::decode_scalar(a[0]), "tctl_max_c": null, "boost_override_mhz": null }))
    }

    /// APERF of each logical CPU, read with this thread pinned to it (MSRs are per CPU). Restores the old affinity.
    /// `read` reads APERF on the current CPU (AMD: AMDFamily17's APERF_RO; Intel: IntelMSR's IA32_APERF).
    fn aperf_all(&self, read: &dyn Fn() -> Option<u64>) -> BTreeMap<u32, u64> {
        let mut out = BTreeMap::new();
        let th = unsafe { GetCurrentThread() };
        let mut old = 0usize;
        for t in self.cores.iter().flatten() {
            let prev = unsafe { SetThreadAffinityMask(th, 1usize << t) };
            if prev == 0 {
                continue;
            }
            if old == 0 {
                old = prev;
            }
            std::thread::yield_now(); // make sure the scheduler moved us
            if let Some(a) = read() {
                out.insert(*t, a);
            }
        }
        if old != 0 {
            unsafe { SetThreadAffinityMask(th, old) };
        }
        out
    }

    /// DDR5 DIMM temperatures from the SPD5118 hubs, SMBus reads only. The hubs are scanned once (retried while the bus is
    /// unusable); a DIMM that does not answer is simply absent.
    fn dimm_temps(&self) -> Vec<Value> {
        let Ok(bus) = &self.smbus else { return Vec::new() };
        let mut rd = |a: u16, c: u8, word: bool| bus.smbus_read(a, c, word);
        let mut hubs = self.dimm_hubs.lock().unwrap_or_else(|e| e.into_inner());
        if hubs.is_none() {
            *hubs = spd_core::discover_hubs(&mut rd);
            if let Some(h) = hubs.as_ref() {
                crate::log_info!("SPD5118 hubs with a temperature sensor: {}", h.iter().map(|a| format!("0x{a:02X}")).collect::<Vec<_>>().join(", "));
            }
        }
        let Some(h) = hubs.as_ref() else { return Vec::new() };
        spd_core::read_temps(h, &mut rd)
            .into_iter()
            .map(|(slot, c)| with(reading(format!("mem.dimm.{slot}.temp"), format!("DIMM {slot}"), "mem", "C", c), "source", json!("spd5118")))
            .collect()
    }

    fn sensors(&self) -> Vec<Value> {
        let mut out = Vec::new();
        let cpu = smu_core::cpuid_brand();
        let dev = |r: Value| match &cpu { Some(n) => with(r, "device", json!(n)), None => r };
        let now = Instant::now();
        let mut prev = self.prev.lock().unwrap_or_else(|e| e.into_inner());

        if let Ok(amd) = &self.amd {
            // temperatures over SMN
            if let Some(raw) = amd.smn_read(smu_core::THM_TCON_CUR_TMP) {
                out.push(dev(reading("cpu.tctl".into(), "CPU Tctl".into(), "cpu", "C", smu_core::tctl_from_raw(raw))));
            }
            for k in 0..8u32 {
                if let Some(t) = amd.smn_read(smu_core::CCD_TEMP_BASE + 4 * k).and_then(smu_core::ccd_temp_from_raw) {
                    out.push(dev(reading(format!("cpu.ccd{k}.temp"), format!("CPU CCD{} (Tdie)", k + 1), "cpu", "C", t)));
                }
            }
            // package power from the energy counter
            if let (Some(unit), Some(e)) = (self.energy_unit, amd.msr_read(smu_core::MSR_PKG_ENERGY_STAT)) {
                let e = e as u32;
                if let Some((e0, t0)) = prev.energy {
                    if let Some(w) = smu_core::package_watts(e0, e, unit, now.duration_since(t0).as_secs_f64()) {
                        out.push(dev(reading("cpu.package_power".into(), "CPU package power".into(), "cpu", "W", w)));
                    }
                }
                // a read too soon after the last one keeps the older baseline, so the next read still has a usable interval
                if prev.energy.is_none_or(|(_, t0)| !smu_core::too_soon(t0, now)) {
                    prev.energy = Some((e, now));
                }
            }
        }

        // usage per thread -> per core (busier thread), usage_min, effective clock of the busier thread
        let n_logical = self.cores.iter().flatten().max().map_or(0, |m| *m as usize + 1);
        if let Some(times) = proc_times(n_logical) {
            let (old_times, times_at) = match prev.times.take() {
                Some((t, at)) => (Some(t), Some(at)),
                None => (None, None),
            };
            let busy = |t: u32| -> Option<f64> {
                let (b0, t0) = old_times.as_ref()?.get(t as usize).copied()?;
                let (b1, t1) = times.get(t as usize).copied()?;
                (t1 > t0).then(|| ((b1.saturating_sub(b0)) as f64 * 100.0 / (t1 - t0) as f64).clamp(0.0, 100.0))
            };
            let aperf = match (&self.intel, &self.amd) {
                (Some(i), _) => self.aperf_all(&|| i.aperf()),
                (None, Ok(a)) => self.aperf_all(&|| a.msr_read(smu_core::MSR_APERF_RO)),
                _ => BTreeMap::new(),
            };
            let mut eff = BTreeMap::new();
            for (t, a) in &aperf {
                if let Some((a0, t0)) = prev.aperf.get(t) {
                    let secs = now.duration_since(*t0).as_secs_f64();
                    if secs > 0.05 && a >= a0 {
                        eff.insert(*t, (a - a0) as f64 / secs / 1e6);
                    }
                }
                if prev.aperf.get(t).is_none_or(|(a0, t0)| !smu_core::too_soon(*t0, now) || a < a0) {
                    prev.aperf.insert(*t, (*a, now));
                }
            }
            let all: Vec<f64> = (0..n_logical as u32).filter_map(busy).collect();
            if !all.is_empty() {
                out.push(dev(reading("cpu.usage".into(), "CPU usage".into(), "cpu", "%", all.iter().sum::<f64>() / all.len() as f64)));
            }
            for (n, threads) in self.cores.iter().enumerate() {
                let per: Vec<(u32, f64)> = threads.iter().filter_map(|t| Some((*t, busy(*t)?))).collect();
                let Some(&(busier, u)) = per.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
                out.push(dev(with(reading(format!("cpu.core.{n}.usage"), format!("Core {n} usage"), "cores", "%", u), "core", json!(n))));
                if per.len() > 1 {
                    let umin = per.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                    out.push(dev(with(reading(format!("cpu.core.{n}.usage_min"), format!("Core {n} usage (less busy thread)"), "cores", "%", umin), "core", json!(n))));
                }
                if let Some(mhz) = eff.get(&busier).filter(|m| **m < 10_000.0) {
                    let r = with(reading(format!("cpu.core.{n}.eff_clock"), format!("Core {n} effective"), "cores", "MHz", *mhz), "core", json!(n));
                    out.push(dev(with(r, "source", json!("msr"))));
                }
            }
            prev.times = match (old_times, times_at) {
                (Some(old), Some(at)) if smu_core::too_soon(at, now) => Some((old, at)),
                _ => Some((times, now)),
            };
        }
        drop(prev);

        // PM table: fabric / memory clocks, SoC / MISC
        if let Ok((v, t)) = self.smu.as_ref().map_err(|_| ()).and_then(|s| s.pm_table().map_err(|_| ())) {
            for (id, label, unit, val) in smu_core::decode_pm(v, &t) {
                let group = if id.starts_with("mem.") { "mem" } else { "cpu" };
                let r = with(reading(id.into(), label.into(), group, unit, val), "source", json!("pm_table"));
                out.push(if group == "cpu" { dev(r) } else { r });
            }
            out.extend(smu_core::decode_pm_cores(v, &t, self.fuse_map().map(|m| m.as_slice()), self.cores.len()).into_iter().map(|c| dev(pm_core_reading(c))));
        }

        out.extend(self.dimm_temps());
        // Intel: per-core + package temperatures, package power, integrated-GPU power (after any NVIDIA cards)
        if let Some(i) = &self.intel {
            out.extend(i.readings(&self.cores, &dev, self.nv.count()));
        }
        // Intel GPUs through Level Zero Sysman (after any NVIDIA cards); its power replaces the RAPL graphics-plane reading
        let lz = crate::win_levelzero::readings(self.nv.count());
        out.retain(|r| !lz.iter().any(|n| n["id"] == r["id"]));
        out.extend(lz);

        // Super I/O: board fans, Vcore, board temperatures (read only; only boards with a profile)
        if let Ok(io) = &self.sio {
            let have: std::collections::HashSet<String> = out.iter().filter_map(|r| r["id"].as_str().map(str::to_string)).collect();
            out.extend(io.readings(&have));
        }

        if let Some((used, total)) = ram() {
            out.push(reading("mem.ram.used".into(), "RAM used".into(), "mem", "bytes", used));
            out.push(reading("mem.ram.total".into(), "RAM total".into(), "mem", "bytes", total));
        }
        for i in 0..self.nv.count() {
            out.extend(self.nv.readings(i));
        }
        out.extend(self.drives.readings());
        out
    }
}

#[async_trait]
impl HwBridge for WinBridge {
    async fn call(&self, cmd: BridgeCmd, _args: Value) -> Result<Value, BridgeError> {
        match cmd {
            BridgeCmd::Hello => self.blocking(|i| i.hello()).await,
            BridgeCmd::Probe => self.blocking(|i| i.probe()).await,
            BridgeCmd::Sensors => self.blocking(|i| json!({ "readings": i.sensors() })).await,
            BridgeCmd::CoRead => self.blocking(|i| i.co_read()).await?,
            BridgeCmd::PboRead => self.blocking(|i| i.pbo_read()).await?,
            BridgeCmd::ShaperRead => Err(BridgeError::Command { error: "Unsupported: no verified Curve Shaper decode in the native bridge".into(), status: Some("NO_DATA".into()) }),
            BridgeCmd::Status => {
                let intel = crate::intel_core::is_intel();
                let ok = if intel { self.inner.intel.is_some() } else { self.inner.smu.is_ok() && self.inner.amd.is_ok() };
                let detail = if intel { self.inner.intel_err.clone() } else { self.inner.smu.as_ref().err().or(self.inner.amd.as_ref().err()).cloned() };
                Ok(json!({
                    "pawnio": if ok { "ok" } else if detail.as_deref().is_some_and(|d| d.contains("not installed")) { "missing" } else { "error" },
                    "pawnio_detail": detail,
                    "driver": if intel { "pawnio-intel" } else { "pawnio-native" },
                    "hwinfo": { "state": "off", "poll_age_s": null, "running": null, "was_ok": false, "reason": "the native bridge does not read HWiNFO; the optional cb-bridge plug-in does" }
                }))
            }
        }
    }

    fn status(&self) -> BridgeStatus {
        BridgeStatus::Up
    }
}
