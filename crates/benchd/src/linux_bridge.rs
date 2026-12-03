//! Linux hardware bridge: the read-only sensor source that stands in for `cb-bridge.exe` on Linux.
//!
//! Everything comes from files the kernel already exposes, so no helper process and no driver install:
//!   k10temp hwmon          cpu.tctl, cpu.ccd<k>.temp
//!   powercap RAPL          cpu.package_power (energy counter; root-only on current kernels, absent otherwise)
//!   /proc/stat + topology  cpu.usage, cpu.core.<n>.usage (busier of the core's threads)
//!   cpufreq                cpu.core.<n>.clock
//!   /proc/meminfo          mem.ram.used, mem.ram.total
//!   spd5118 hwmon          mem.dimm.<slot>.temp
//!   nvidia-smi             gpu.<i>.* for NVIDIA cards
//!   amdgpu sysfs + hwmon   gpu.<i>.* for AMD GPUs (the Ryzen iGPU is marked `integrated`)
//!   nvme hwmon             drive.<i>.temp
//!   nct6775 hwmon          fan.<key>.rpm / .duty, cpu.vcore, board.mb.temp (Nuvoton Super-I/O; only for boards with a
//!                          profile in `NCT_PROFILES`, today the ROG STRIX X870-F, same ids as the Windows bridge's profile)
//!
//! Not available here yet: SMU reads (CO / PBO / curve shaper need the ryzen_smu kernel module), core VIDs, vsoc/vmisc/vddio,
//! effective clocks, VRM / chipset temperatures. Those readings are simply absent, never 0, and `probe`
//! reports the SMU capabilities as false. Fans, vcore and the motherboard temperature need the `nct6775` kernel module
//! (not autoloaded on every distro; without it they are absent too). Like the Windows bridge there is no write command of any kind.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::backends::{BridgeCmd, BridgeError, BridgeStatus, HwBridge};
use crate::gpu_nvml::NvGpu;
use crate::linux_smu::{self, Smu};

pub const BRIDGE_VERSION: &str = "linux-sysfs/0.1";
const SMU_REASON: &str = "SMU reads need the ryzen_smu kernel module (/sys/kernel/ryzen_smu_drv), which is not loaded";

/// One reading in the contract shape. `device` / `integrated` are the optional 0.2 fields; v1 readers ignore them.
fn reading(id: String, label: String, group: &str, unit: &str, value: f64) -> Value {
    json!({ "id": id, "label": label, "group": group, "unit": unit, "value": value })
}

fn with(mut r: Value, key: &str, v: Value) -> Value {
    r[key] = v;
    r
}

// ====================================================================================================
// Pure parsers (unit tested below)
// ====================================================================================================

/// `/proc/stat` cpu lines -> (name, busy jiffies, total jiffies). `name` is "cpu" for the aggregate line, else "cpu<N>".
pub fn parse_proc_stat(text: &str) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut f = line.split_whitespace();
        let Some(name) = f.next() else { continue };
        if !name.starts_with("cpu") {
            continue;
        }
        let v: Vec<u64> = f.filter_map(|x| x.parse().ok()).collect();
        if v.len() < 4 {
            continue;
        }
        // user nice system idle iowait irq softirq steal (guest columns are already inside user/nice)
        let idle = v[3] + v.get(4).copied().unwrap_or(0);
        let total: u64 = v.iter().take(8).sum();
        out.push((name.to_string(), total.saturating_sub(idle), total));
    }
    out
}

/// Busy % between two samples of the same counter; `None` when no time passed.
pub fn busy_pct(prev: (u64, u64), now: (u64, u64)) -> Option<f64> {
    let dt = now.1.checked_sub(prev.1)?;
    if dt == 0 {
        return None;
    }
    let db = now.0.saturating_sub(prev.0);
    Some((db as f64 * 100.0 / dt as f64).clamp(0.0, 100.0))
}

/// `/proc/meminfo` -> (used, total) bytes, with used = MemTotal - MemAvailable.
pub fn parse_meminfo(text: &str) -> Option<(f64, f64)> {
    let kb = |key: &str| -> Option<f64> {
        text.lines().find_map(|l| l.strip_prefix(key)?.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
    };
    let total = kb("MemTotal:")? * 1024.0;
    let avail = kb("MemAvailable:")? * 1024.0;
    Some((total - avail, total))
}

/// A sibling list like "0,16" or "0-1" -> its first CPU number.
pub fn first_cpu(list: &str) -> Option<u32> {
    list.trim().split([',', '-']).next()?.trim().parse().ok()
}

/// Logical CPUs grouped into physical cores: `(logical cpu, first cpu of its sibling list)` pairs ->
/// core index n (ordered by first sibling) -> the logical CPUs of that core.
pub fn group_cores(pairs: &[(u32, u32)]) -> Vec<Vec<u32>> {
    let mut by_first: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &(cpu, first) in pairs {
        by_first.entry(first).or_default().push(cpu);
    }
    by_first.into_values().map(|mut v| { v.sort_unstable(); v }).collect()
}

pub use crate::spd_core::dimm_slot_for_addr;

/// k10temp label -> sensor id: "Tctl" -> cpu.tctl, "TccdN" (1-based) -> cpu.ccd<N-1>.temp.
pub fn k10temp_id(label: &str) -> Option<String> {
    let label = label.trim();
    if label == "Tctl" {
        return Some("cpu.tctl".into());
    }
    let n: u32 = label.strip_prefix("Tccd")?.parse().ok()?;
    n.checked_sub(1).map(|k| format!("cpu.ccd{k}.temp"))
}

/// One `nvidia-smi --query-gpu=name,temperature.gpu,power.draw,utilization.gpu,memory.used,memory.total
/// --format=csv,noheader,nounits` line -> readings for gpu.<index>. Fields nvidia-smi cannot read ("[N/A]") are skipped.
pub fn nvidia_line(index: usize, line: &str) -> Vec<Value> {
    let f: Vec<&str> = line.split(',').map(str::trim).collect();
    if f.len() < 6 {
        return Vec::new();
    }
    let name = f[0].to_string();
    let num = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
    let mut out = Vec::new();
    let mut push = |key: &str, label: &str, unit: &str, v: Option<f64>| {
        if let Some(v) = v {
            let r = reading(format!("gpu.{index}.{key}"), format!("GPU {index} {label}"), "gpu", unit, v);
            out.push(with(r, "device", json!(name)));
        }
    };
    push("temp", "temperature", "C", num(f[1]));
    push("power", "power", "W", num(f[2]));
    push("usage", "usage", "%", num(f[3]));
    push("vram.used", "VRAM used", "bytes", num(f[4]).map(|m| m * 1024.0 * 1024.0));
    push("vram.total", "VRAM total", "bytes", num(f[5]).map(|m| m * 1024.0 * 1024.0));
    out
}

// ====================================================================================================
// sysfs helpers
// ====================================================================================================

// ---- Nuvoton Super-I/O (nct6775 driver) -------------------------------------------------------------

/// Which Super-I/O inputs mean what on one board. Everything here was checked against the Windows bridge's profile
/// (`bridge/boards/*.json`, LibreHardwareMonitor index N = hwmon index N-1 for voltages; fan and temp numbers are the same).
pub struct NctProfile {
    /// `/sys/class/dmi/id/board_name`
    pub board: &'static str,
    /// fan header N (hwmon `fanN_input` / `pwmN`) -> (contract key, label)
    pub fans: &'static [(u32, &'static str, &'static str)],
    /// hwmon `tempN_label` -> contract id, label
    pub temps: &'static [(&'static str, &'static str, &'static str)],
    /// hwmon `inN_input` (mV) -> contract id, label
    pub volts: &'static [(u32, &'static str, &'static str)],
}

