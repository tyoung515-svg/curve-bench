//! GPU memory per adapter and per process (0.2, `gpu.memory`).
//!
//! `gpu.<i>.vram.used` (the sensor) is the NVIDIA driver's total minus free, which reads about 0.35-0.65 GB above what the applications
//! hold and above HWiNFO's "Allocated". To let a user see where the memory goes, benchd also reads the Windows GPU counters:
//!
//! | what | PDH counter (English path) | instance |
//! |---|---|---|
//! | per adapter | `\GPU Adapter Memory(*)\Dedicated Usage` | `luid_0x<hi>_0x<lo>_phys_<k>` |
//! | per process and adapter | `\GPU Process Memory(*)\Dedicated Usage` | `pid_<pid>_luid_0x<hi>_0x<lo>_phys_<k>` |
//!
//! Adapters are named and sized by the graphics kernel (`D3DKMTEnumAdapters2` + `D3DKMTQueryAdapterInfo`, queries only, and the handles
//! are closed again) because the counters carry nothing but the LUID; the process names come from one Toolhelp process snapshot
//! (file names only, no process is opened). [`assemble`] matches the adapters to the `gpu.<i>` sensors by name, then by memory size.
//!
//! Collected on demand and at most every [`MIN_INTERVAL`] (5 s) however many clients ask ([`GpuMemService`]); nothing runs while nobody
//! looks. A process shows up once per adapter it uses, and shared buffers count under every process that has them mapped, so the
//! list says so ([`NOTE`]). Nothing here is written to the stats or the ledger.
//!
//! TODO(linux): no per-process GPU memory source yet (`nvidia-smi`/`drm` fdinfo); `gpu.memory` answers no adapters.

use cb_types::{GpuMemAdapter, GpuMemProcess, GpuMemory, Snapshot};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Counters are read at most this often, whoever asks.
pub const MIN_INTERVAL: Duration = Duration::from_secs(5);
/// One sample may take this long before the call gives up (the bench runner never waits on it; only `gpu.memory` does).
pub const SAMPLE_TIMEOUT: Duration = Duration::from_millis(2500);
/// The list shows at most this many processes per adapter ...
pub const TOP_N: usize = 8;
/// ... and only those holding at least this much dedicated memory (16 MiB).
pub const MIN_PROCESS_BYTES: u64 = 16 * 1024 * 1024;
/// Rides on every answer; the UI prints it beside the list.
pub const NOTE: &str = "Shared memory counts under each process.";

/// One adapter at one sampling instant.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AdapterSample {
    /// `(high << 32) | low` of the adapter's LUID.
    pub luid: u64,
    /// The graphics driver's own name for it (registry string).
    pub name: Option<String>,
    pub dedicated_total: Option<u64>,
    /// `\GPU Adapter Memory(*)\Dedicated Usage`, summed over the adapter's physical parts.
    pub dedicated_used: Option<u64>,
}

/// One process on one adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessSample {
    pub pid: u32,
    pub luid: u64,
    pub dedicated: u64,
    /// Executable file name, when the source could look it up.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuMemSample {
    pub adapters: Vec<AdapterSample>,
    pub processes: Vec<ProcessSample>,
}

/// Where GPU memory counters come from. `sample` is blocking and may be slow when the OS counters are unwell: the caller runs it on the
/// blocking pool under a timeout.
pub trait GpuMemSource: Send + Sync {
    fn sample(&self) -> GpuMemSample;
}

// =====================================================================================================================
// Pure: counter names, folding, matching
// =====================================================================================================================

/// `0x00000000_0x0000F3A1` for a LUID.
pub fn luid_text(luid: u64) -> String {
    format!("0x{:08X}_0x{:08X}", (luid >> 32) as u32, luid as u32)
}

/// `0x00000000_0x0000F3A1` (any case) back to the LUID. `None` for anything else.
pub fn parse_luid(text: &str) -> Option<u64> {
    let t = text.trim();
    let (hi, lo) = t.split_once('_')?;
    let hex = |s: &str| -> Option<u32> {
        let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
        if h.is_empty() || h.len() > 8 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(h, 16).ok()
    };
    Some(((hex(hi)? as u64) << 32) | hex(lo)? as u64)
}

/// The LUID of an adapter counter instance: `luid_0x00000000_0x0000F3A1_phys_0`. `None` for anything that is not one.
pub fn parse_adapter_instance(instance: &str) -> Option<u64> {
    let rest = instance.trim().strip_prefix("luid_").or_else(|| instance.trim().strip_prefix("LUID_"))?;
    let luid = rest.split("_phys_").next()?;
    parse_luid(luid)
}

/// `(pid, luid)` of a process counter instance: `pid_1234_luid_0x00000000_0x0000F3A1_phys_0`. `None` for anything that is not one.
pub fn parse_process_instance(instance: &str) -> Option<(u32, u64)> {
    let t = instance.trim();
    let rest = t.strip_prefix("pid_").or_else(|| t.strip_prefix("PID_"))?;
    let (pid, rest) = rest.split_once('_')?;
    if pid.is_empty() || pid.len() > 10 || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((pid.parse().ok()?, parse_adapter_instance(rest)?))
}

fn bytes_of(v: f64) -> Option<u64> {
    (v.is_finite() && v >= 0.0).then(|| v.round() as u64)
}

