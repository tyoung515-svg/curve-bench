//! Intel sensors for the native Windows bridge (first target: MSI Claw 7 AI+, Core Ultra 7 258V Lunar Lake + Arc 140V).
//! Read-only through PawnIO's IntelMSR module (`intel_core::INTEL_MSR_READ_ALLOWLIST` only):
//!   per-core IA32_THERM_STATUS (this thread pinned to each core) -> cpu.core.<n>.temp (Tj,max - readout)
//!   IA32_PACKAGE_THERM_STATUS -> cpu.package.temp
//!   RAPL energy counters -> cpu.package_power, and the graphics plane (PP1) -> gpu.<i>.power of the integrated GPU
//!   IA32_APERF per thread -> effective clocks (done by win_bridge with `aperf()`)
//! Hybrid core type (CPUID 0x1A on each core) goes into the per-core labels: "Core 4 (E)".

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Instant;

use serde_json::{json, Value};

use crate::intel_core as ic;
use crate::win_pawnio::{modules_dir, PawnSmu};

#[repr(C)]
struct DisplayDeviceW {
    cb: u32,
    device_name: [u16; 32],
    device_string: [u16; 128],
    state_flags: u32,
    device_id: [u16; 128],
    device_key: [u16; 128],
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize;
}

#[link(name = "user32")]
extern "system" {
    fn EnumDisplayDevicesW(device: *const u16, index: u32, dd: *mut DisplayDeviceW, flags: u32) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, ty: *mut u32, data: *mut c_void, len: *mut u32) -> i32;
}

const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
const RRF_RT_REG_SZ: u32 = 0x2;

/// Display adapter names from the registry (the display class key), which works in any session, including a service or
/// an SSH logon where EnumDisplayDevices sees no desktop.
pub(crate) fn display_adapters_registry() -> Vec<String> {
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let mut out = Vec::new();
    for i in 0..16 {
        let sub = w(&format!("SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{i:04}"));
        let mut buf = [0u16; 256];
        let mut len = (buf.len() * 2) as u32;
        let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, sub.as_ptr(), w("DriverDesc").as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as *mut c_void, &mut len) };
        if rc != 0 {
            continue;
        }
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Names of the display adapters Windows enumerates (e.g. "Intel(R) Arc(TM) 140V GPU (16GB)"), deduplicated.
fn display_adapters() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in 0..16 {
        let mut dd = DisplayDeviceW { cb: std::mem::size_of::<DisplayDeviceW>() as u32, device_name: [0; 32], device_string: [0; 128], state_flags: 0, device_id: [0; 128], device_key: [0; 128] };
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) } == 0 {
            break;
        }
        let end = dd.device_string.iter().position(|c| *c == 0).unwrap_or(dd.device_string.len());
        let s = String::from_utf16_lossy(&dd.device_string[..end]).trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Run `f` on logical CPU `cpu` (this thread pinned there), restoring the old affinity.
fn on_cpu<T>(cpu: u32, f: impl FnOnce() -> T) -> Option<T> {
    let th = unsafe { GetCurrentThread() };
    let old = unsafe { SetThreadAffinityMask(th, 1usize << cpu) };
    if old == 0 {
        return None;
    }
    std::thread::yield_now();
    let r = f();
    unsafe { SetThreadAffinityMask(th, old) };
    Some(r)
}

#[derive(Default)]
struct Prev {
    pkg: Option<(u32, Instant)>,
    gfx: Option<(u32, Instant)>,
}

pub struct IntelSensors {
    msr: PawnSmu,
    tjmax: Option<f64>,
    unit_j: Option<f64>,
    /// "P" / "E" per physical core index (same order as the bridge's core groups)
    kinds: Vec<Option<&'static str>>,
    igpu: Option<String>,
    prev: Mutex<Prev>,
}