/// ROG STRIX X870-F GAMING WIFI (NCT6799D). Fan headers: same assignment as `bridge/boards/asus-rog-strix-x870-f.json`
/// (CPU = fan2 and AIO pump = fan7 verified against HWiNFO; cha4 = fan5 / cha5 = fan6 is HWiNFO's order, NOT confirmed,
/// both headers read the same rpm). SYSTIN is the Windows "Temperature #2" = HWiNFO "Motherboard" (30 C vs 32 C seen).
///
/// Deliberately absent (unverified, so skipped rather than mislabelled): `cpu.vsoc`, `cpu.vmisc`, `cpu.vddio`. The unlabelled
/// inputs in6 (1.064 V), in13 (1.136 V), in14 (1.224 V) are candidates, but nothing ties them to a rail. `board.vrm.temp`
/// and `board.chipset.temp` have no Super-I/O source on this board (PCH_* temps read 0, AUXTIN2 floats at ~90 C).
pub static NCT_PROFILES: &[NctProfile] = &[NctProfile {
    board: "ROG STRIX X870-F GAMING WIFI",
    fans: &[(2, "cpu", "CPU fan"), (5, "cha4", "Chassis fan 4"), (6, "cha5", "Chassis fan 5"), (7, "pump", "AIO pump")],
    temps: &[("SYSTIN", "board.mb.temp", "Motherboard")],
    // in0 is the first Super-I/O voltage, the one LibreHardwareMonitor calls "Vcore" (1.112 V on Windows, 1.144 V here at idle).
    // It is the Super-I/O view of Vcore, not the SVI telemetry: the Windows bridge labels it the same way.
    volts: &[(0, "cpu.vcore", "Vcore (Super I/O)")],
}];

pub fn nct_profile(board_name: &str) -> Option<&'static NctProfile> {
    NCT_PROFILES.iter().find(|p| p.board == board_name.trim())
}

/// nct6775-family hwmon names (`nct6775`, `nct6796`, `nct6799`, ...).
pub fn is_nct_name(name: &str) -> bool {
    name.strip_prefix("nct67").is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
}

/// pwmN (0..=255) -> duty percent. Anything outside the register range is not a duty.
pub fn pwm_to_duty(raw: f64) -> Option<f64> {
    (raw.is_finite() && (0.0..=255.0).contains(&raw)).then(|| (raw * 100.0 / 255.0 * 1000.0).round() / 1000.0)
}

/// One snapshot of the Super-I/O hwmon, raw sysfs units; a missing/unreadable file is simply absent.
#[derive(Default)]
pub struct NctRaw {
    pub fan_rpm: BTreeMap<u32, f64>,
    pub pwm: BTreeMap<u32, f64>,
    pub in_mv: BTreeMap<u32, f64>,
    /// (label, milli-degC)
    pub temps_milli: Vec<(String, f64)>,
}

/// Profile + raw snapshot -> contract readings. Absent or implausible inputs produce no reading, never 0.
pub fn nct_readings(profile: &NctProfile, raw: &NctRaw) -> Vec<Value> {
    let mut out = Vec::new();
    for &(n, key, label) in profile.fans {
        // A header with no fan reads 0 rpm; the profile only names headers that have one, so 0 is reported (a stalled fan matters).
        if let Some(&rpm) = raw.fan_rpm.get(&n).filter(|v| v.is_finite() && (0.0..=30000.0).contains(*v)) {
            out.push(reading(format!("fan.{key}.rpm"), label.into(), "fans", "rpm", rpm.round()));
        }
        if let Some(d) = raw.pwm.get(&n).and_then(|&v| pwm_to_duty(v)) {
            out.push(reading(format!("fan.{key}.duty"), format!("{label} duty"), "fans", "%", d));
        }
    }
    for &(n, id, label) in profile.volts {
        // plausible logic-rail range only: a floating/dead input must not become a voltage
        if let Some(v) = raw.in_mv.get(&n).map(|mv| mv / 1000.0).filter(|v| (0.2..=2.5).contains(v)) {
            out.push(reading(id.into(), label.into(), "volt", "V", (v * 1000.0).round() / 1000.0));
        }
    }
    for &(lab, id, label) in profile.temps {
        if let Some(c) = raw.temps_milli.iter().find(|(l, _)| l == lab).map(|(_, m)| m / 1000.0).filter(|c| (-20.0..=150.0).contains(c) && *c != 0.0) {
            out.push(reading(id.into(), label.into(), "board", "C", c));
        }
    }
    out
}

