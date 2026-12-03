//! Intel GPU sensors (Arc, Xe iGPU) through Level Zero Sysman. Read-only.
//!
//! `ze_loader.dll` (installed with the Intel graphics driver, in System32) is loaded at runtime like PawnIOLib.dll; no Intel
//! driver = no readings, never an error. Sysman-only init: `zesInit(0)` (no ZES_ENABLE_SYSMAN environment needed), then
//! `zesDriverGet` / `zesDeviceGet`. Only `Get` / `Enum` calls exist here: `zesDeviceGetProperties`, `zesTemperatureGet
//! {Properties,State}`, `zesFrequencyGet{Properties,State}`, `zesEngineGet{Properties,Activity}`, `zesPowerGet{Properties,
//! EnergyCounter}`, `zesMemoryGet{Properties,State}`. No set / reset / overclock / scheduler / fan-control symbol is looked up.
//!
//! Struct layouts are copied from oneapi-src/level-zero `include/zes_api.h` / `ze_api.h` (stype + pNext first, enums are
//! u32, ze_bool_t is u8, ZES_STRING_PROPERTY_SIZE = 64, ZE_MAX_DEVICE_NAME = 256); `repr(C)` supplies the padding.
//!
//! Ids: gpu.<i>.temp (GPU or global sensor), mem_temp (memory sensor), core_clock / mem_clock (actual frequency of the GPU /
//! memory domain), usage (engine group "all", else render/compute, from the activeTime / timestamp delta), power (energy
//! counter delta), vram.used / vram.total (memory module in device-local memory). Anything Sysman does not answer is absent.
//! Integrated GPUs are listed first so they line up with the RAPL graphics-plane power reading `win_intel` emits (same
//! index); when Level Zero has a power domain its reading replaces the RAPL one.

use std::ffi::{c_void, CStr};
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::levelzero_core as lz;

type Handle = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

const ZE_RESULT_SUCCESS: i32 = 0;

// ---- struct layouts (zes_api.h / ze_api.h) ----

#[repr(C)]
struct ZeDeviceProperties {
    stype: u32,
    p_next: *mut c_void,
    device_type: u32,
    vendor_id: u32,
    device_id: u32,
    flags: u32,
    subdevice_id: u32,
    core_clock_rate: u32,
    max_mem_alloc_size: u64,
    max_hardware_contexts: u32,
    max_command_queue_priority: u32,
    num_threads_per_eu: u32,
    physical_eu_simd_width: u32,
    num_eus_per_subslice: u32,
    num_subslices_per_slice: u32,
    num_slices: u32,
    timer_resolution: u64,
    timestamp_valid_bits: u32,
    kernel_timestamp_valid_bits: u32,
    uuid: [u8; 16],
    name: [u8; 256],
}

#[repr(C)]
struct ZesDeviceProperties {
    stype: u32,
    p_next: *mut c_void,
    core: ZeDeviceProperties,
    num_subdevices: u32,
    serial_number: [u8; 64],
    board_number: [u8; 64],
    brand_name: [u8; 64],
    model_name: [u8; 64],
    vendor_name: [u8; 64],
    driver_version: [u8; 64],
}

#[repr(C)]
struct ZesTempProperties {
    stype: u32,
    p_next: *mut c_void,
    sensor: u32,
    on_subdevice: u8,
    subdevice_id: u32,
    max_temperature: f64,
    is_critical_supported: u8,
    is_threshold1_supported: u8,
    is_threshold2_supported: u8,
}

#[repr(C)]
struct ZesFreqProperties {
    stype: u32,
    p_next: *mut c_void,
    domain: u32,
    on_subdevice: u8,
    subdevice_id: u32,
    can_control: u8,
    is_throttle_event_supported: u8,
    min: f64,
    max: f64,
}

#[repr(C)]
struct ZesFreqState {
    stype: u32,
    p_next: *const c_void,
    current_voltage: f64,
    request: f64,
    tdp: f64,
    efficient: f64,
    actual: f64,
    throttle_reasons: u32,
}