/// Adapter counter values (instance, value) into `luid -> bytes`, summing the physical parts of one adapter. A value PDH did not call valid
/// data, a negative or non-finite one, and an instance that is not an adapter instance are left out: never a 0 for "unknown".
pub fn fold_adapter_values(items: &[(String, Option<f64>)]) -> BTreeMap<u64, u64> {
    let mut out = BTreeMap::new();
    for (inst, v) in items {
        if let (Some(luid), Some(b)) = (parse_adapter_instance(inst), v.and_then(bytes_of)) {
            *out.entry(luid).or_insert(0u64) += b;
        }
    }
    out
}

/// Process counter values into `(pid, luid) -> bytes`, same rules as [`fold_adapter_values`].
pub fn fold_process_values(items: &[(String, Option<f64>)]) -> BTreeMap<(u32, u64), u64> {
    let mut out = BTreeMap::new();
    for (inst, v) in items {
        if let (Some(key), Some(b)) = (parse_process_instance(inst), v.and_then(bytes_of)) {
            *out.entry(key).or_insert(0u64) += b;
        }
    }
    out
}

/// Lower case letters and digits only: `AMD Radeon(TM) Graphics` and `amd radeon tm graphics` compare equal.
pub fn normalize_name(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn names_match(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    // one name inside the other ("nvidiageforcertx4070tisuper" in "nvidiageforcertx4070tisupergraphics"), but not a short stub
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 8 && long.contains(short)
}

/// A GPU as the sensors name it.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuIn {
    /// `i` of `gpu.<i>.*`.
    pub i: u32,
    pub device: Option<String>,
    /// `gpu.<i>.vram.total`, bytes.
    pub vram_total: Option<f64>,
}

/// The GPUs in a snapshot: every `gpu.<i>.*` index, with the device name its readings carry and its `vram.total`.
pub fn gpus_from_snapshot(snap: &Snapshot) -> Vec<GpuIn> {
    let mut by: BTreeMap<u32, GpuIn> = BTreeMap::new();
    for r in &snap.readings {
        let mut parts = r.id.split('.');
        if parts.next() != Some("gpu") {
            continue;
        }
        let Some(i) = parts.next().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let g = by.entry(i).or_insert(GpuIn { i, device: None, vram_total: None });
        if g.device.is_none() {
            g.device = r.device.clone().filter(|d| !d.trim().is_empty());
        }
        if r.id == format!("gpu.{i}.vram.total") && r.value.is_finite() && r.value > 0.0 {
            g.vram_total = Some(r.value);
        }
    }
    by.into_values().collect()
}

/// Which `gpu.<i>` each adapter is (parallel to `adapters`). By name when exactly one adapter and one GPU carry it (two identical cards
/// cannot be told apart by name), then by memory size within 3 % when that is unique on both sides. Anything else stays `None`.
pub fn match_gpus(adapters: &[AdapterSample], gpus: &[GpuIn]) -> Vec<Option<u32>> {
    let mut out: Vec<Option<u32>> = vec![None; adapters.len()];
    let mut taken = vec![false; gpus.len()];
    let norm_adapter: Vec<String> = adapters.iter().map(|a| a.name.as_deref().map(normalize_name).unwrap_or_default()).collect();
    let norm_gpu: Vec<String> = gpus.iter().map(|g| g.device.as_deref().map(normalize_name).unwrap_or_default()).collect();
    // pass 1: names
    for (ai, an) in norm_adapter.iter().enumerate() {
        if an.is_empty() {
            continue;
        }
        let same_adapters = norm_adapter.iter().filter(|b| names_match(an, b)).count();
        let cands: Vec<usize> = (0..gpus.len()).filter(|&gi| !taken[gi] && names_match(an, &norm_gpu[gi])).collect();
        let same_gpus = norm_gpu.iter().filter(|g| names_match(an, g)).count();
        if same_adapters == 1 && same_gpus == 1 && cands.len() == 1 {
            out[ai] = Some(gpus[cands[0]].i);
            taken[cands[0]] = true;
        }
    }
    // pass 2: dedicated memory size, for what is left
    let close = |a: u64, b: f64| b > 0.0 && ((a as f64) - b).abs() <= 0.03 * b;
    for ai in 0..adapters.len() {
        if out[ai].is_some() {
            continue;
        }
        let Some(total) = adapters[ai].dedicated_total else { continue };
        let cands: Vec<usize> = (0..gpus.len()).filter(|&gi| !taken[gi] && gpus[gi].vram_total.is_some_and(|v| close(total, v))).collect();
        if cands.len() != 1 {
            continue;
        }
        let gi = cands[0];
        let rivals = (0..adapters.len()).filter(|&bi| out[bi].is_none() && adapters[bi].dedicated_total.is_some_and(|t| gpus[gi].vram_total.is_some_and(|v| close(t, v)))).count();
        if rivals == 1 {
            out[ai] = Some(gpus[gi].i);
            taken[gi] = true;
        }
    }
    out
}