fn read_nct_raw(dir: &Path) -> NctRaw {
    let mut raw = NctRaw::default();
    for n in 1..=7u32 {
        if let Some(v) = read_f64(dir.join(format!("fan{n}_input"))) {
            raw.fan_rpm.insert(n, v);
        }
        if let Some(v) = read_f64(dir.join(format!("pwm{n}"))) {
            raw.pwm.insert(n, v);
        }
    }
    for n in 0..=17u32 {
        if let Some(v) = read_f64(dir.join(format!("in{n}_input"))) {
            raw.in_mv.insert(n, v);
        }
    }
    for n in 1..=16 {
        if let (Some(m), Some(l)) = (read_f64(dir.join(format!("temp{n}_input"))), read_trim(dir.join(format!("temp{n}_label")))) {
            raw.temps_milli.push((l, m));
        }
    }
    raw
}

fn read_trim(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn read_f64(p: impl AsRef<Path>) -> Option<f64> {
    read_trim(p)?.parse().ok()
}

fn hwmons() -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir("/sys/class/hwmon")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((read_trim(e.path().join("name"))?, e.path())))
        .collect();
    v.sort_by(|a, b| a.1.cmp(&b.1));
    v
}

/// `tempN_input` files of one hwmon dir, with their labels: (label or "", °C).
fn hwmon_temps(dir: &Path) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    for n in 1..=16 {
        if let Some(milli) = read_f64(dir.join(format!("temp{n}_input"))) {
            out.push((read_trim(dir.join(format!("temp{n}_label"))).unwrap_or_default(), milli / 1000.0));
        }
    }
    out
}

fn cpu_name() -> Option<String> {
    let t = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    t.lines().find_map(|l| l.strip_prefix("model name").and_then(|r| r.split(':').nth(1)).map(|s| s.trim().to_string()))
}

/// AMD family/model -> codename, for the parts this project targets. Anything else stays "unknown".
fn codename() -> &'static str {
    let Ok(t) = std::fs::read_to_string("/proc/cpuinfo") else { return "unknown" };
    let field = |k: &str| t.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.split(':').nth(1)).and_then(|s| s.trim().parse::<u32>().ok()));
    match (field("cpu family"), field("model\t")) {
        (Some(0x19), Some(0x61)) => "Raphael",
        (Some(0x1a), Some(m)) if (0x40..=0x4f).contains(&m) => "GraniteRidge",
        _ => "unknown",
    }
}

fn core_groups() -> Vec<Vec<u32>> {
    let mut pairs = Vec::new();
    for e in std::fs::read_dir("/sys/devices/system/cpu").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(n) = name.strip_prefix("cpu").and_then(|s| s.parse::<u32>().ok()) else { continue };
        // An offline CPU has no topology/ and would show up as a bogus extra core. (cpu0 has no `online` file.)
        if read_trim(e.path().join("online")).as_deref() == Some("0") {
            continue;
        }
        let first = read_trim(e.path().join("topology/thread_siblings_list")).as_deref().and_then(first_cpu).unwrap_or(n);
        pairs.push((n, first));
    }
    group_cores(&pairs)
}

/// APERF (MSR 0xE8) of logical CPU `cpu`, read through the msr driver. Root only.
fn read_aperf(cpu: u32) -> Option<u64> {
    use std::os::unix::fs::FileExt;
    let f = std::fs::File::open(format!("/dev/cpu/{cpu}/msr")).ok()?;
    let mut b = [0u8; 8];
    f.read_exact_at(&mut b, 0xE8).ok()?;
    Some(u64::from_le_bytes(b))
}

/// Effective MHz over an interval from two APERF counts; `None` for a too-short interval or a counter that went backwards.
pub fn eff_mhz(a0: u64, a1: u64, secs: f64) -> Option<f64> {
    (secs > 0.05 && a1 >= a0).then(|| (a1 - a0) as f64 / secs / 1e6).filter(|m| *m < 10_000.0)
}