#[repr(C)]
struct ZesEngineProperties {
    stype: u32,
    p_next: *mut c_void,
    group: u32,
    on_subdevice: u8,
    subdevice_id: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ZesEngineStats {
    active_time: u64,
    timestamp: u64,
}

#[repr(C)]
struct ZesPowerProperties {
    stype: u32,
    p_next: *mut c_void,
    on_subdevice: u8,
    subdevice_id: u32,
    can_control: u8,
    is_energy_threshold_supported: u8,
    default_limit: i32,
    min_limit: i32,
    max_limit: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ZesPowerEnergyCounter {
    energy: u64,
    timestamp: u64,
}

#[repr(C)]
struct ZesMemProperties {
    stype: u32,
    p_next: *mut c_void,
    mem_type: u32,
    on_subdevice: u8,
    subdevice_id: u32,
    location: u32,
    physical_size: u64,
    bus_width: i32,
    num_channels: i32,
}

#[repr(C)]
struct ZesMemState {
    stype: u32,
    p_next: *const c_void,
    health: u32,
    free: u64,
    size: u64,
}

fn zeroed<T>() -> T {
    // every struct above is plain old data (integers, floats, byte arrays, null-able raw pointers)
    unsafe { std::mem::zeroed() }
}

fn cstr(b: &[u8]) -> String {
    CStr::from_bytes_until_nul(b).map(|c| c.to_string_lossy().trim().to_string()).unwrap_or_default()
}

// ---- the loader's entry points ----

type FnInit = unsafe extern "C" fn(u32) -> i32;
type FnDriverGet = unsafe extern "C" fn(*mut u32, *mut Handle) -> i32;
type FnDeviceGet = unsafe extern "C" fn(Handle, *mut u32, *mut Handle) -> i32;
type FnEnum = unsafe extern "C" fn(Handle, *mut u32, *mut Handle) -> i32;
type FnGetProps<T> = unsafe extern "C" fn(Handle, *mut T) -> i32;

struct Api {
    driver_get: FnDriverGet,
    device_get: FnDeviceGet,
    device_props: FnGetProps<ZesDeviceProperties>,
    enum_temp: FnEnum,
    temp_props: FnGetProps<ZesTempProperties>,
    temp_state: FnGetProps<f64>,
    enum_freq: FnEnum,
    freq_props: FnGetProps<ZesFreqProperties>,
    freq_state: FnGetProps<ZesFreqState>,
    enum_engine: FnEnum,
    engine_props: FnGetProps<ZesEngineProperties>,
    engine_activity: FnGetProps<ZesEngineStats>,
    enum_power: FnEnum,
    power_props: FnGetProps<ZesPowerProperties>,
    power_energy: FnGetProps<ZesPowerEnergyCounter>,
    enum_mem: FnEnum,
    mem_props: FnGetProps<ZesMemProperties>,
    mem_state: FnGetProps<ZesMemState>,
}

impl Api {
    /// Load `ze_loader.dll` and resolve the read-only Sysman entry points; `zesInit(0)` has run when this returns.
    fn load() -> Result<Api, String> {
        let name: Vec<u16> = "ze_loader.dll".encode_utf16().chain(std::iter::once(0)).collect();
        let lib = unsafe { LoadLibraryW(name.as_ptr()) };
        if lib.is_null() {
            return Err("Level Zero is not installed (ze_loader.dll not found)".into());
        }
        let sym = |n: &str| -> Result<*mut c_void, String> {
            let c = format!("{n}\0");
            let p = unsafe { GetProcAddress(lib, c.as_ptr()) };
            if p.is_null() {
                Err(format!("ze_loader.dll has no {n}"))
            } else {
                Ok(p)
            }
        };
        // SAFETY: each symbol is cast to the signature documented in zes_api.h for that name.
        unsafe {
            let init: FnInit = std::mem::transmute(sym("zesInit")?);
            let api = Api {
                driver_get: std::mem::transmute(sym("zesDriverGet")?),
                device_get: std::mem::transmute(sym("zesDeviceGet")?),
                device_props: std::mem::transmute(sym("zesDeviceGetProperties")?),
                enum_temp: std::mem::transmute(sym("zesDeviceEnumTemperatureSensors")?),
                temp_props: std::mem::transmute(sym("zesTemperatureGetProperties")?),
                temp_state: std::mem::transmute(sym("zesTemperatureGetState")?),
                enum_freq: std::mem::transmute(sym("zesDeviceEnumFrequencyDomains")?),
                freq_props: std::mem::transmute(sym("zesFrequencyGetProperties")?),
                freq_state: std::mem::transmute(sym("zesFrequencyGetState")?),
                enum_engine: std::mem::transmute(sym("zesDeviceEnumEngineGroups")?),
                engine_props: std::mem::transmute(sym("zesEngineGetProperties")?),
                engine_activity: std::mem::transmute(sym("zesEngineGetActivity")?),
                enum_power: std::mem::transmute(sym("zesDeviceEnumPowerDomains")?),
                power_props: std::mem::transmute(sym("zesPowerGetProperties")?),
                power_energy: std::mem::transmute(sym("zesPowerGetEnergyCounter")?),
                enum_mem: std::mem::transmute(sym("zesDeviceEnumMemoryModules")?),
                mem_props: std::mem::transmute(sym("zesMemoryGetProperties")?),
                mem_state: std::mem::transmute(sym("zesMemoryGetState")?),
            };
            let rc = init(0);
            if rc != ZE_RESULT_SUCCESS {
                return Err(format!("zesInit failed (ze_result_t 0x{:08X})", rc as u32));
            }
            Ok(api)
        }
    }
}

/// `zesDevice*Enum*`-style two-call enumeration.
unsafe fn enum_handles(f: FnEnum, dev: Handle) -> Vec<Handle> {
    let mut n = 0u32;
    if f(dev, &mut n, null_mut()) != ZE_RESULT_SUCCESS || n == 0 {
        return Vec::new();
    }
    let mut v: Vec<Handle> = vec![null_mut(); n as usize];
    if f(dev, &mut n, v.as_mut_ptr()) != ZE_RESULT_SUCCESS {
        return Vec::new();
    }
    v.truncate(n as usize);
    v.retain(|h| !h.is_null());
    v
}

// ---- discovered devices ----

struct Dev {
    name: String,
    integrated: bool,
    temps: Vec<(u32, Handle)>,
    freqs: Vec<(u32, Handle)>,
    engines: Vec<(u32, Handle)>,
    powers: Vec<Handle>,
    /// device-local memory modules: (handle, physicalSize)
    mems: Vec<(Handle, u64)>,
    /// previous samples for the delta readings, parallel to `engines` / `powers`
    prev_engine: Vec<Option<ZesEngineStats>>,
    prev_power: Vec<Option<ZesPowerEnergyCounter>>,
}

pub struct LevelZero {
    api: Api,
    devs: Mutex<Vec<Dev>>,
}

// Handles are opaque driver objects; Level Zero's query calls are thread safe and all mutable state is behind the Mutex.
unsafe impl Send for LevelZero {}
unsafe impl Sync for LevelZero {}

impl LevelZero {
    pub fn open() -> Result<LevelZero, String> {
        let api = Api::load()?;
        let devs = unsafe { discover(&api) };
        if devs.is_empty() {
            return Err("Level Zero Sysman found no GPU".into());
        }
        Ok(LevelZero { api, devs: Mutex::new(devs) })
    }

