//! Shared wire types for Curve Bench v1. Source of truth for docs/CONTRACTS.md.
//! Change a type here, in CONTRACTS.md and in fixtures/json together.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u32 = 1;
pub const PIPE_NAME: &str = r"\\.\pipe\curve-bench";
pub const UNIX_SOCKET: &str = "/run/curve-bench/benchd.sock";

/// RFC 3339 timestamp with offset, kept as a string on the wire.
pub type Ts = String;

pub mod err {
    pub const NOT_IN_V1: i64 = -32001;
    pub const UNSUPPORTED: i64 = -32002;
    pub const LIMIT_REFUSED: i64 = -32003;
    pub const BUSY: i64 = -32004;
    pub const BRIDGE_DOWN: i64 = -32005;
    pub const NOT_FOUND: i64 = -32006;
}

// ---------- JSON-RPC envelope ----------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

// ---------- system.info ----------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub v: u32,
    pub cpu: CpuInfo,
    pub board: BoardInfo,
    pub smu_version: Option<String>,
    pub os: String,
    pub caps: Caps,
    pub benchd_version: String,
    /// "up" | "down" | "n/a" (no bridge in this build; Linux reports "up": benchd's in-process sysfs bridge)
    pub bridge: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CpuInfo { pub name: String, pub codename: String, pub cores: u32, pub threads: u32, pub ccds: u32 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardInfo { pub vendor: String, pub model: String, pub bios_version: String, pub bios_date: Option<String> }

/// Probed at start. An SMU capability is true only if the command returned status OK.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Caps {
    pub co_read: bool, pub co_write: bool,
    pub pbo_read: bool, pub pbo_write: bool,
    pub shaper_read: bool, pub shaper_write: bool,
    pub nvram_read: bool,
    /// e.g. "asus-ocmr/1804"; None when no layout is known for this board/BIOS
    pub ifr_layout: Option<String>,
    pub sensors: bool, pub dimm_temps: bool,
    pub fans_read: bool, pub fans_write: bool,
}