impl IntelSensors {
    pub fn open(cores: &[Vec<u32>]) -> Result<Self, String> {
        let msr = PawnSmu::open_module(&modules_dir(), "IntelMSR.bin")?;
        let tjmax = msr.msr_read_intel(ic::IA32_TEMPERATURE_TARGET).and_then(ic::tjmax);
        let unit_j = msr.msr_read_intel(ic::MSR_RAPL_POWER_UNIT).map(ic::rapl_energy_unit);
        let kinds = cores
            .iter()
            .map(|threads| {
                let t = *threads.first()?;
                #[allow(unused_unsafe)]
                on_cpu(t, || unsafe { core::arch::x86_64::__cpuid(0x1A) }.eax).and_then(ic::core_kind)
            })
            .collect();
        let igpu = display_adapters().into_iter().chain(display_adapters_registry()).find(|n| n.to_ascii_lowercase().contains("intel"));
        Ok(IntelSensors { msr, tjmax, unit_j, kinds, igpu, prev: Mutex::new(Prev::default()) })
    }

    /// "Core 4 (E)" style label suffix for hybrid parts.
    pub fn kind(&self, core: usize) -> Option<&'static str> {
        self.kinds.get(core).copied().flatten()
    }

    /// APERF of the CPU this thread runs on.
    pub fn aperf(&self) -> Option<u64> {
        self.msr.msr_read_intel(ic::IA32_APERF)
    }

    fn watts(prev: &mut Option<(u32, Instant)>, now: Instant, raw: Option<u64>, unit: f64) -> Option<f64> {
        let e = raw? as u32;
        let w = prev.and_then(|(e0, t0)| crate::smu_core::package_watts(e0, e, unit, now.duration_since(t0).as_secs_f64()));
        *prev = Some((e, now));
        w
    }

    /// Temperatures and power. `dev` tags CPU readings with the CPU name.
    pub fn readings(&self, cores: &[Vec<u32>], dev: &dyn Fn(Value) -> Value, gpu_index: usize) -> Vec<Value> {
        let mut out = Vec::new();
        let rd = |id: String, label: String, group: &str, unit: &str, v: f64| json!({ "id": id, "label": label, "group": group, "unit": unit, "value": v });
        if let Some(tj) = self.tjmax {
            if let Some(t) = self.msr.msr_read_intel(ic::IA32_PACKAGE_THERM_STATUS).and_then(|v| ic::therm_temp(v, tj)) {
                out.push(dev(rd("cpu.package.temp".into(), "CPU package".into(), "cpu", "C", t)));
            }
            for (n, threads) in cores.iter().enumerate() {
                let Some(&t0) = threads.first() else { continue };
                if let Some(t) = on_cpu(t0, || self.msr.msr_read_intel(ic::IA32_THERM_STATUS)).flatten().and_then(|v| ic::therm_temp(v, tj)) {
                    let label = match self.kind(n) { Some(k) => format!("Core {n} ({k})"), None => format!("Core {n}") };
                    let mut r = dev(rd(format!("cpu.core.{n}.temp"), label, "cores", "C", t));
                    r["core"] = json!(n);
                    out.push(r);
                }
            }
        }
        if let Some(unit) = self.unit_j {
            let now = Instant::now();
            let mut p = self.prev.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = Self::watts(&mut p.pkg, now, self.msr.msr_read_intel(ic::MSR_PKG_ENERGY_STATUS), unit) {
                out.push(dev(rd("cpu.package_power".into(), "CPU package power".into(), "cpu", "W", w)));
            }
            if let Some(w) = Self::watts(&mut p.gfx, now, self.msr.msr_read_intel(ic::MSR_PP1_ENERGY_STATUS), unit) {
                let mut r = rd(format!("gpu.{gpu_index}.power"), format!("GPU {gpu_index} power"), "gpu", "W", w);
                r["integrated"] = json!(true);
                r["device"] = json!(self.igpu.clone().unwrap_or_else(|| "Intel integrated graphics".into()));
                out.push(r);
            }
        }
        out
    }

    /// Diagnostics for `smu-probe`-style bring-up.
    pub fn report(&self, cores: &[Vec<u32>]) -> String {
        let reasons = self.msr.msr_read_intel(ic::MSR_PERF_LIMIT_REASONS).map(ic::limit_reasons);
        let kinds: BTreeMap<usize, &str> = (0..cores.len()).filter_map(|n| Some((n, self.kind(n)?))).collect();
        format!(
            "IntelMSR loaded; Tj,max {:?} C; RAPL unit {:?} J; core kinds {kinds:?}; iGPU {:?}; perf limit reasons {reasons:?}\n",
            self.tjmax, self.unit_j, self.igpu
        )
    }
}