    pub fn count(&self) -> usize {
        self.devs.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Contract readings for every Intel GPU, indexed from `base` (the NVIDIA card count). Integrated GPUs come first.
    pub fn readings(&self, base: usize) -> Vec<Value> {
        let mut devs = self.devs.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (k, d) in devs.iter_mut().enumerate() {
            unsafe { sample(&self.api, base + k, d, &mut out) };
        }
        out
    }

    /// Bring-up text for `benchd lz-probe`.
    pub fn report(&self) -> String {
        let devs = self.devs.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = String::new();
        for (k, d) in devs.iter().enumerate() {
            s += &format!(
                "gpu {k}: {:?} integrated={} temps={:?} freqs={:?} engines={:?} powers={} mems={:?}\n",
                d.name,
                d.integrated,
                d.temps.iter().map(|t| t.0).collect::<Vec<_>>(),
                d.freqs.iter().map(|t| t.0).collect::<Vec<_>>(),
                d.engines.iter().map(|t| t.0).collect::<Vec<_>>(),
                d.powers.len(),
                d.mems.iter().map(|m| m.1).collect::<Vec<_>>(),
            );
        }
        s
    }
}

unsafe fn discover(api: &Api) -> Vec<Dev> {
    let mut n = 0u32;
    if (api.driver_get)(&mut n, null_mut()) != ZE_RESULT_SUCCESS || n == 0 {
        return Vec::new();
    }
    let mut drivers: Vec<Handle> = vec![null_mut(); n as usize];
    if (api.driver_get)(&mut n, drivers.as_mut_ptr()) != ZE_RESULT_SUCCESS {
        return Vec::new();
    }
    drivers.truncate(n as usize);
    let mut devs = Vec::new();
    for drv in drivers {
        let mut m = 0u32;
        if (api.device_get)(drv, &mut m, null_mut()) != ZE_RESULT_SUCCESS || m == 0 {
            continue;
        }
        let mut handles: Vec<Handle> = vec![null_mut(); m as usize];
        if (api.device_get)(drv, &mut m, handles.as_mut_ptr()) != ZE_RESULT_SUCCESS {
            continue;
        }
        handles.truncate(m as usize);
        for h in handles.into_iter().filter(|h| !h.is_null()) {
            let mut p: ZesDeviceProperties = zeroed();
            p.stype = lz::STYPE_DEVICE_PROPERTIES;
            p.core.stype = lz::ZE_STYPE_DEVICE_PROPERTIES;
            if (api.device_props)(h, &mut p) != ZE_RESULT_SUCCESS || !lz::is_gpu_type(p.core.device_type) {
                continue;
            }
            let mut name = cstr(&p.core.name);
            if name.is_empty() {
                name = format!("{} {}", cstr(&p.brand_name), cstr(&p.model_name)).trim().to_string();
            }
            // Sysman names new parts "Intel(R) Graphics [0x64a0]"; Windows has the marketing name ("Intel(R) Arc(TM) 140V GPU
            // (16GB)"). Use it when it is the only Intel display adapter, so the match is unambiguous.
            if name.is_empty() || (name.starts_with("Intel(R) Graphics [") && p.core.vendor_id == 0x8086) {
                let intel: Vec<String> = crate::win_intel::display_adapters_registry().into_iter().filter(|n| n.to_ascii_lowercase().contains("intel")).collect();
                name = if intel.len() == 1 { intel[0].clone() } else if name.is_empty() { "Intel GPU".into() } else { name };
            }
            let mut temps = Vec::new();
            for t in enum_handles(api.enum_temp, h) {
                let mut tp: ZesTempProperties = zeroed();
                tp.stype = lz::STYPE_TEMP_PROPERTIES;
                if (api.temp_props)(t, &mut tp) == ZE_RESULT_SUCCESS {
                    temps.push((tp.sensor, t));
                }
            }
            let mut freqs = Vec::new();
            for f in enum_handles(api.enum_freq, h) {
                let mut fp: ZesFreqProperties = zeroed();
                fp.stype = lz::STYPE_FREQ_PROPERTIES;
                if (api.freq_props)(f, &mut fp) == ZE_RESULT_SUCCESS {
                    freqs.push((fp.domain, f));
                }
            }
            let mut engines = Vec::new();
            for e in enum_handles(api.enum_engine, h) {
                let mut ep: ZesEngineProperties = zeroed();
                ep.stype = lz::STYPE_ENGINE_PROPERTIES;
                if (api.engine_props)(e, &mut ep) == ZE_RESULT_SUCCESS {
                    engines.push((ep.group, e));
                }
            }
            // power domains of the whole device (sub-device domains of a multi-tile card are skipped)
            let mut powers = Vec::new();
            for w in enum_handles(api.enum_power, h) {
                let mut pp: ZesPowerProperties = zeroed();
                pp.stype = lz::STYPE_POWER_PROPERTIES;
                if (api.power_props)(w, &mut pp) == ZE_RESULT_SUCCESS && pp.on_subdevice == 0 {
                    powers.push(w);
                }
            }
            let mut mems = Vec::new();
            for mm in enum_handles(api.enum_mem, h) {
                let mut mp: ZesMemProperties = zeroed();
                mp.stype = lz::STYPE_MEM_PROPERTIES;
                if (api.mem_props)(mm, &mut mp) == ZE_RESULT_SUCCESS && mp.location == lz::MEM_LOC_DEVICE {
                    mems.push((mm, mp.physical_size));
                }
            }
            let (ne, np) = (engines.len(), powers.len());
            devs.push(Dev {
                name,
                integrated: p.core.flags & lz::ZE_DEVICE_FLAG_INTEGRATED != 0,
                temps,
                freqs,
                engines,
                powers,
                mems,
                prev_engine: vec![None; ne],
                prev_power: vec![None; np],
            });
        }
    }
    // integrated first (stable): lines up with win_intel's RAPL graphics-plane reading at the first Intel index
    devs.sort_by_key(|d| !d.integrated);
    devs
}

unsafe fn sample(api: &Api, idx: usize, d: &mut Dev, out: &mut Vec<Value>) {
    let mut push = |key: &str, label: &str, unit: &str, v: f64| {
        let mut r = json!({ "id": format!("gpu.{idx}.{key}"), "label": format!("GPU {idx} {label}"), "group": "gpu", "unit": unit, "value": v, "device": d.name, "source": "levelzero" });
        if d.integrated {
            r["integrated"] = json!(true);
        }
        out.push(r);
    };

    let temps: Vec<(u32, f64)> = d
        .temps
        .iter()
        .filter_map(|(ty, h)| {
            let mut t = 0f64;
            ((api.temp_state)(*h, &mut t) == ZE_RESULT_SUCCESS).then_some((*ty, t))
        })
        .collect();
    let (gpu_t, mem_t) = lz::pick_temps(&temps);
    if let Some(t) = gpu_t {
        push("temp", "temperature", "C", t);
    }
    if let Some(t) = mem_t {
        push("mem_temp", "memory temperature", "C", t);
    }

    let freqs: Vec<(u32, f64)> = d
        .freqs
        .iter()
        .filter_map(|(dom, h)| {
            let mut s: ZesFreqState = zeroed();
            s.stype = lz::STYPE_FREQ_STATE;
            ((api.freq_state)(*h, &mut s) == ZE_RESULT_SUCCESS).then_some((*dom, s.actual))
        })
        .collect();
    let (core, mem) = lz::pick_clocks(&freqs);
    if let Some(v) = core {
        push("core_clock", "core clock", "MHz", v);
    }
    if let Some(v) = mem {
        push("mem_clock", "memory clock", "MHz", v);
    }

    let mut groups = Vec::new();
    for (i, (grp, h)) in d.engines.iter().enumerate() {
        let mut s = ZesEngineStats::default();
        if (api.engine_activity)(*h, &mut s) != ZE_RESULT_SUCCESS {
            continue;
        }
        let u = d.prev_engine[i].and_then(|p| lz::usage_pct(p.active_time, p.timestamp, s.active_time, s.timestamp));
        d.prev_engine[i] = Some(s);
        groups.push((*grp, u));
    }
    if let Some(u) = lz::pick_usage(&groups) {
        push("usage", "usage", "%", u);
    }

    let mut watts = None;
    for (i, h) in d.powers.iter().enumerate() {
        let mut s = ZesPowerEnergyCounter::default();
        if (api.power_energy)(*h, &mut s) != ZE_RESULT_SUCCESS {
            continue;
        }
        let w = d.prev_power[i].and_then(|p| lz::watts(p.energy, p.timestamp, s.energy, s.timestamp));
        d.prev_power[i] = Some(s);
        watts = watts.or(w);
    }
    if let Some(w) = watts {
        push("power", "power", "W", w);
    }

    for (h, physical) in d.mems.iter().take(1) {
        let mut s: ZesMemState = zeroed();
        s.stype = lz::STYPE_MEM_STATE;
        if (api.mem_state)(*h, &mut s) == ZE_RESULT_SUCCESS {
            if let Some((used, total)) = lz::vram(*physical, s.size, s.free) {
                push("vram.used", "VRAM used", "bytes", used as f64);
                push("vram.total", "VRAM total", "bytes", total as f64);
            }
        }
    }
}

static GLOBAL: OnceLock<Result<LevelZero, String>> = OnceLock::new();

/// The process-wide Level Zero session (opened on first use). `Err` carries why there are no readings.
pub fn global() -> &'static Result<LevelZero, String> {
    GLOBAL.get_or_init(LevelZero::open)
}

/// Readings of every Intel GPU Level Zero sees, `gpu.<base + k>.*`; empty when there is no Intel driver.
pub fn readings(base: usize) -> Vec<Value> {
    global().as_ref().map(|l| l.readings(base)).unwrap_or_default()
}