// ---------- sensors ----------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reading {
    pub id: String,
    pub label: String,
    pub group: String,
    /// "C" | "W" | "A" | "V" | "MHz" | "%" | "bytes" | "B/s" | "rpm"
    pub unit: String,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<u32>,
    /// 0.2: the hardware's own name ("AMD Ryzen 9 9950X", "NVIDIA GeForce RTX 4070 Ti SUPER", "WD_BLACK SN850X 2000GB"),
    /// set on every cpu/gpu/drive/disk reading the source can name. Old readers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// 0.2: `Some(true)` only on readings of an integrated GPU; absent otherwise (never `Some(false)` on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrated: Option<bool>,
    /// 0.2 fix: where the value came from, `"lhm"` (LibreHardwareMonitor) or `"hwinfo"` (HWiNFO shared memory); on Linux
    /// `"msr"` (APERF effective clocks) or `"pm_table"` (SMU PM table via ryzen_smu). Set only on readings where
    /// the origin changes what the number means (`cpu.core.<n>.eff_clock`, `cpu.core.<n>.vid`, `cpu.vid`); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl Reading {
    /// A reading with no `core`, `device`, `integrated` or `source` (the common case in tests and in benchd's own readings).
    pub fn new(id: impl Into<String>, label: impl Into<String>, group: impl Into<String>, unit: impl Into<String>, value: f64) -> Self {
        Reading { id: id.into(), label: label.into(), group: group.into(), unit: unit.into(), value, core: None, device: None, integrated: None, source: None }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot { pub ts: Ts, pub readings: Vec<Reading> }

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Stat { pub min: f64, pub avg: f64, pub max: f64, pub n: u64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsResult { pub since: Ts, pub stats: BTreeMap<String, Stat> }

// ---------- tune ----------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pbo {
    pub ppt_w: Option<f64>, pub tdc_a: Option<f64>, pub edc_a: Option<f64>,
    pub scalar: Option<f64>, pub tctl_max_c: Option<f64>, pub boost_override_mhz: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CellState { Auto, Enabled, Disabled }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShaperCell {
    pub state: CellState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<i32>,
}

/// 5 frequency tiers (Min, Low, Med, High, Max) x 3 temperature bands (low, med, high).
pub type ShaperGrid = [[ShaperCell; 3]; 5];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveTune {
    pub read_at: Ts,
    pub co: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub co_reason: Option<String>,
    pub pbo: Option<Pbo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pbo_reason: Option<String>,
    pub shaper: Option<ShaperGrid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaper_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BiosSetting {
    pub form: String,
    pub prompt: String,
    /// ASUS typed-text value when the setting has one, else the decoded option/number as text
    pub text: String,
    pub raw: Option<i64>,
    pub offset: u32,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BiosTune {
    pub read_at: Ts,
    pub bios_version: String,
    pub var: String,
    pub guid: String,
    pub layout: String,
    pub co_mode: Option<String>,
    pub co: Option<Vec<i32>>,
    pub pbo: Option<Pbo>,
    pub shaper: Option<ShaperGrid>,
    pub settings: Vec<BiosSetting>,
}

// ---------- events ----------
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level { Ok, Warn, Fail }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind { WheaCorrected, WheaFatal, UncleanShutdown, TestFail, TempWarn, TempStop, DimmTemp, BridgeDown, GpuXid }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub ts: Ts,
    pub level: Level,
    pub kind: EventKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub core: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cpu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bank: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bank_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub status: Option<String>,
    pub detail: String,
    pub profile: Option<String>,
    pub source: String,
}

// ---------- bench ----------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestDef {
    pub id: String,
    pub name: String,
    /// "builtin" | "recipe"
    pub kind: String,
    pub params: serde_json::Value,
    pub destructive: bool,
    /// 0.2: which part of the Bench page the test belongs to: "quick" | "soak" | "memory". Absent = "quick" (older helpers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Launch {
    pub exe: String,
    pub args: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recipe {
    pub id: String,
    pub tool: String,
    pub launch: Launch,
    /// {"log_glob": "...", "pattern": "..."}
    pub done: serde_json::Value,
    /// {"patterns": [...], "whea": bool, "unclean_shutdown": bool}
    pub fail: serde_json::Value,
    /// {"pattern": "..."|null}
    pub result: serde_json::Value,
    pub timeout_min: u32,
    pub approved_by: Option<String>,
    pub approved_at: Option<Ts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState { Running, Passed, Failed, Stopped }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunProgress {
    pub run_id: String,
    pub test: String,
    pub state: RunState,
    pub pct: f64,
    pub crumb: String,
    pub started: Ts,
    pub ended: Option<Ts>,
    pub result: Option<serde_json::Value>,
}

// ---------- core probe (0.2) ----------
/// One core's line of the core probe. Each field is the mean over the counted samples; a field whose sensor was absent
/// is `None` and is left out of the JSON (never 0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeCore {
    pub core: u32,
    /// How many samples the means are over.
    pub samples: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub eff_mhz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub clock_mhz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub usage_pct: Option<f64>,
    /// Mean usage of the core's LESS busy thread (`cpu.core.<n>.usage_min`): about 100 when both SMT siblings were loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")] pub usage_min_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub vid_v: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub power_w: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tctl_c: Option<f64>,
    /// Temperature of the core's own CCD.
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ccd_temp_c: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub vcore_v: Option<f64>,
}

/// The load a probe put on every core (`load` param of the `probe` test). Probes are only compared with probes of the same kind.
pub mod probe_load {
    /// The pinned xorshift spin (the default).
    pub const SPIN: &str = "spin";
    /// An AVX2/FMA-style loop that draws more power per core, so clock stretching can show.
    pub const HEAVY: &str = "heavy";
    /// The spin with the power plan's maximum processor state capped, so the cores sit in a low frequency band.
    pub const LOW: &str = "low";
    pub const ALL: [&str; 3] = [SPIN, HEAVY, LOW];
}

/// `RunProgress.result` of a passed `probe` run (it also carries the usual run keys) and `data.probe` of its ledger row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub secs_per_core: u32,
    /// e.g. "2 threads (both SMT siblings), spin, pinned" ("1 thread, spin, pinned" on a CPU without SMT)
    pub load: String,
    pub profile: String,
    /// The load kind, `"spin"` | `"heavy"` | `"low"` (see [`probe_load`]). Absent in a probe taken before the load options existed: that is a spin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_kind: Option<String>,
    /// Which code ran the `heavy` load: `"avx2+fma"` or `"scalar"` (a CPU without AVX2/FMA). Only on `heavy` probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// The power plan's maximum processor state (percent, AC) the `low` load ran under. Only on `low` probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cpu_state_pct: Option<u32>,
    pub cores: Vec<ProbeCore>,
}

// ---------- status components (0.2) ----------
/// The component ids of `status.get`, in display order. `helper` is the app's own view of its connection to benchd and is never sent by benchd.
pub mod status_id {
    pub const HELPER: &str = "helper";
    pub const BRIDGE: &str = "bridge";
    pub const DRIVER: &str = "driver";
    pub const HWINFO: &str = "hwinfo";
    pub const EVENTS: &str = "events";
    pub const BIOS: &str = "bios";
    pub const SMU: &str = "smu";
    /// Display order.
    pub const ALL: [&str; 7] = [HELPER, BRIDGE, DRIVER, HWINFO, EVENTS, BIOS, SMU];
}

/// `ok` working | `warn` working in part or about to stop | `fail` not working | `off` not running or not applicable (not a fault).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentState { Ok, Warn, Fail, Off }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusComponent {
    pub id: String,
    pub label: String,
    pub state: ComponentState,
    /// One plain sentence for the user, without volatile numbers.
    pub detail: String,
    /// When `state` last changed; absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Ts>,
    /// The app works without it: absence is `off`, never `warn` or `fail`.
    pub optional: bool,
}

/// `status.get` result and `status.update` params.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusResult {
    pub components: Vec<StatusComponent>,
}