fn pm_table_readings(cpu_dev: &dyn Fn(Value) -> Value, fuse_map: Option<&[(u32, u32)]>, n_cores: usize) -> Vec<Value> {
    let dir = Path::new(linux_smu::DRV_DIR);
    let Ok(v) = std::fs::read(dir.join("pm_table_version")) else { return Vec::new() };
    let Some(version) = v.get(..4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else { return Vec::new() };
    let Ok(table) = std::fs::read(dir.join("pm_table")) else { return Vec::new() };
    let mut out: Vec<Value> = crate::smu_core::decode_pm(version, &table)
        .into_iter()
        .map(|(id, label, unit, val)| {
            let group = if id.starts_with("mem.") { "mem" } else { "cpu" };
            let r = with(reading(id.into(), label.into(), group, unit, val), "source", json!("pm_table"));
            if group == "cpu" { cpu_dev(r) } else { r }
        })
        .collect();
    out.extend(crate::smu_core::decode_pm_cores(version, &table, fuse_map, n_cores).into_iter().map(|c| cpu_dev(pm_core_reading(c))));
    out
}

/// One per-core PM-table value as a reading; only the VID carries `source` (CONTRACTS: source is set on clocks and VIDs).
fn pm_core_reading((core, tail, label, unit, val): (u32, &str, &str, &str, f64)) -> Value {
    let r = with(reading(format!("cpu.core.{core}.{tail}"), format!("Core {core} {label}"), "cores", unit, val), "core", json!(core));
    if tail == "vid" { with(r, "source", json!("pm_table")) } else { r }
}

/// I2C address of a hwmon device whose `device` link ends in "<bus>-00XX".
fn i2c_addr(hwmon_dir: &Path) -> Option<u16> {
    let target = std::fs::canonicalize(hwmon_dir.join("device")).ok()?;
    let leaf = target.file_name()?.to_string_lossy().to_string();
    u16::from_str_radix(leaf.rsplit('-').next()?, 16).ok()
}

// ====================================================================================================
// The bridge
// ====================================================================================================

#[derive(Default)]
struct Prev {
    stat: BTreeMap<String, (u64, u64)>,
    /// When `stat` was taken (a read too soon after it keeps it as the baseline).
    stat_at: Option<Instant>,
    /// APERF per logical CPU at the last poll (effective clock = delta / time).
    aperf: BTreeMap<u32, (u64, Instant)>,
    rapl: Option<(u64, Instant)>,
}

struct Inner {
    cores: Vec<Vec<u32>>,
    prev: Mutex<Prev>,
    smu: Smu,
    nv: NvGpu,
    /// Core-fuse map (physical CCD, disabled slots), read on first use for CPUs with fewer than 8 cores per CCD.
    fuse_map: std::sync::OnceLock<Option<Vec<(u32, u32)>>>,
}

pub struct LinuxBridge {
    // Shared so the sysfs reads can run on a blocking thread (spawn_blocking needs 'static).
    inner: Arc<Inner>,
}

/// NVIDIA cards the kernel driver knows about. A directory listing, so it works even when nvidia-smi is slow or
/// failing: the GPU numbering must not shift (gpu.0 = the RTX) just because one query timed out.
fn nvidia_gpu_count() -> usize {
    std::fs::read_dir("/proc/driver/nvidia/gpus").map(|d| d.flatten().count()).unwrap_or(0)
}

impl Default for LinuxBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxBridge {
    pub fn new() -> Self {
        LinuxBridge { inner: Arc::new(Inner { cores: core_groups(), prev: Mutex::new(Prev::default()), smu: Smu::new(), nv: NvGpu::new(), fuse_map: std::sync::OnceLock::new() }) }
    }

    /// Run blocking SMU work on a blocking thread.
    async fn smu<T: Send + 'static>(&self, f: impl FnOnce(&Inner) -> T + Send + 'static) -> Result<T, BridgeError> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || f(&inner))
            .await
            .map_err(|e| BridgeError::Command { error: format!("SMU task failed: {e}"), status: None })
    }

    /// SMU core mask for logical core `core`: plain arithmetic when every CCD has 8 cores, else the core-fuse map
    /// (read once, and only trusted when it describes exactly the OS's core count).
    fn core_mask(inner: &Inner, core: u32) -> Option<u32> {
        let cores = inner.cores.len() as u32;
        if let Some(m) = linux_smu::core_mask(core, cores, Self::ccds()) {
            return Some(m);
        }
        crate::smu_core::core_mask_from_fuses(core, Self::fuse_map(inner)?)
    }

    /// The core-fuse map, read once; only kept when it describes exactly the OS's core count.
    fn fuse_map(inner: &Inner) -> Option<&Vec<(u32, u32)>> {
        let cores = inner.cores.len() as u32;
        inner
            .fuse_map
            .get_or_init(|| {
                let cn = crate::smu_core::cpuid_family_model().and_then(|(f, m)| crate::smu_core::code_name(f, m))?;
                let map = crate::smu_core::read_core_map(cn, &mut |a| inner.smu.smn_read(a)).ok()?;
                (crate::smu_core::fuse_core_count(&map) == cores).then_some(map)
            })
            .as_ref()
    }

    /// Per-core CO through GetDldoPsmMargin. Any core that does not answer OK fails the whole read (never a partial list).
    fn co_read(inner: &Inner) -> Result<Value, BridgeError> {
        let cores = inner.cores.len() as u32;
        let mut co = Vec::with_capacity(cores as usize);
        for c in 0..cores {
            let mask = Self::core_mask(inner, c).ok_or_else(|| BridgeError::Command {
                error: format!("Unsupported: cannot address core {c} ({cores} cores, {} CCDs): no usable core-fuse map", Self::ccds()),
                status: None,
            })?;
            let (st, a) = inner.smu.rsmu_read(linux_smu::MSG_GET_DLDO_PSM_MARGIN, mask).map_err(|e| BridgeError::Command { error: e, status: None })?;
            if st != "OK" {
                return Err(BridgeError::Command { error: format!("Unsupported: SMU GetDldoPsmMargin answered {st} for core {c}"), status: Some(st) });
            }
            let v = linux_smu::decode_co(a[0]).ok_or_else(|| BridgeError::Command {
                error: format!("Curve Optimizer value out of range for core {c}: raw 0x{:08X}", a[0]),
                status: Some(st.clone()),
            })?;
            co.push(v);
        }
        Ok(json!({ "co": co }))
    }

    /// PBO: the scalar from GetPBOScalar. PPT/TDC/EDC/Tctl limits and the boost override stay null, as on Windows: the
    /// PM-table layout for Granite Ridge is unverified, and a guessed limit must not be shown as a fact.
    fn pbo_read(inner: &Inner) -> Result<Value, BridgeError> {
        let (st, a) = inner.smu.rsmu_read(linux_smu::MSG_GET_PBO_SCALAR, 0).map_err(|e| BridgeError::Command { error: e, status: None })?;
        if st != "OK" {
            return Err(BridgeError::Command { error: format!("Unsupported: GetPBOScalar answered {st} and no other PBO source is available"), status: Some(st) });
        }
        let scalar = linux_smu::decode_scalar(a[0]);
        if scalar.is_none() {
            log_info!("PBO scalar word 0x{:08X} is outside 1..10; reported as null", a[0]);
        }
        Ok(json!({ "ppt_w": null, "tdc_a": null, "edc_a": null, "scalar": scalar, "tctl_max_c": null, "boost_override_mhz": null }))
    }

    /// Ask each read once and record its status, like the Windows bridge. A capability is true only on status OK.
    fn probe_blocking(inner: &Inner) -> Value {
        if !inner.smu.present() {
            return json!({ "co_read": false, "pbo_read": false, "shaper_read": false, "statuses": {}, "reason": SMU_REASON });
        }
        let mut statuses = serde_json::Map::new();
        let mut run = |name: &str, msg: u32, arg0: u32| -> bool {
            let st = match inner.smu.rsmu_read(msg, arg0) {
                Ok((st, _)) => st,
                Err(e) => format!("ERROR: {e}"),
            };
            let ok = st == "OK";
            statuses.insert(name.into(), json!(st));
            ok
        };
        let co = match Self::core_mask(inner, 0) {
            Some(m) => run("GetDldoPsmMargin", linux_smu::MSG_GET_DLDO_PSM_MARGIN, m),
            None => false,
        };
        let pbo = run("GetPBOScalar", linux_smu::MSG_GET_PBO_SCALAR, 0);
        // Even if 0x84 answers OK, the Linux bridge has no verified Shaper decode yet, so it never claims the capability.
        // The status says so, because tune.live turns it into "Unsupported: ... answered <status>".
        if run("GetAllCurveShaperMargins", linux_smu::MSG_GET_CURVE_SHAPER_MARGIN, 0) {
            statuses.insert("GetAllCurveShaperMargins".into(), json!("OK, but it returns no data (all answer words are 0 or echo the request; see docs/LINUX-SHAPER-CHECK.md on linux/shaper)"));
        }
        json!({ "co_read": co, "pbo_read": pbo, "shaper_read": false, "statuses": statuses })
    }

    fn ccds() -> u32 {
        hwmons().iter().filter(|(n, _)| n == "k10temp").flat_map(|(_, d)| hwmon_temps(d)).filter(|(l, _)| l.starts_with("Tccd")).count() as u32
    }

    fn hello(&self) -> Value {
        json!({
            "bridge_version": BRIDGE_VERSION,
            "cpu_name": cpu_name().unwrap_or_else(|| "unknown".into()),
            "codename": codename(),
            "cores": self.inner.cores.len(),
            "ccds": Self::ccds(),
            "smu_version": self.inner.smu.version().unwrap_or_default(),
            "smu": if self.inner.smu.present() { "ok" } else { "missing" },
            "smu_reason": if self.inner.smu.present() { "" } else { SMU_REASON },
        })
    }

    /// Everything except the NVIDIA cards (those need a subprocess, see `sensors`).
    /// Blocking file IO (NVMe and SPD temps issue device commands): run it on a blocking thread, see `sensors`.
    fn sysfs_readings(inner: &Inner) -> Vec<Value> {
        let mut out = Vec::new();
        let cpu = cpu_name();
        let cpu_dev = |r: Value| match &cpu { Some(n) => with(r, "device", json!(n)), None => r };
        let hw = hwmons();

        // CPU temperatures
        for (_, dir) in hw.iter().filter(|(n, _)| n == "k10temp") {
            for (label, c) in hwmon_temps(dir) {
                if let Some(id) = k10temp_id(&label) {
                    let pretty = if id == "cpu.tctl" { "CPU Tctl".to_string() } else { format!("CPU {label}") };
                    out.push(cpu_dev(reading(id, pretty, "cpu", "C", c)));
                }
            }
        }

        let mut prev = inner.prev.lock().unwrap();

        // Package power from the RAPL energy counter (µJ). Needs two samples, and root on kernels that restrict it.
        let rapl = Path::new("/sys/class/powercap/intel-rapl:0");
        if let Some(uj) = read_trim(rapl.join("energy_uj")).and_then(|s| s.parse::<u64>().ok()) {
            let now = Instant::now();
            if let Some((p_uj, p_at)) = prev.rapl {
                let secs = now.duration_since(p_at).as_secs_f64();
                let range = read_trim(rapl.join("max_energy_range_uj")).and_then(|s| s.parse::<u64>().ok()).unwrap_or(u64::MAX);
                let d = if uj >= p_uj { uj - p_uj } else { range - p_uj + uj }; // counter wrapped
                if secs > 0.05 {
                    out.push(cpu_dev(reading("cpu.package_power".into(), "CPU package power".into(), "cpu", "W", d as f64 / 1e6 / secs)));
                }
            }
            // a read too soon after the last one keeps the older baseline (see smu_core::too_soon)
            if prev.rapl.is_none_or(|(_, t0)| !crate::smu_core::too_soon(t0, now)) {
                prev.rapl = Some((uj, now));
            }
        }

        // Usage: whole CPU and per physical core (the busier of its threads). Needs two samples.
        if let Ok(text) = std::fs::read_to_string("/proc/stat") {
            let now: BTreeMap<String, (u64, u64)> = parse_proc_stat(&text).into_iter().map(|(n, b, t)| (n, (b, t))).collect();
            if let (Some(p), Some(c)) = (prev.stat.get("cpu"), now.get("cpu")) {
                if let Some(u) = busy_pct(*p, *c) {
                    out.push(cpu_dev(reading("cpu.usage".into(), "CPU usage".into(), "cpu", "%", u)));
                }
            }
            // Effective clock per thread from APERF (counts at the actual clock only while the thread runs), as HWiNFO does.
            // Root only (/dev/cpu/N/msr); absent otherwise.
            let at = Instant::now();
            let mut eff: BTreeMap<u32, f64> = BTreeMap::new();
            for t in inner.cores.iter().flatten() {
                if let Some(a) = read_aperf(*t) {
                    if let Some(mhz) = prev.aperf.get(t).and_then(|(a0, t0)| eff_mhz(*a0, a, at.duration_since(*t0).as_secs_f64())) {
                        eff.insert(*t, mhz);
                    }
                    if prev.aperf.get(t).is_none_or(|(a0, t0)| !crate::smu_core::too_soon(*t0, at) || a < *a0) {
                        prev.aperf.insert(*t, (a, at));
                    }
                }
            }
            for (n, threads) in inner.cores.iter().enumerate() {
                let per: Vec<(u32, f64)> = threads
                    .iter()
                    .filter_map(|t| Some((*t, busy_pct(*prev.stat.get(&format!("cpu{t}"))?, *now.get(&format!("cpu{t}"))?)?)))
                    .collect();
                let Some(&(busier, u)) = per.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
                let r = reading(format!("cpu.core.{n}.usage"), format!("Core {n} usage"), "cores", "%", u);
                out.push(cpu_dev(with(r, "core", json!(n))));
                if per.len() > 1 {
                    let umin = per.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                    let r = reading(format!("cpu.core.{n}.usage_min"), format!("Core {n} usage (less busy thread)"), "cores", "%", umin);
                    out.push(cpu_dev(with(r, "core", json!(n))));
                }
                // contract: the BUSIER thread's effective clock (same meaning as source "hwinfo")
                if let Some(mhz) = eff.get(&busier) {
                    let r = reading(format!("cpu.core.{n}.eff_clock"), format!("Core {n} effective"), "cores", "MHz", *mhz);
                    out.push(cpu_dev(with(with(r, "core", json!(n)), "source", json!("msr"))));
                }
            }
            let stat_now = Instant::now();
            if prev.stat_at.is_none_or(|t0| !crate::smu_core::too_soon(t0, stat_now)) {
                prev.stat = now;
                prev.stat_at = Some(stat_now);
            }
        }
        drop(prev);

        // Per-core clock: the cpufreq current frequency of the core's first thread (kHz -> MHz).
        for (n, threads) in inner.cores.iter().enumerate() {
            let Some(t) = threads.first() else { continue };
            if let Some(khz) = read_f64(format!("/sys/devices/system/cpu/cpu{t}/cpufreq/scaling_cur_freq")) {
                let r = reading(format!("cpu.core.{n}.clock"), format!("Core {n} clock"), "cores", "MHz", khz / 1000.0);
                out.push(cpu_dev(with(r, "core", json!(n))));
            }
        }

        // PM table (ryzen_smu, root): Infinity Fabric / memory controller / DRAM clocks and the SoC / MISC rails.
        out.extend(pm_table_readings(&cpu_dev, Self::fuse_map(inner).map(|m| m.as_slice()), inner.cores.len()));

        // RAM
        if let Some((used, total)) = std::fs::read_to_string("/proc/meminfo").ok().as_deref().and_then(parse_meminfo) {
            out.push(reading("mem.ram.used".into(), "RAM used".into(), "mem", "bytes", used));
            out.push(reading("mem.ram.total".into(), "RAM total".into(), "mem", "bytes", total));
        }

        // DIMM temperatures (DDR5 SPD hub sensor)
        for (_, dir) in hw.iter().filter(|(n, _)| n == "spd5118") {
            let (Some(slot), Some((_, c))) = (i2c_addr(dir).and_then(dimm_slot_for_addr), hwmon_temps(dir).first().cloned()) else { continue };
            out.push(reading(format!("mem.dimm.{slot}.temp"), format!("DIMM {slot}"), "mem", "C", c));
        }

        // Fans, Vcore and board temperature from the Nuvoton Super-I/O, only on a board we have a profile for.
        if let Some(profile) = read_trim("/sys/class/dmi/id/board_name").as_deref().and_then(nct_profile) {
            for (_, dir) in hw.iter().filter(|(n, _)| is_nct_name(n)) {
                out.extend(nct_readings(profile, &read_nct_raw(dir)));
            }
        }

        // Drives: NVMe composite temperature, numbered in nvme controller order.
        let mut nvme: Vec<(String, PathBuf)> = hw
            .iter()
            .filter(|(n, _)| n == "nvme")
            .filter_map(|(_, d)| {
                let ctrl = std::fs::canonicalize(d.join("device")).ok()?.file_name()?.to_string_lossy().to_string();
                Some((ctrl, d.clone()))
            })
            .collect();
        // Numeric controller order (nvme2 before nvme10), so drive.<i> stays put.
        nvme.sort_by_key(|(ctrl, _)| ctrl.trim_start_matches("nvme").parse::<u32>().unwrap_or(u32::MAX));
        for (i, (ctrl, dir)) in nvme.iter().enumerate() {
            let Some((_, c)) = hwmon_temps(dir).into_iter().find(|(l, _)| l.is_empty() || l == "Composite") else { continue };
            let model = read_trim(format!("/sys/class/nvme/{ctrl}/model"));
            let r = reading(format!("drive.{i}.temp"), format!("Drive {i} temperature"), "drives", "C", c);
            out.push(match model { Some(m) => with(r, "device", json!(m)), None => r });
        }
        out
    }

    /// AMD GPUs from sysfs, numbered from `first_index`.
    fn amdgpu_readings(first_index: usize) -> Vec<Value> {
        let mut cards: Vec<PathBuf> = std::fs::read_dir("/sys/class/drm")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                n.starts_with("card") && !n.contains('-')
            })
            .filter(|p| std::fs::canonicalize(p.join("device/driver")).ok().and_then(|d| d.file_name().map(|s| s == "amdgpu")).unwrap_or(false))
            .collect();
        cards.sort();
        let mut out = Vec::new();
        for (k, card) in cards.iter().enumerate() {
            let i = first_index + k;
            let dev = card.join("device");
            let vram_total = read_f64(dev.join("mem_info_vram_total"));
            // A Ryzen iGPU has only a small BIOS carve-out as "VRAM"; a discrete Radeon has gigabytes.
            let integrated = vram_total.is_some_and(|b| b <= 4.0 * 1024.0 * 1024.0 * 1024.0);
            let name = read_trim(dev.join("product_name")).filter(|s| !s.is_empty()).unwrap_or_else(|| {
                if integrated { "AMD Radeon Graphics (integrated)".into() } else { "AMD Radeon".into() }
            });
            let tag = |r: Value| {
                let r = with(r, "device", json!(name));
                if integrated { with(r, "integrated", json!(true)) } else { r }
            };
            if let Some(hw) = std::fs::read_dir(dev.join("hwmon")).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path()) {
                for (label, c) in hwmon_temps(&hw) {
                    match label.as_str() {
                        "edge" | "" => out.push(tag(reading(format!("gpu.{i}.temp"), format!("GPU {i} temperature"), "gpu", "C", c))),
                        "junction" => out.push(tag(reading(format!("gpu.{i}.hotspot"), format!("GPU {i} hotspot"), "gpu", "C", c))),
                        _ => {}
                    }
                }
                // On a Ryzen iGPU the only power file is "PPT", the shared package budget (and it reads ~6 mW idle on
                // Granite Ridge), not the GPU's own draw. Leave it out rather than mislabel it; cpu.package_power covers it.
                let power = if integrated { None } else { read_f64(hw.join("power1_average")).or_else(|| read_f64(hw.join("power1_input"))) };
                if let Some(uw) = power {
                    out.push(tag(reading(format!("gpu.{i}.power"), format!("GPU {i} power"), "gpu", "W", uw / 1e6)));
                }
            }
            if let Some(u) = read_f64(dev.join("gpu_busy_percent")) {
                out.push(tag(reading(format!("gpu.{i}.usage"), format!("GPU {i} usage"), "gpu", "%", u)));
            }
            if let (Some(used), Some(total)) = (read_f64(dev.join("mem_info_vram_used")), vram_total) {
                out.push(tag(reading(format!("gpu.{i}.vram.used"), format!("GPU {i} VRAM used"), "gpu", "bytes", used)));
                out.push(tag(reading(format!("gpu.{i}.vram.total"), format!("GPU {i} VRAM total"), "gpu", "bytes", total)));
            }
        }
        out
    }

    /// NVIDIA cards via nvidia-smi (gpu.0 .. gpu.<n-1>). No driver or no tool: no readings, not an error.
    async fn nvidia_readings() -> Vec<Value> {
        let run = tokio::process::Command::new("nvidia-smi")
            .args(["--query-gpu=name,temperature.gpu,power.draw,utilization.gpu,memory.used,memory.total", "--format=csv,noheader,nounits"])
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(Duration::from_secs(3), run).await {
            Ok(Ok(o)) if o.status.success() => {
                String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.trim().is_empty()).enumerate().flat_map(|(i, l)| nvidia_line(i, l)).collect()
            }
            _ => Vec::new(),
        }
    }

    async fn sensors(&self) -> Value {
        // NVIDIA cards are gpu.0..n-1 and AMD GPUs follow, counted from the driver rather than from whatever
        // nvidia-smi returned this time, so a failed query drops the RTX rows instead of renumbering the iGPU.
        let nv_count = nvidia_gpu_count();
        let use_nvml = self.inner.nv.available();
        let inner = self.inner.clone();
        // File reads (and NVML, which is a fast in-process call) on a blocking thread; nvidia-smi only as the fallback
        // when NVML could not be loaded, run at the same time.
        let sysfs = tokio::task::spawn_blocking(move || {
            let mut r = Self::sysfs_readings(&inner);
            if use_nvml {
                for i in 0..nv_count.min(inner.nv.count()) {
                    r.extend(inner.nv.readings(i));
                }
            }
            r.extend(Self::amdgpu_readings(nv_count));
            r
        });
        let smi = async { if use_nvml { Vec::new() } else { Self::nvidia_readings().await } };
        let (sysfs, nv) = tokio::join!(sysfs, smi);
        let mut readings = sysfs.unwrap_or_default();
        // Never publish an NVIDIA row past the driver's count: those ids belong to the AMD GPUs.
        readings.extend(nv.into_iter().filter(|r| {
            r["id"].as_str().and_then(|id| id.split('.').nth(1)?.parse::<usize>().ok()).is_some_and(|i| i < nv_count)
        }));
        json!({ "readings": readings })
    }
}