/// The `gpu.memory` answer from one sample: adapters matched to GPUs, each with its biggest processes. Pure.
pub fn assemble(sample: &GpuMemSample, gpus: &[GpuIn], ts: String) -> GpuMemory {
    // every adapter the counters or the kernel know, and any LUID that only a process names
    let mut adapters: Vec<AdapterSample> = sample.adapters.clone();
    for p in &sample.processes {
        if !adapters.iter().any(|a| a.luid == p.luid) {
            adapters.push(AdapterSample { luid: p.luid, ..AdapterSample::default() });
        }
    }
    adapters.sort_by_key(|a| a.luid);
    adapters.dedup_by_key(|a| a.luid);
    let matched = match_gpus(&adapters, gpus);

    let mut out: Vec<GpuMemAdapter> = Vec::new();
    for (a, gpu) in adapters.iter().zip(matched) {
        // a process appears once per adapter (its physical parts are already added up; add up again in case a source did not)
        let mut per_pid: BTreeMap<u32, (u64, Option<String>)> = BTreeMap::new();
        for p in sample.processes.iter().filter(|p| p.luid == a.luid) {
            let e = per_pid.entry(p.pid).or_insert((0, None));
            e.0 += p.dedicated;
            if e.1.is_none() {
                e.1 = p.name.clone().filter(|n| !n.trim().is_empty());
            }
        }
        let process_count = per_pid.values().filter(|(b, _)| *b > 0).count() as u32;
        let mut list: Vec<GpuMemProcess> =
            per_pid.into_iter().filter(|(_, (b, _))| *b >= MIN_PROCESS_BYTES).map(|(pid, (b, name))| GpuMemProcess { pid, name, dedicated: b }).collect();
        list.sort_by(|x, y| y.dedicated.cmp(&x.dedicated).then(x.pid.cmp(&y.pid)));
        list.truncate(TOP_N);
        // an adapter nobody can match and nothing uses (the software renderer) is not worth listing
        if gpu.is_none() && process_count == 0 && a.dedicated_used.unwrap_or(0) == 0 {
            continue;
        }
        out.push(GpuMemAdapter {
            gpu,
            luid: luid_text(a.luid),
            name: a.name.clone(),
            dedicated_total: a.dedicated_total,
            dedicated_used: a.dedicated_used,
            processes: list,
            process_count,
        });
    }
    // matched adapters in `gpu.<i>` order first, then the others by LUID
    out.sort_by(|x, y| match (x.gpu, y.gpu) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => x.luid.cmp(&y.luid),
    });
    GpuMemory { ts, adapters: out, note: NOTE.into() }
}

// =====================================================================================================================
// The service: one sample at a time, at most every MIN_INTERVAL
// =====================================================================================================================

pub struct GpuMemService {
    source: Mutex<Option<Arc<dyn GpuMemSource>>>,
    cache: Mutex<Option<(Instant, GpuMemSample)>>,
    one_at_a_time: tokio::sync::Mutex<()>,
    min_interval: Duration,
}

impl GpuMemService {
    pub fn new(source: Option<Arc<dyn GpuMemSource>>) -> Self {
        GpuMemService { source: Mutex::new(source), cache: Mutex::new(None), one_at_a_time: tokio::sync::Mutex::new(()), min_interval: MIN_INTERVAL }
    }

    /// Replace the source (tests, and `--fake`). Forgets the cached sample.
    pub fn set_source(&self, source: Arc<dyn GpuMemSource>) {
        *self.source.lock().unwrap() = Some(source);
        *self.cache.lock().unwrap() = None;
    }

    /// Change how often the counters may be read (tests).
    pub fn with_min_interval(mut self, d: Duration) -> Self {
        self.min_interval = d;
        self
    }

    pub fn has_source(&self) -> bool {
        self.source.lock().unwrap().is_some()
    }

    /// The current sample: the cached one when it is younger than the minimum interval, else a fresh read on the blocking pool. Concurrent
    /// callers share one read. `None` when there is no source or the read failed or timed out (an old sample is never passed off as new).
    pub async fn sample(&self) -> Option<GpuMemSample> {
        let src = self.source.lock().unwrap().clone()?;
        let _one = self.one_at_a_time.lock().await;
        if let Some((at, s)) = self.cache.lock().unwrap().as_ref() {
            if at.elapsed() < self.min_interval {
                return Some(s.clone());
            }
        }
        let task = tokio::task::spawn_blocking(move || src.sample());
        match tokio::time::timeout(SAMPLE_TIMEOUT, task).await {
            Ok(Ok(s)) => {
                *self.cache.lock().unwrap() = Some((Instant::now(), s.clone()));
                Some(s)
            }
            Ok(Err(e)) => {
                log_warn!("gpu memory counters: the sampler failed ({e})");
                None
            }
            Err(_) => {
                log_warn!("gpu memory counters: no answer within {} ms", SAMPLE_TIMEOUT.as_millis());
                None
            }
        }
    }