/// Bridge command `status` (benchd <-> cb-bridge): the two things the lamps need that `hello` cannot give twice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeStatusReport {
    /// "ok" | "missing" | "error" (same string as `hello.pawnio`)
    pub pawnio: String,
    #[serde(default)]
    pub pawnio_detail: Option<String>,
    pub hwinfo: HwinfoShmReport,
    /// Which SMU driver `pawnio` describes: absent / "pawnio" (cb-bridge on Windows), "pawnio-intel" (benchd's own Windows
    /// bridge on an Intel CPU, IntelMSR module, no SMU), "pawnio-native" (benchd's own Windows
    /// bridge over PawnIO) or "ryzen_smu" (benchd's Linux bridge).
    /// Old bridges omit it, so absent means PawnIO.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
}

/// HWiNFO's shared memory as the bridge sees it right now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HwinfoShmReport {
    /// "ok" (present, live, polled at most 30 s ago) | "stale" (present, not live) | "off" (no mapping)
    pub state: String,
    /// Age of HWiNFO's poll time in seconds when there is a mapping.
    #[serde(default)]
    pub poll_age_s: Option<u64>,
    /// A HWiNFO process exists. Only looked up when `state` is not "ok"; `None` = not checked.
    #[serde(default)]
    pub running: Option<bool>,
    /// This bridge process has seen the mapping live at some earlier time.
    #[serde(default)]
    pub was_ok: bool,
    /// The bridge's own diagnostic for a state other than "ok".
    #[serde(default)]
    pub reason: Option<String>,
}

// ---------- overnight soaks (0.2) ----------
/// `RunProgress.result.live` while a soak runs (`soak_light`, `soak_idle`, `soak_heavy`). The result is `{"live": SoakLive}` until the
/// run ends, then the final result replaces it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakLive {
    /// The test id, e.g. "soak_light".
    pub kind: String,
    /// 1-based cycle (for `soak_heavy`: the iteration of the recipe).
    pub cycle: u32,
    /// "catch" | "idle-transition" | "idle" | "heavy"
    pub phase: String,
    /// What is running right now, e.g. "round 1 core 9 burst sec 3" or "idle sec 840".
    pub detail: String,
    pub elapsed_s: u64,
    pub remaining_s: u64,
    pub ends_at: Ts,
    /// Cycles finished so far.
    pub cycles_done: u32,
    /// WHEA events seen so far in this run.
    pub whea: u32,
}

/// WHEA events of a soak: the total and the count per core.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SoakWhea {
    pub total: u32,
    /// Core number (as text) -> count. Events that name no core are only in `total`.
    pub by_core: BTreeMap<String, u32>,
}

/// The power-plan check at the end of a soak.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SoakPower {
    /// Name of the active power plan, when it could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// AC sleep timeout of that plan in minutes; 0 = never. Absent when it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ac_sleep_min: Option<u32>,
    /// How long the PC had been idle (no keyboard or mouse) when the soak ended, in minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_min: Option<u32>,
    /// "last_input" (the console session's last input time) | "run_length" (not known: the length of the run is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_source: Option<String>,
    /// True when the PC is idle-eligible for longer than the sleep timeout: it may sleep as soon as the soak lets go.
    pub may_sleep: bool,
    /// "the PC may go to sleep right after this run" when `may_sleep`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One iteration of the recipe in a `soak_heavy` run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakIteration {
    pub n: u32,
    /// "passed" | "failed" | "stopped" | "cut_at_end"
    pub outcome: String,
    pub seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `RunProgress.result.soak` of a finished (or stopped, or failed) soak, and `data.summary` of its ledger run row. A soak that a