#[async_trait]
impl HwBridge for LinuxBridge {
    async fn call(&self, cmd: BridgeCmd, _args: Value) -> Result<Value, BridgeError> {
        match cmd {
            BridgeCmd::Hello => Ok(self.hello()),
            BridgeCmd::Probe => self.smu(Self::probe_blocking).await,
            BridgeCmd::Sensors => Ok(self.sensors().await),
            // Lamps (contract 0.2 `status`): the SMU driver here is ryzen_smu; HWiNFO never exists on Linux.
            BridgeCmd::Status => {
                let (state, detail) = self.inner.smu.driver_state();
                Ok(json!({
                    "pawnio": state, "pawnio_detail": detail, "driver": "ryzen_smu",
                    "hwinfo": { "state": "n/a", "poll_age_s": null, "running": null, "was_ok": false, "reason": "HWiNFO is Windows only" }
                }))
            }
            BridgeCmd::CoRead => self.smu(Self::co_read).await?,
            BridgeCmd::PboRead => self.smu(Self::pbo_read).await?,
            BridgeCmd::ShaperRead => Err(BridgeError::Command {
                error: "Unsupported: SMU 0x84 answers OK but returns no Curve Shaper data on this firmware; the BIOS read (tune.bios) has the grid".into(),
                status: Some("NO_DATA".into()),
            }),
        }
    }
    fn status(&self) -> BridgeStatus {
        BridgeStatus::Up
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensors::reading_problem;
    use cb_types::Reading;

    #[test]
    fn proc_stat_and_busy() {
        let a = parse_proc_stat("cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\nintr 1 2 3\n");
        assert_eq!(a, vec![("cpu".into(), 200, 1000), ("cpu0".into(), 100, 500)]);
        let b = parse_proc_stat("cpu  150 0 150 900 0 0 0 0 0 0\n");
        assert_eq!(busy_pct((a[0].1, a[0].2), (b[0].1, b[0].2)), Some(50.0));
        assert_eq!(busy_pct((1, 10), (1, 10)), None, "no time passed is unknown, not 0");
    }

    #[test]
    fn meminfo() {
        let (used, total) = parse_meminfo("MemTotal:       1000 kB\nMemFree: 10 kB\nMemAvailable:    250 kB\n").unwrap();
        assert_eq!((used, total), (750.0 * 1024.0, 1000.0 * 1024.0));
    }

    #[test]
    fn cores_group_smt_siblings_in_first_cpu_order() {
        // 9950X-style numbering: core n = cpu n and cpu n+16
        let pairs: Vec<(u32, u32)> = (0..32).map(|c| (c, c % 16)).collect();
        let g = group_cores(&pairs);
        assert_eq!(g.len(), 16);
        assert_eq!(g[0], vec![0, 16]);
        assert_eq!(g[15], vec![15, 31]);
        assert_eq!(first_cpu("3,19"), Some(3));
        assert_eq!(first_cpu("4-5"), Some(4));
    }

    #[test]
    fn eff_clock_and_pm_table() {
        assert_eq!(eff_mhz(1_000_000_000, 6_000_000_000, 1.0), Some(5000.0));
        assert_eq!(eff_mhz(5, 1, 1.0), None);
        assert_eq!(eff_mhz(0, 1, 0.01), None, "too short to trust");
        let mut t = vec![0u8; 0x994];
        let put = |t: &mut Vec<u8>, off: usize, v: f32| t[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut t, 0x11C, 2000.0);
        put(&mut t, 0x12C, 2800.0);
        put(&mut t, 0x13C, 2800.0);
        put(&mut t, 0xD8, 1.09375);
        put(&mut t, 0xEC, 9.9); // out of range: dropped, not shown
        let got = crate::smu_core::decode_pm(0x620205, &t);
        let ids: Vec<&str> = got.iter().map(|g| g.0).collect();
        assert_eq!(ids, ["mem.fclk", "mem.uclk", "mem.mclk", "cpu.vsoc"]);
        assert!(crate::smu_core::decode_pm(0x400005, &t).is_empty(), "an unknown table version is not decoded");
    }

    #[test]
    fn k10temp_labels() {
        assert_eq!(k10temp_id("Tctl").as_deref(), Some("cpu.tctl"));
        assert_eq!(k10temp_id("Tccd1").as_deref(), Some("cpu.ccd0.temp"));
        assert_eq!(k10temp_id("Tccd2").as_deref(), Some("cpu.ccd1.temp"));
        assert_eq!(k10temp_id("Tdie"), None);
        assert_eq!(dimm_slot_for_addr(0x51), Some("A2"));
        assert_eq!(dimm_slot_for_addr(0x60), None);
    }

    #[test]
    fn nvidia_csv() {
        let r = nvidia_line(0, "NVIDIA GeForce RTX 4070 Ti SUPER, 41, 23.51, 3, 512, 16376");
        let ids: Vec<&str> = r.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["gpu.0.temp", "gpu.0.power", "gpu.0.usage", "gpu.0.vram.used", "gpu.0.vram.total"]);
        assert_eq!(r[3]["value"], json!(512.0 * 1048576.0));
        assert_eq!(r[0]["device"], json!("NVIDIA GeForce RTX 4070 Ti SUPER"));
        let na = nvidia_line(1, "Some GPU, 40, [N/A], 0, 1, 2");
        assert!(na.iter().all(|x| x["id"] != "gpu.1.power"), "[N/A] is skipped, never 0");
    }

