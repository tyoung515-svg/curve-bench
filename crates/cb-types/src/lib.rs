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
    /// "up" | "down" | "n/a" (Linux has no bridge)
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
    /// "C" | "W" | "A" | "V" | "MHz" | "%" | "bytes" | "rpm"
    pub unit: String,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<u32>,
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
pub enum EventKind { WheaCorrected, WheaFatal, UncleanShutdown, TestFail, TempWarn, TempStop, DimmTemp, BridgeDown }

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
    #[test] fn live_tune() { let _: LiveTune = serde_json::from_str(&load("live_tune.json")).unwrap(); }
    #[test] fn bios_tune() { let _: BiosTune = serde_json::from_str(&load("bios_tune.json")).unwrap(); }
    #[test] fn events() { let _: Vec<Event> = serde_json::from_str(&load("events.json")).unwrap(); }
    #[test] fn recipe() { let _: Recipe = serde_json::from_str(&load("recipe_corecycler.json")).unwrap(); }
    #[test] fn ledger() { let _: Vec<LedgerRow> = serde_json::from_str(&load("ledger.json")).unwrap(); }
}