/// freeze cut short gets the same object from its crumb log, with `interrupted: true` (peak temperatures are then only what the
/// crumb lines carried).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakSummary {
    pub kind: String,
    /// "finished" | "stopped" | "aborted" | "interrupted"
    pub outcome: String,
    pub planned_hours: f64,
    pub ran_hours: f64,
    /// Cycles started (the last one may be partial).
    pub cycles: u32,
    pub cycles_complete: u32,
    pub whea: SoakWhea,
    /// Kernel-Power 41 events since the run began.
    pub unclean_shutdowns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tctl_peak_c: Option<f64>,
    /// CCD index (as text) -> peak temperature of `cpu.ccd<k>.temp`.
    #[serde(default)]
    pub ccd_peak_c: BTreeMap<String, f64>,
    /// DIMM slot (as text, e.g. "A2") -> peak temperature of `mem.dimm.<slot>.temp`. Empty when the machine has no DIMM sensors.
    #[serde(default)]
    pub dimm_peak_c: BTreeMap<String, f64>,
    /// "held" | "not_held: <why>" | "not_available: <why>"
    pub keep_awake: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<SoakPower>,
    /// `soak_heavy`: how each iteration of the recipe ended (the last 40).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iterations: Vec<SoakIteration>,
    /// `true` for a summary rebuilt from a crumb log after a freeze.
    #[serde(default, skip_serializing_if = "is_false")]
    pub interrupted: bool,
    /// One line for the Bench page and the ledger note.
    pub text: String,
}

fn is_false(b: &bool) -> bool {
    !*b
}