    #[test]
    fn nct_mapping_matches_the_windows_profile() {
        assert!(is_nct_name("nct6799") && is_nct_name("nct6775") && !is_nct_name("nvme") && !is_nct_name("nct"));
        assert!(nct_profile("ROG STRIX X870-F GAMING WIFI\n").is_some());
        assert!(nct_profile("Some Other Board").is_none());
        let p = nct_profile("ROG STRIX X870-F GAMING WIFI").unwrap();
        // values seen live on the PC
        let mut raw = NctRaw::default();
        for (n, v) in [(1, 0.0), (2, 757.0), (3, 0.0), (4, 0.0), (5, 659.0), (6, 659.0), (7, 3061.0)] {
            raw.fan_rpm.insert(n, v);
        }
        for (n, v) in [(1, 171.0), (2, 88.0), (5, 88.0), (6, 88.0), (7, 255.0)] {
            raw.pwm.insert(n, v);
        }
        for (n, v) in [(0, 1144.0), (6, 1064.0), (13, 1136.0), (14, 1224.0)] {
            raw.in_mv.insert(n, v);
        }
        raw.temps_milli = vec![("SYSTIN".into(), 30000.0), ("CPUTIN".into(), 39500.0), ("AUXTIN2".into(), 90000.0), ("PCH_CHIP_TEMP".into(), 0.0)];
        let r = nct_readings(p, &raw);
        let get = |id: &str| r.iter().find(|x| x["id"] == id).map(|x| x["value"].as_f64().unwrap());
        assert_eq!(get("fan.cpu.rpm"), Some(757.0));
        assert_eq!(get("fan.cha4.rpm"), Some(659.0));
        assert_eq!(get("fan.cha5.rpm"), Some(659.0));
        assert_eq!(get("fan.pump.rpm"), Some(3061.0));
        assert_eq!(get("fan.pump.duty"), Some(100.0));
        assert_eq!(get("fan.cpu.duty"), Some(34.51));
        assert_eq!(get("cpu.vcore"), Some(1.144));
        assert_eq!(get("board.mb.temp"), Some(30.0));
        // unmapped / unverified things never leak: fan1/3/4, vsoc & co, chipset, vrm, other temps
        assert_eq!(r.len(), 4 * 2 + 2);
        for id in ["cpu.vsoc", "cpu.vmisc", "cpu.vddio", "board.chipset.temp", "board.vrm.temp", "fan.fan1.rpm"] {
            assert_eq!(get(id), None, "{id}");
        }
        for item in &r {
            let c: Reading = serde_json::from_value(item.clone()).unwrap();
            assert_eq!(reading_problem(&c), None, "{item}");
        }
    }