    /// The default real source for this OS, or `None` (Linux: see the TODO at the top).
    pub fn default_source() -> Option<Arc<dyn GpuMemSource>> {
        #[cfg(windows)]
        {
            Some(Arc::new(win::PdhGpuMem::new()))
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

// =====================================================================================================================
// A source you can set: `--fake` and tests
// =====================================================================================================================

/// Answers a fixed sample and counts how often it was asked.
pub struct FakeGpuMem {
    pub sample: Mutex<GpuMemSample>,
    pub calls: std::sync::atomic::AtomicUsize,
}

impl FakeGpuMem {
    pub fn new(sample: GpuMemSample) -> Self {
        FakeGpuMem { sample: Mutex::new(sample), calls: Default::default() }
    }

    /// The all-fake machine: the sensor fixture's RTX 4070 Ti SUPER and an integrated Radeon, with made-up process names.
    pub fn demo() -> Self {
        const GIB: u64 = 1024 * 1024 * 1024;
        const MIB: u64 = 1024 * 1024;
        let (d, i) = (0x0000_F3A1u64, 0x0000_F3B7u64);
        let p = |pid, luid, mib: u64, name: &str| ProcessSample { pid, luid, dedicated: mib * MIB, name: Some(name.into()) };
        FakeGpuMem::new(GpuMemSample {
            adapters: vec![
                AdapterSample { luid: d, name: Some("NVIDIA GeForce RTX 4070 Ti SUPER".into()), dedicated_total: Some(16 * GIB - 4 * MIB), dedicated_used: Some(2850 * MIB) },
                AdapterSample { luid: i, name: Some("AMD Radeon(TM) Graphics".into()), dedicated_total: Some(2 * GIB), dedicated_used: Some(180 * MIB) },
            ],
            processes: vec![
                p(4120, d, 1228, "game.exe"),
                p(5532, d, 583, "browser.exe"),
                p(1104, d, 308, "compositor.exe"),
                p(7720, d, 192, "editor.exe"),
                p(3380, d, 80, "chat.exe"),
                p(2210, d, 12, "tray.exe"),
                p(1104, i, 120, "compositor.exe"),
                p(5532, i, 40, "browser.exe"),
            ],
        })
    }
}

impl GpuMemSource for FakeGpuMem {
    fn sample(&self) -> GpuMemSample {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.sample.lock().unwrap().clone()
    }
}

// =====================================================================================================================
// Windows: PDH for the usage, D3DKMT for names and sizes, Toolhelp for process names
// =====================================================================================================================

#[cfg(windows)]
mod win {
    use super::{fold_adapter_values, fold_process_values, AdapterSample, GpuMemSample, GpuMemSource, ProcessSample, MIN_PROCESS_BYTES};
    use crate::disk::pdh::{counter_values, wide};
    use std::collections::HashMap;
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERREGISTRYINFO, D3DKMT_CLOSEADAPTER,
        D3DKMT_ENUMADAPTERS2, D3DKMT_QUERYADAPTERINFO, D3DKMT_SEGMENTSIZEINFO, KMTQAITYPE_ADAPTERREGISTRYINFO, KMTQAITYPE_GETSEGMENTSIZE,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Performance::{PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW, PDH_HCOUNTER, PDH_HQUERY};

    /// A PDH query that lives for one sample: processes come and go, so the wildcard is expanded fresh every time.
    struct OneShot {
        query: PDH_HQUERY,
        adapter: PDH_HCOUNTER,
        process: PDH_HCOUNTER,
    }

    impl Drop for OneShot {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    impl OneShot {
        fn open() -> Result<OneShot, u32> {
            unsafe {
                let mut q: PDH_HQUERY = null_mut();
                let st = PdhOpenQueryW(null(), 0, &mut q);
                if st != 0 {
                    return Err(st);
                }
                let mut me = OneShot { query: q, adapter: null_mut(), process: null_mut() };
                let st = PdhAddEnglishCounterW(q, wide(r"\GPU Adapter Memory(*)\Dedicated Usage").as_ptr(), 0, &mut me.adapter);
                if st != 0 {
                    return Err(st); // `me` is dropped and closes the query
                }
                let st = PdhAddEnglishCounterW(q, wide(r"\GPU Process Memory(*)\Dedicated Usage").as_ptr(), 0, &mut me.process);
                if st != 0 {
                    return Err(st);
                }
                match PdhCollectQueryData(q) {
                    0 => Ok(me),
                    st => Err(st),
                }
            }
        }
    }

    pub struct PdhGpuMem {
        warned: Mutex<bool>,
    }

    impl PdhGpuMem {
        pub fn new() -> Self {
            PdhGpuMem { warned: Mutex::new(false) }
        }

        fn warn_once(&self, what: &str, code: u32) {
            let mut w = self.warned.lock().unwrap_or_else(|e| e.into_inner());
            if !*w {
                *w = true;
                log_warn!("gpu memory counters: {what} (status 0x{code:08X}); no per-process GPU memory (logged once)");
            }
        }
    }

    impl Default for PdhGpuMem {
        fn default() -> Self {
            Self::new()
        }
    }

    impl GpuMemSource for PdhGpuMem {
        fn sample(&self) -> GpuMemSample {
            let (used, procs) = match OneShot::open() {
                Ok(q) => {
                    let a = counter_values(q.adapter).map(|v| fold_adapter_values(&v)).map_err(|c| self.warn_once("the adapter counter has no values", c)).unwrap_or_default();
                    let p = counter_values(q.process).map(|v| fold_process_values(&v)).map_err(|c| self.warn_once("the process counter has no values", c)).unwrap_or_default();
                    (a, p)
                }
                Err(code) => {
                    self.warn_once("the GPU Adapter/Process Memory counters could not be opened", code);
                    (Default::default(), Default::default())
                }
            };
            // adapters: the graphics kernel knows their names and sizes; the counters know the usage (and may know a LUID the kernel did not list)
            let mut adapters: Vec<AdapterSample> = kernel_adapters();
            for a in adapters.iter_mut() {
                a.dedicated_used = used.get(&a.luid).copied();
            }
            for (luid, bytes) in &used {
                if !adapters.iter().any(|a| a.luid == *luid) {
                    adapters.push(AdapterSample { luid: *luid, name: None, dedicated_total: None, dedicated_used: Some(*bytes) });
                }
            }
            // processes: names only for the ones that can reach the list
            let big: Vec<u32> = procs.iter().filter(|(_, b)| **b >= MIN_PROCESS_BYTES).map(|((pid, _), _)| *pid).collect();
            let names = if big.is_empty() { HashMap::new() } else { process_names() };
            let processes = procs
                .into_iter()
                .map(|((pid, luid), dedicated)| ProcessSample { pid, luid, dedicated, name: if dedicated >= MIN_PROCESS_BYTES { names.get(&pid).cloned() } else { None } })
                .collect();
            GpuMemSample { adapters, processes }
        }
    }

    /// Every graphics adapter the kernel lists, with its LUID, its driver's name and its dedicated memory size. Questions only; the adapter
    /// handles are closed again before this returns.
    pub fn kernel_adapters() -> Vec<AdapterSample> {
        unsafe {
            let mut en = D3DKMT_ENUMADAPTERS2 { NumAdapters: 0, pAdapters: null_mut() };
            if D3DKMTEnumAdapters2(&mut en) != 0 || en.NumAdapters == 0 {
                return Vec::new();
            }
            let mut infos = vec![D3DKMT_ADAPTERINFO::default(); en.NumAdapters as usize];
            en.pAdapters = infos.as_mut_ptr();
            if D3DKMTEnumAdapters2(&mut en) != 0 {
                return Vec::new();
            }
            let mut out = Vec::new();
            for info in infos.iter().take(en.NumAdapters as usize) {
                let luid = ((info.AdapterLuid.HighPart as u32 as u64) << 32) | info.AdapterLuid.LowPart as u64;
                let mut reg = D3DKMT_ADAPTERREGISTRYINFO::default();
                let mut q = D3DKMT_QUERYADAPTERINFO {
                    hAdapter: info.hAdapter,
                    Type: KMTQAITYPE_ADAPTERREGISTRYINFO,
                    pPrivateDriverData: &mut reg as *mut _ as *mut core::ffi::c_void,
                    PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTERREGISTRYINFO>() as u32,
                };
                let name = if D3DKMTQueryAdapterInfo(&mut q) == 0 {
                    let len = reg.AdapterString.iter().position(|&c| c == 0).unwrap_or(reg.AdapterString.len());
                    Some(String::from_utf16_lossy(&reg.AdapterString[..len]).trim().to_string()).filter(|s| !s.is_empty())
                } else {
                    None
                };
                let mut seg = D3DKMT_SEGMENTSIZEINFO::default();
                let mut q = D3DKMT_QUERYADAPTERINFO {
                    hAdapter: info.hAdapter,
                    Type: KMTQAITYPE_GETSEGMENTSIZE,
                    pPrivateDriverData: &mut seg as *mut _ as *mut core::ffi::c_void,
                    PrivateDriverDataSize: std::mem::size_of::<D3DKMT_SEGMENTSIZEINFO>() as u32,
                };
                let total = if D3DKMTQueryAdapterInfo(&mut q) == 0 { Some(seg.DedicatedVideoMemorySize).filter(|b| *b > 0) } else { None };
                let close = D3DKMT_CLOSEADAPTER { hAdapter: info.hAdapter };
                D3DKMTCloseAdapter(&close);
                out.push(AdapterSample { luid, name, dedicated_total: total, dedicated_used: None });
            }
            out
        }
    }

    /// pid -> executable file name from one process snapshot (no process is opened).
    pub fn process_names() -> HashMap<u32, String> {
        let mut out = HashMap::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e);
            while ok != 0 {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                if !name.is_empty() {
                    out.insert(e.th32ProcessID, name);
                }
                ok = Process32NextW(snap, &mut e);
            }
            CloseHandle(snap);
        }
        out
    }
}

#[cfg(windows)]
pub use win::PdhGpuMem;

// =====================================================================================================================
// Tests
// =====================================================================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::Reading;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    fn item(name: &str, v: Option<f64>) -> (String, Option<f64>) {
        (name.to_string(), v)
    }