// ---------- GPU memory (0.2) ----------
/// `gpu.memory`: what Windows' own counters say about GPU memory, per adapter and per process. See "GPU memory (0.2)" in docs/CONTRACTS.md.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuMemory {
    pub ts: String,
    pub adapters: Vec<GpuMemAdapter>,
    /// Always carries "Shared memory counts under each process." (the UI shows it next to the list).
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuMemAdapter {
    /// `i` of the `gpu.<i>.*` sensors this adapter is, matched by name then by memory size; `null` when it could not be matched.
    pub gpu: Option<u32>,
    /// The adapter's LUID as `0x<high>_0x<low>` (8 hex digits each), the key the Windows counters use.
    pub luid: String,
    /// The adapter's own name from the graphics driver's registry string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Dedicated video memory of the adapter, bytes (the graphics kernel's segment size).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_total: Option<u64>,
    /// Dedicated memory the applications hold on this adapter according to Windows (`\GPU Adapter Memory(*)\Dedicated Usage`), bytes.
    /// Not the driver's "total - free" (`gpu.<i>.vram.used`), which reads higher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedicated_used: Option<u64>,
    /// The biggest dedicated-memory users on this adapter, largest first (at most 8, each at least 16 MiB).
    pub processes: Vec<GpuMemProcess>,
    /// How many processes hold any dedicated memory on this adapter (the list above is cut).
    pub process_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuMemProcess {
    pub pid: u32,
    /// The executable's file name (no path, no command line); absent when the process list did not have it any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Dedicated memory this process holds on the adapter, bytes (`\GPU Process Memory(*)\Dedicated Usage`).
    pub dedicated: u64,
}

// ---------- ledger ----------
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerRow {
    pub id: String,
    /// "run" | "event" | "profile"
    pub kind: String,
    pub ts: Ts,
    pub profile: Option<String>,
    pub data: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn load(name: &str) -> String {
        std::fs::read_to_string(format!("{}/../../fixtures/json/{}", env!("CARGO_MANIFEST_DIR"), name)).unwrap()
    }
    #[test] fn system_info() { let _: SystemInfo = serde_json::from_str(&load("system_info.json")).unwrap(); }
    #[test] fn snapshot() { let _: Snapshot = serde_json::from_str(&load("snapshot.json")).unwrap(); }
    #[test] fn probe_result() { let _: ProbeResult = serde_json::from_str(&load("probe_result.json")).unwrap(); }
    #[test]
    fn gpu_memory_fixture_follows_the_contract() {
        let m: GpuMemory = serde_json::from_str(&load("gpu_memory.json")).unwrap();
        assert!(m.note.contains("Shared memory counts under each process"), "{}", m.note);
        assert!(chrono_like(&m.ts));
        // the discrete GPU of the sensor fixture is matched; the integrated one too
        let gpus: Vec<Option<u32>> = m.adapters.iter().map(|a| a.gpu).collect();
        assert_eq!(gpus, vec![Some(0), Some(1)]);
        for a in &m.adapters {
            let luid = a.luid.as_bytes();
            assert!(a.luid.len() == 21 && a.luid.starts_with("0x") && &a.luid[10..13] == "_0x" && luid[2..10].iter().chain(luid[13..].iter()).all(|b| b.is_ascii_hexdigit()), "luid {}", a.luid);
            assert!(a.processes.len() <= 8 && a.processes.len() as u32 <= a.process_count);
            assert!(a.processes.windows(2).all(|w| w[0].dedicated >= w[1].dedicated), "largest first");
            assert!(a.processes.iter().all(|p| p.dedicated >= 16 * 1024 * 1024));
        }
        // the mock's process names are made up (the fixture is public); a field that is absent stays absent on the wire
        let json = serde_json::to_value(GpuMemProcess { pid: 1, name: None, dedicated: 5 }).unwrap();
        assert!(json.get("name").is_none());
        let none = serde_json::to_value(GpuMemAdapter { gpu: None, luid: "0x00000000_0x00000001".into(), name: None, dedicated_total: None, dedicated_used: None, processes: vec![], process_count: 0 }).unwrap();
        assert!(none["gpu"].is_null(), "an unmatched adapter says gpu: null, the key is there");
        assert!(none.get("name").is_none() && none.get("dedicated_used").is_none());
    }
    /// RFC 3339 enough for a fixture check: `2026-12-01T10:00:00+07:00`.
    fn chrono_like(ts: &str) -> bool {
        ts.len() >= 20 && ts.as_bytes()[4] == b'-' && ts.as_bytes()[10] == b'T'
    }
    #[test] fn live_tune() { let _: LiveTune = serde_json::from_str(&load("live_tune.json")).unwrap(); }
    #[test] fn bios_tune() { let _: BiosTune = serde_json::from_str(&load("bios_tune.json")).unwrap(); }
    #[test] fn events() { let _: Vec<Event> = serde_json::from_str(&load("events.json")).unwrap(); }
    #[test] fn recipe() { let _: Recipe = serde_json::from_str(&load("recipe_corecycler.json")).unwrap(); }
    #[test] fn ledger() { let _: Vec<LedgerRow> = serde_json::from_str(&load("ledger.json")).unwrap(); }
    #[test] fn test_defs() { let _: Vec<TestDef> = serde_json::from_str(&load("test_defs.json")).unwrap(); }

    // ---- 0.2: device / integrated on Reading, the new sensor ids, the probe result ----

    fn snap() -> Snapshot { serde_json::from_str(&load("snapshot.json")).unwrap() }
    fn find<'a>(s: &'a Snapshot, id: &str) -> &'a Reading { s.readings.iter().find(|r| r.id == id).unwrap_or_else(|| panic!("fixture has no {id}")) }

    #[test]
    fn snapshot_fixture_has_the_0_2_ids_with_the_contract_units() {
        let s = snap();
        let expect = [
            ("cpu.core.0.power", "W"), ("cpu.core.15.power", "W"),
            ("gpu.0.core_clock", "MHz"), ("gpu.0.mem_clock", "MHz"), ("gpu.0.vcore", "V"), ("gpu.0.mem_temp", "C"),
            ("gpu.0.fan.1.rpm", "rpm"), ("gpu.0.fan.2.rpm", "rpm"),
            ("drive.0.read_total", "bytes"), ("drive.0.write_total", "bytes"),
            ("disk.0.read_rate", "B/s"), ("disk.0.write_rate", "B/s"), ("disk.0.busy", "%"),
            ("gpu.1.temp", "C"), ("gpu.1.core_clock", "MHz"), ("gpu.1.usage", "%"),
        ];
        for (id, unit) in expect {
            assert_eq!(find(&s, id).unit, unit, "{id}");
        }
        // 16 cores, each with a power reading that names its core
        for n in 0..16u32 {
            assert_eq!(find(&s, &format!("cpu.core.{n}.power")).core, Some(n));
        }
        let mut ids: Vec<&str> = s.readings.iter().map(|r| r.id.as_str()).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "no id twice");
    }

    #[test]
    fn device_names_and_the_integrated_flag() {
        let s = snap();
        assert_eq!(find(&s, "cpu.tctl").device.as_deref(), Some("AMD Ryzen 9 9950X"));
        assert_eq!(find(&s, "cpu.core.3.power").device.as_deref(), Some("AMD Ryzen 9 9950X"));
        assert_eq!(find(&s, "gpu.0.temp").device.as_deref(), Some("NVIDIA GeForce RTX 4070 Ti SUPER"));
        assert_eq!(find(&s, "drive.0.temp").device.as_deref(), Some("WD_BLACK SN850X 2000GB"));
        // drive.<i> (LHM) and disk.<n> (PDH) are different namespaces joined by device name, not by index
        assert_eq!(find(&s, "disk.0.busy").device, find(&s, "drive.0.temp").device);
        assert_eq!(find(&s, "disk.0.busy").label, "0 C:");
        assert_eq!(find(&s, "disk.0.busy").group, "drives");
        // the iGPU: every gpu.1 reading says so, the discrete GPU never does
        let igpu: Vec<&Reading> = s.readings.iter().filter(|r| r.id.starts_with("gpu.1.")).collect();
        assert!(igpu.len() >= 5);
        for r in &igpu {
            assert_eq!(r.integrated, Some(true), "{}", r.id);
            assert_eq!(r.device.as_deref(), Some("AMD Radeon(TM) Graphics"), "{}", r.id);
        }
        assert!(s.readings.iter().filter(|r| r.id.starts_with("gpu.0.")).all(|r| r.integrated.is_none()));
    }

    #[test]
    fn source_marks_where_effective_clock_and_vid_came_from() {
        let s = snap();
        // the fixture is the machine with HWiNFO's shared memory on
        for n in 0..16u32 {
            assert_eq!(find(&s, &format!("cpu.core.{n}.eff_clock")).source.as_deref(), Some("hwinfo"), "core {n}");
            let vid = find(&s, &format!("cpu.core.{n}.vid"));
            assert_eq!((vid.unit.as_str(), vid.source.as_deref(), vid.core), ("V", Some("hwinfo"), Some(n)));
            assert!(vid.value > 1.0, "a real VID, not the bogus 0.2-0.3 V LibreHardwareMonitor gives on Zen 5");
            // usage_min is the less busy thread: never above the busier one
            let (lo, hi) = (find(&s, &format!("cpu.core.{n}.usage_min")), find(&s, &format!("cpu.core.{n}.usage")));
            assert_eq!((lo.unit.as_str(), lo.core), ("%", Some(n)));
            assert!(lo.value <= hi.value, "core {n}");
        }
        assert_eq!(find(&s, "cpu.vid").source.as_deref(), Some("hwinfo"));
        let top = (0..16u32).map(|n| find(&s, &format!("cpu.core.{n}.vid")).value).fold(0.0, f64::max);
        assert_eq!(find(&s, "cpu.vid").value, top, "cpu.vid is the max of the per-core VIDs");
        // other readings carry no source
        assert!(s.readings.iter().filter(|r| r.source.is_some()).all(|r| r.id.ends_with(".eff_clock") || r.id.ends_with(".vid")));
        // and the field is optional and round-trips
        let old: Reading = serde_json::from_str(r#"{"id":"cpu.core.0.eff_clock","label":"x","group":"cores","unit":"MHz","value":5000,"core":0}"#).unwrap();
        assert_eq!(old.source, None);
        assert!(serde_json::to_value(&old).unwrap().get("source").is_none());
        let mut r = Reading::new("cpu.core.0.eff_clock", "Core 0 effective", "cores", "MHz", 5790.0);
        r.source = Some("lhm".into());
        let back: Reading = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(back.source.as_deref(), Some("lhm"));
    }

    #[test]
    fn new_reading_fields_are_optional_on_the_wire() {
        // an old producer (no device, no integrated) still parses
        let old: Reading = serde_json::from_str(r#"{"id":"cpu.tctl","label":"CPU Tctl","group":"cpu","unit":"C","value":52.4}"#).unwrap();
        assert_eq!((old.device.clone(), old.integrated), (None, None));
        // and absent fields stay absent when written back (an old reader must not see nulls it did not ask for)
        let v = serde_json::to_value(&old).unwrap();
        assert!(v.get("device").is_none() && v.get("integrated").is_none() && v.get("core").is_none(), "{v}");
        let mut r = Reading::new("gpu.1.temp", "iGPU", "gpu", "C", 41.0);
        r.device = Some("AMD Radeon(TM) Graphics".into());
        r.integrated = Some(true);
        let back: Reading = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(back.device.as_deref(), Some("AMD Radeon(TM) Graphics"));
        assert_eq!(back.integrated, Some(true));
    }

    #[test]
    fn probe_result_fixture_matches_the_contract_shape() {
        let p: ProbeResult = serde_json::from_str(&load("probe_result.json")).unwrap();
        assert_eq!((p.secs_per_core, p.load.as_str(), p.profile.as_str()), (15, "2 threads (both SMT siblings), spin, pinned", "C10"));
        assert_eq!(p.cores.len(), 16);
        assert_eq!(p.cores.iter().map(|c| c.core).collect::<Vec<_>>(), (0..16).collect::<Vec<u32>>());
        assert!(p.cores.iter().all(|c| c.samples == 10 && c.eff_mhz.is_some() && c.ccd_temp_c.is_some()));
        // the first core is the contract's own example row (usage 99.6)
        let c0 = &p.cores[0];
        assert_eq!((c0.usage_pct, c0.eff_mhz, c0.clock_mhz, c0.vid_v, c0.power_w, c0.tctl_c, c0.ccd_temp_c, c0.vcore_v), (Some(99.6), Some(5612.0), Some(5725.0), Some(1.312), Some(11.8), Some(71.2), Some(69.0), Some(1.284)));
        // both SMT siblings were loaded: the less busy thread is almost as busy as the busier one
        assert_eq!(c0.usage_min_pct, Some(99.3));
        assert!(p.cores.iter().all(|c| c.usage_min_pct.is_some_and(|m| m > 99.0 && m <= c.usage_pct.unwrap())));
    }

    // ---- 0.2: status components ----

    #[test]
    fn status_fixture_parses_and_follows_the_contract_rules() {
        let s: StatusResult = serde_json::from_str(&load("status.json")).unwrap();
        // benchd never sends `helper`; the ids it does send are known and in display order, each once
        let ids: Vec<&str> = s.components.iter().map(|c| c.id.as_str()).collect();
        assert!(!ids.contains(&status_id::HELPER));
        let order: Vec<usize> = ids.iter().map(|i| status_id::ALL.iter().position(|a| a == i).unwrap_or_else(|| panic!("unknown id {i}"))).collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "display order, no id twice: {ids:?}");
        // an optional component is never warn or fail merely for being absent: only HWiNFO is optional here
        assert!(s.components.iter().filter(|c| c.optional).all(|c| c.id == status_id::HWINFO));
        // the fixture is the owner's machine: HWiNFO sharing, and the SMU lamp green because the BIOS read supplies the Curve Shaper the SMU cannot read
        let smu = s.components.iter().find(|c| c.id == status_id::SMU).unwrap();
        assert_eq!(smu.state, ComponentState::Ok);
        assert!(smu.since.is_some() && smu.detail == "CO from SMU, Shaper from BIOS (SMU 98.82.0).", "{}", smu.detail);
        assert!(s.components.iter().all(|c| c.state == ComponentState::Ok), "nothing amber on the owner's machine");
    }

    #[test]
    fn component_state_is_lowercase_on_the_wire_and_since_is_optional() {
        for (st, text) in [(ComponentState::Ok, "ok"), (ComponentState::Warn, "warn"), (ComponentState::Fail, "fail"), (ComponentState::Off, "off")] {
            let c = StatusComponent { id: "hwinfo".into(), label: "HWiNFO".into(), state: st, detail: "x".into(), since: None, optional: true };
            let v = serde_json::to_value(&c).unwrap();
            assert_eq!(v["state"], text);
            assert!(v.get("since").is_none(), "an unknown since is left out, not null: {v}");
            assert_eq!(serde_json::from_value::<StatusComponent>(v).unwrap(), c);
        }
        let bad = serde_json::from_str::<StatusComponent>(r#"{"id":"x","label":"x","state":"amber","detail":"","optional":false}"#);
        assert!(bad.is_err(), "states are exactly ok|warn|fail|off");
    }

    #[test]
    fn bridge_status_fixture_and_a_minimal_answer() {
        let r: BridgeStatusReport = serde_json::from_str(&load("bridge_status.json")).unwrap();
        assert_eq!((r.pawnio.as_str(), r.hwinfo.state.as_str(), r.hwinfo.was_ok, r.hwinfo.running), ("ok", "ok", true, None));
        // an answer that leaves out everything optional still parses
        let m: BridgeStatusReport = serde_json::from_str(r#"{"pawnio":"missing","hwinfo":{"state":"off"}}"#).unwrap();
        assert_eq!((m.pawnio_detail, m.hwinfo.poll_age_s, m.hwinfo.running, m.hwinfo.was_ok, m.hwinfo.reason), (None, None, None, false, None));
    }

    #[test]
    fn probe_result_fixtures_carry_the_load_kind() {
        // the spin fixture (the default) names its kind; an older probe without the field still parses and means spin
        let spin: ProbeResult = serde_json::from_str(&load("probe_result.json")).unwrap();
        assert_eq!((spin.load_kind.as_deref(), spin.kernel.as_deref(), spin.max_cpu_state_pct), (Some("spin"), None, None));
        let heavy: ProbeResult = serde_json::from_str(&load("probe_result_heavy.json")).unwrap();
        assert_eq!((heavy.load_kind.as_deref(), heavy.kernel.as_deref(), heavy.max_cpu_state_pct), (Some("heavy"), Some("avx2+fma"), None));
        assert!(heavy.load.contains("heavy"));
        let low: ProbeResult = serde_json::from_str(&load("probe_result_low.json")).unwrap();
        assert_eq!((low.load_kind.as_deref(), low.kernel.as_deref(), low.max_cpu_state_pct), (Some("low"), None, Some(50)));
        assert!(low.load.contains("max processor state 50 %"));
        for k in [spin.load_kind.as_deref(), heavy.load_kind.as_deref(), low.load_kind.as_deref()] {
            assert!(probe_load::ALL.contains(&k.unwrap()));
        }
        // a probe row written before the load options existed has none of the three fields, and they stay out of the JSON
        let old: ProbeResult = serde_json::from_str(r#"{"secs_per_core":15,"load":"2 threads (both SMT siblings), spin, pinned","profile":"C9","cores":[{"core":0,"samples":3}]}"#).unwrap();
        assert_eq!((old.load_kind.as_deref(), old.kernel.as_deref(), old.max_cpu_state_pct), (None, None, None));
        let v = serde_json::to_value(&old).unwrap();
        for k in ["load_kind", "kernel", "max_cpu_state_pct"] {
            assert!(v.get(k).is_none(), "{k} left out: {v}");
        }
        // and a round trip keeps them
        assert_eq!(serde_json::from_value::<ProbeResult>(serde_json::to_value(&low).unwrap()).unwrap(), low);
    }

    #[test]
    fn a_probe_core_leaves_out_the_sensors_it_did_not_have() {
        let c = ProbeCore { core: 2, samples: 3, eff_mhz: Some(5500.0), clock_mhz: None, usage_pct: None, usage_min_pct: None, vid_v: None, power_w: None, tctl_c: Some(70.0), ccd_temp_c: None, vcore_v: None };
        let v = serde_json::to_value(&c).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        assert_eq!(keys.len(), 4, "{keys:?}");
        for k in ["core", "samples", "eff_mhz", "tctl_c"] {
            assert!(keys.contains(&k), "{k} in {keys:?}");
        }
        let back: ProbeCore = serde_json::from_value(v).unwrap();
        assert_eq!(back, c);
    }

    // ---- 0.2: overnight soaks ----

    #[test]
    fn test_defs_fixture_has_the_soak_group_and_old_helpers_have_none() {
        let defs: Vec<TestDef> = serde_json::from_str(&load("test_defs.json")).unwrap();
        let ids: Vec<&str> = defs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["catch", "soak_light", "soak_idle", "soak_heavy"]);
        let group = |id: &str| defs.iter().find(|d| d.id == id).unwrap().group.clone();
        assert_eq!(group("catch").as_deref(), Some("quick"));
        for id in ["soak_light", "soak_idle", "soak_heavy"] {
            assert_eq!(group(id).as_deref(), Some("soak"), "{id}");
        }
        // a TestDef from a helper that predates `group` parses, and writes no `group` back
        let old: TestDef = serde_json::from_str(r#"{"id":"catch","name":"Catch test","kind":"builtin","params":{},"destructive":false}"#).unwrap();
        assert_eq!(old.group, None);
        assert!(serde_json::to_value(&old).unwrap().get("group").is_none());
        // the time and recipe param kinds the soak tests use
        let light = defs.iter().find(|d| d.id == "soak_light").unwrap();
        assert_eq!(light.params["until"]["type"], "time");
        assert_eq!(light.params["hours"], serde_json::json!({"type": "int", "default": 6, "min": 1, "max": 16}));
        assert_eq!(defs.iter().find(|d| d.id == "soak_heavy").unwrap().params["recipe"]["type"], "recipe");
    }

    #[test]
    fn soak_summary_fixture_round_trips_and_keeps_the_contract_keys() {
        let s: SoakSummary = serde_json::from_str(&load("soak_summary.json")).unwrap();
        assert_eq!((s.kind.as_str(), s.outcome.as_str(), s.cycles, s.cycles_complete), ("soak_light", "finished", 6, 6));
        assert_eq!(s.whea.by_core.get("3"), Some(&1));
        assert_eq!(s.ccd_peak_c.len(), 2);
        assert_eq!(s.dimm_peak_c.get("A2"), Some(&41.5));
        let p = s.power.as_ref().unwrap();
        assert!(p.may_sleep && p.note.as_deref().unwrap().contains("may go to sleep right after this run"));
        let v = serde_json::to_value(&s).unwrap();
        for k in ["kind", "outcome", "planned_hours", "ran_hours", "cycles", "cycles_complete", "whea", "unclean_shutdowns", "tctl_peak_c", "ccd_peak_c", "dimm_peak_c", "keep_awake", "power", "text"] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert!(v.get("interrupted").is_none() && v.get("iterations").is_none(), "optional parts are left out");
        let back: SoakSummary = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn soak_live_round_trips() {
        let l = SoakLive { kind: "soak_light".into(), cycle: 3, phase: "idle".into(), detail: "idle sec 840".into(), elapsed_s: 11320, remaining_s: 10280, ends_at: "2026-12-02T09:00:00+07:00".into(), cycles_done: 2, whea: 0 };
        let back: SoakLive = serde_json::from_value(serde_json::to_value(&l).unwrap()).unwrap();
        assert_eq!(back, l);
    }
}