    #[test]
    fn nct_absent_or_implausible_inputs_make_no_reading() {
        let p = nct_profile("ROG STRIX X870-F GAMING WIFI").unwrap();
        assert!(nct_readings(p, &NctRaw::default()).is_empty());
        let mut raw = NctRaw::default();
        raw.fan_rpm.insert(2, f64::NAN);
        raw.pwm.insert(2, 300.0);
        raw.in_mv.insert(0, 0.0);
        raw.temps_milli = vec![("SYSTIN".into(), 0.0)];
        assert!(nct_readings(p, &raw).is_empty(), "0 V / 0 C / out-of-range pwm are not readings");
        // a mapped fan that is stopped is still reported (0 rpm is real information for a named header)
        raw.fan_rpm.insert(2, 0.0);
        assert_eq!(nct_readings(p, &raw)[0]["value"], json!(0.0));
        assert_eq!(pwm_to_duty(255.0), Some(100.0));
        assert_eq!(pwm_to_duty(0.0), Some(0.0));
        assert_eq!(pwm_to_duty(-1.0), None);
    }

    /// Every reading this bridge emits must pass benchd's own contract check (id in the table, right unit).
    #[tokio::test]
    async fn live_readings_pass_the_contract() {
        let b = LinuxBridge::new();
        let _ = b.call(BridgeCmd::Sensors, json!({})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let v = b.call(BridgeCmd::Sensors, json!({})).await.unwrap();
        for item in v["readings"].as_array().unwrap() {
            let r: Reading = serde_json::from_value(item.clone()).expect("contract shape");
            assert_eq!(reading_problem(&r), None, "{item}");
        }
        assert!(b.call(BridgeCmd::CoRead, json!({})).await.is_err(), "no SMU reads without ryzen_smu");
        assert_eq!(b.call(BridgeCmd::Probe, json!({})).await.unwrap()["co_read"], json!(false));
    }
}