    fn reading(id: &str, unit: &str, value: f64, device: Option<&str>) -> Reading {
        let mut r = Reading::new(id, id, "gpu", unit, value);
        r.device = device.map(String::from);
        r
    }

    fn snap(readings: Vec<Reading>) -> Snapshot {
        Snapshot { ts: "t".into(), readings }
    }

    #[test]
    fn luids_round_trip_and_bad_text_is_refused() {
        assert_eq!(luid_text(0xF3A1), "0x00000000_0x0000F3A1");
        assert_eq!(luid_text(0x1_0000_00FF), "0x00000001_0x000000FF");
        assert_eq!(parse_luid("0x00000000_0x0000F3A1"), Some(0xF3A1));
        assert_eq!(parse_luid("0x00000001_0x000000ff"), Some(0x1_0000_00FF));
        assert_eq!(parse_luid(&luid_text(u64::MAX)), Some(u64::MAX));
        for bad in ["", "0x1", "0x1_", "_0x1", "1_2", "0xZZ_0x1", "0x123456789_0x1", "0x_0x1", "0x1_0x1_0x1"] {
            assert_eq!(parse_luid(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn counter_instances_are_read_the_way_windows_names_them() {
        assert_eq!(parse_adapter_instance("luid_0x00000000_0x0000F3A1_phys_0"), Some(0xF3A1));
        assert_eq!(parse_adapter_instance("luid_0x00000000_0x0000f3a1_phys_1"), Some(0xF3A1));
        assert_eq!(parse_process_instance("pid_4120_luid_0x00000000_0x0000F3A1_phys_0"), Some((4120, 0xF3A1)));
        assert_eq!(parse_process_instance("pid_0_luid_0x00000001_0x00000002_phys_0"), Some((0, 0x1_0000_0002)));
        // the other GPU counter families and anything odd are not ours
        for bad in ["", "_Total", "pid_x_luid_0x0_0x1_phys_0", "pid__luid_0x00000000_0x00000001_phys_0", "pid_12", "pid_12_luid_bad_phys_0", "luid_", "engtype_3D", "pid_99999999999_luid_0x00000000_0x00000001_phys_0"] {
            assert_eq!(parse_process_instance(bad), None, "{bad:?}");
        }
        assert_eq!(parse_adapter_instance("pid_12_luid_0x00000000_0x00000001_phys_0"), None, "a process instance is not an adapter instance");
        assert_eq!(parse_adapter_instance("luid_0xZZ_0x1_phys_0"), None);
    }

    #[test]
    fn counter_values_fold_per_adapter_and_per_process() {
        let a = fold_adapter_values(&[
            item("luid_0x00000000_0x0000F3A1_phys_0", Some(1000.0)),
            item("luid_0x00000000_0x0000F3A1_phys_1", Some(24.0)), // a second physical part of the same adapter adds up
            item("luid_0x00000000_0x0000F3B7_phys_0", None),        // not valid data: absent, not 0
            item("luid_0x00000000_0x0000F3C0_phys_0", Some(f64::NAN)),
            item("luid_0x00000000_0x0000F3C1_phys_0", Some(-5.0)),
            item("_Total", Some(9.0)),
        ]);
        assert_eq!(a.len(), 1, "{a:?}");
        assert_eq!(a[&0xF3A1], 1024);
        let p = fold_process_values(&[
            item("pid_10_luid_0x00000000_0x0000F3A1_phys_0", Some(100.4)),
            item("pid_10_luid_0x00000000_0x0000F3A1_phys_1", Some(100.4)),
            item("pid_10_luid_0x00000000_0x0000F3B7_phys_0", Some(7.0)),
            item("pid_11_luid_0x00000000_0x0000F3A1_phys_0", None),
            item("garbage", Some(1.0)),
        ]);
        assert_eq!(p.len(), 2, "{p:?}");
        assert_eq!(p[&(10, 0xF3A1)], 200);
        assert_eq!(p[&(10, 0xF3B7)], 7);
    }

    #[test]
    fn gpus_come_from_the_snapshot_by_index_with_name_and_size() {
        let s = snap(vec![
            reading("cpu.tctl", "C", 50.0, Some("AMD Ryzen 9 9950X")),
            reading("gpu.0.temp", "C", 40.0, Some("NVIDIA GeForce RTX 4070 Ti SUPER")),
            reading("gpu.0.vram.total", "bytes", 17179869184.0, Some("NVIDIA GeForce RTX 4070 Ti SUPER")),
            reading("gpu.1.usage", "%", 3.0, Some("AMD Radeon(TM) Graphics")),
            reading("gpu.1.vram.total", "bytes", 0.0, None), // 0 is not a size
            reading("gpu.x.temp", "C", 1.0, None),
        ]);
        let g = gpus_from_snapshot(&s);
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].i, g[0].device.as_deref(), g[0].vram_total), (0, Some("NVIDIA GeForce RTX 4070 Ti SUPER"), Some(17179869184.0)));
        assert_eq!((g[1].i, g[1].device.as_deref(), g[1].vram_total), (1, Some("AMD Radeon(TM) Graphics"), None));
    }

    fn adapter(luid: u64, name: Option<&str>, total: Option<u64>, used: Option<u64>) -> AdapterSample {
        AdapterSample { luid, name: name.map(String::from), dedicated_total: total, dedicated_used: used }
    }
    fn gpu(i: u32, device: Option<&str>, total: Option<u64>) -> GpuIn {
        GpuIn { i, device: device.map(String::from), vram_total: total.map(|t| t as f64) }
    }

    #[test]
    fn adapters_match_gpus_by_name_then_by_size() {
        let nv = "NVIDIA GeForce RTX 4070 Ti SUPER";
        // by name, in any order, whatever the case or punctuation
        let a = [adapter(2, Some("AMD Radeon(TM) Graphics"), Some(512 * MIB), None), adapter(1, Some("NVIDIA GeForce RTX 4070 Ti SUPER"), Some(16 * GIB), None)];
        let g = [gpu(0, Some(nv), Some(16 * GIB)), gpu(1, Some("amd radeon tm graphics"), Some(512 * MIB))];
        assert_eq!(match_gpus(&a, &g), vec![Some(1), Some(0)]);
        // names that differ: by size, when the size is unique on both sides
        let a = [adapter(1, Some("Some Driver String"), Some(16 * GIB - 4 * MIB), None), adapter(2, Some("Other"), Some(512 * MIB), None)];
        let g = [gpu(0, Some(nv), Some(16 * GIB)), gpu(1, Some("AMD Radeon(TM) Graphics"), Some(2 * GIB))];
        assert_eq!(match_gpus(&a, &g), vec![Some(0), None], "within 3 %: the 16 GiB card; the 512 MiB adapter is nobody's");
        // two identical cards cannot be told apart by name, nor by size: nothing is guessed
        let a = [adapter(1, Some(nv), Some(16 * GIB), None), adapter(2, Some(nv), Some(16 * GIB), None)];
        let g = [gpu(0, Some(nv), Some(16 * GIB)), gpu(1, Some(nv), Some(16 * GIB))];
        assert_eq!(match_gpus(&a, &g), vec![None, None]);
        // a missing name and a missing size: unmatched
        assert_eq!(match_gpus(&[adapter(1, None, None, None)], &[gpu(0, None, None)]), vec![None]);
        // nothing to match against
        assert_eq!(match_gpus(&[adapter(1, Some(nv), None, None)], &[]), vec![None]);
        // a short stub is not "inside" a long name
        assert_eq!(match_gpus(&[adapter(1, Some("Radeon"), None, None)], &[gpu(0, Some("AMD Radeon(TM) Graphics"), None)]), vec![None]);
    }

    fn proc(pid: u32, luid: u64, mib: u64, name: Option<&str>) -> ProcessSample {
        ProcessSample { pid, luid, dedicated: mib * MIB, name: name.map(String::from) }
    }

    #[test]
    fn the_answer_lists_the_biggest_processes_per_adapter_and_counts_them_all() {
        let nv = "NVIDIA GeForce RTX 4070 Ti SUPER";
        let mut processes = vec![];
        // 12 processes on the card, from 10 MiB to 1 GiB+
        for k in 0..12u64 {
            processes.push(proc(100 + k as u32, 1, 10 + k * 100, Some(&format!("app{k}.exe"))));
        }
        processes.push(proc(500, 2, 40, Some("x.exe")));
        let sample = GpuMemSample { adapters: vec![adapter(1, Some(nv), Some(16 * GIB), Some(5 * GIB)), adapter(2, Some("AMD Radeon(TM) Graphics"), Some(512 * MIB), Some(100 * MIB))], processes };
        let m = assemble(&sample, &[gpu(0, Some(nv), Some(16 * GIB)), gpu(1, Some("AMD Radeon(TM) Graphics"), Some(512 * MIB))], "2026-12-01T10:00:00+07:00".into());
        assert_eq!(m.note, "Shared memory counts under each process.");
        assert_eq!(m.adapters.len(), 2);
        let d = &m.adapters[0];
        assert_eq!((d.gpu, d.luid.as_str(), d.dedicated_used, d.dedicated_total), (Some(0), "0x00000000_0x00000001", Some(5 * GIB), Some(16 * GIB)));
        assert_eq!(d.process_count, 12, "all twelve hold something");
        assert_eq!(d.processes.len(), TOP_N, "cut to the biggest eight");
        assert_eq!(d.processes[0].dedicated, (10 + 11 * 100) * MIB, "largest first");
        assert!(d.processes.windows(2).all(|w| w[0].dedicated >= w[1].dedicated));
        assert_eq!(d.processes[0].name.as_deref(), Some("app11.exe"));
        assert_eq!(m.adapters[1].gpu, Some(1));
        assert_eq!(m.adapters[1].processes.len(), 1);
    }

    #[test]
    fn small_processes_count_but_are_not_listed_and_a_process_shows_up_per_adapter() {
        let nv = "NVIDIA GeForce RTX 4070 Ti SUPER";
        let sample = GpuMemSample {
            adapters: vec![adapter(1, Some(nv), Some(16 * GIB), None), adapter(2, Some("AMD Radeon(TM) Graphics"), None, None)],
            processes: vec![
                proc(10, 1, 300, Some("a.exe")),
                proc(10, 2, 100, Some("a.exe")), // the same process on the other adapter: listed there too (shared buffers count under each)
                proc(11, 1, 15, Some("tiny.exe")),
                proc(12, 1, 0, None),
                proc(13, 1, 16, None), // exactly the threshold is listed, without a name
            ],
        };
        let m = assemble(&sample, &[gpu(0, Some(nv), None), gpu(1, Some("AMD Radeon(TM) Graphics"), None)], "t".into());
        let d = &m.adapters[0];
        assert_eq!(d.process_count, 3, "a.exe, tiny.exe and the 16 MiB one; the 0 byte one is not a user");
        assert_eq!(d.processes.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![10, 13]);
        assert_eq!(d.processes[1].name, None);
        assert_eq!(m.adapters[1].processes.iter().map(|p| p.pid).collect::<Vec<_>>(), vec![10]);
    }

    #[test]
    fn unmatched_adapters_are_kept_only_when_something_uses_them() {
        // a software renderer with nothing on it is dropped; an adapter nobody can name but with processes stays, gpu null, after the matched ones
        let nv = "NVIDIA GeForce RTX 4070 Ti SUPER";
        let sample = GpuMemSample {
            adapters: vec![adapter(5, Some("Microsoft Basic Render Driver"), None, Some(0)), adapter(3, None, None, None), adapter(1, Some(nv), None, Some(1))],
            processes: vec![proc(7, 3, 64, Some("mystery.exe")), proc(8, 9, 32, None)],
        };
        let m = assemble(&sample, &[gpu(0, Some(nv), None)], "t".into());
        let order: Vec<(Option<u32>, &str)> = m.adapters.iter().map(|a| (a.gpu, a.luid.as_str())).collect();
        assert_eq!(order, vec![(Some(0), "0x00000000_0x00000001"), (None, "0x00000000_0x00000003"), (None, "0x00000000_0x00000009")]);
        // an adapter only a process names still gets an entry
        assert_eq!(m.adapters[2].processes[0].pid, 8);
    }

    #[test]
    fn nothing_sampled_is_an_empty_answer_with_the_note() {
        let m = assemble(&GpuMemSample::default(), &[gpu(0, Some("x"), None)], "t".into());
        assert!(m.adapters.is_empty());
        assert_eq!(m.note, NOTE);
    }

    #[test]
    fn the_demo_machine_matches_the_sensor_fixture_and_the_contract_fixture() {
        let fx: GpuMemory = serde_json::from_str(include_str!("../../../fixtures/json/gpu_memory.json")).unwrap();
        let sensors: Snapshot = serde_json::from_str(crate::fakes::FIX_SNAPSHOT).unwrap();
        let gpus = gpus_from_snapshot(&sensors);
        assert_eq!(gpus.iter().map(|g| g.i).collect::<Vec<_>>(), vec![0, 1], "the sensor fixture has the discrete and the integrated GPU");
        let m = assemble(&FakeGpuMem::demo().sample(), &gpus, fx.ts.clone());
        assert_eq!(m.adapters.iter().map(|a| a.gpu).collect::<Vec<_>>(), vec![Some(0), Some(1)]);
        assert_eq!(m.adapters[0].name, fx.adapters[0].name);
        assert_eq!(m.adapters[0].processes[0].name.as_deref(), Some("game.exe"));
        assert!(m.adapters[0].processes.iter().all(|p| p.dedicated >= MIN_PROCESS_BYTES) && m.note == fx.note);
    }

    #[tokio::test]
    async fn the_counters_are_read_at_most_every_interval_and_by_one_caller_at_a_time() {
        let fake = Arc::new(FakeGpuMem::demo());
        let svc = Arc::new(GpuMemService::new(Some(fake.clone())).with_min_interval(Duration::from_millis(300)));
        // six callers at once share one read
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let s = svc.clone();
            tasks.push(tokio::spawn(async move { s.sample().await }));
        }
        for t in tasks {
            assert!(t.await.unwrap().is_some());
        }
        assert_eq!(fake.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        svc.sample().await.unwrap();
        assert_eq!(fake.calls.load(std::sync::atomic::Ordering::SeqCst), 1, "still inside the interval");
        tokio::time::sleep(Duration::from_millis(350)).await;
        svc.sample().await.unwrap();
        assert_eq!(fake.calls.load(std::sync::atomic::Ordering::SeqCst), 2, "a new read after the interval");
    }

    #[tokio::test]
    async fn no_source_means_no_sample_and_a_new_source_replaces_the_cache() {
        let svc = GpuMemService::new(None);
        assert!(!svc.has_source());
        assert!(svc.sample().await.is_none());
        let a = Arc::new(FakeGpuMem::new(GpuMemSample { adapters: vec![adapter(1, Some("A"), None, None)], processes: vec![] }));
        svc.set_source(a);
        assert_eq!(svc.sample().await.unwrap().adapters[0].name.as_deref(), Some("A"));
        svc.set_source(Arc::new(FakeGpuMem::new(GpuMemSample { adapters: vec![adapter(2, Some("B"), None, None)], processes: vec![] })));
        assert_eq!(svc.sample().await.unwrap().adapters[0].name.as_deref(), Some("B"), "not the cached sample of the old source");
    }

    #[tokio::test]
    async fn a_source_that_hangs_gives_nothing_instead_of_stalling_the_caller() {
        struct Slow;
        impl GpuMemSource for Slow {
            fn sample(&self) -> GpuMemSample {
                std::thread::sleep(SAMPLE_TIMEOUT + Duration::from_millis(400));
                GpuMemSample::default()
            }
        }
        let svc = GpuMemService::new(Some(Arc::new(Slow)));
        let t = Instant::now();
        assert!(svc.sample().await.is_none());
        assert!(t.elapsed() < SAMPLE_TIMEOUT + Duration::from_millis(300), "{:?}", t.elapsed());
    }

    /// Read-only: asks this PC's own counters and graphics kernel once. Needs no rights and changes nothing. A PC without the GPU counters
    /// gives an empty sample, which is a valid answer; the test then only checks that nothing was invented.
    #[cfg(windows)]
    #[test]
    fn this_machines_counters_give_a_sane_sample_or_none() {
        let src = PdhGpuMem::new();
        let s = src.sample();
        eprintln!("gpu adapters: {:?}", s.adapters);
        eprintln!("gpu processes: {} (largest {:?})", s.processes.len(), s.processes.iter().map(|p| p.dedicated).max());
        for a in &s.adapters {
            assert!(a.dedicated_used.is_none_or(|u| u < 1024 * GIB), "{a:?}");
            assert!(a.dedicated_total.is_none_or(|t| t > 0), "{a:?}");
        }
        for p in &s.processes {
            if p.dedicated < MIN_PROCESS_BYTES {
                assert!(p.name.is_none(), "names are only looked up for the processes that can reach the list");
            }
        }
        // the whole path with made-up GPUs: it must not panic and never lists more than TOP_N per adapter
        let m = assemble(&s, &[], "t".into());
        assert!(m.adapters.iter().all(|a| a.processes.len() <= TOP_N));
    }
}
