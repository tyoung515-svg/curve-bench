//! Backend traits. benchd owns the wiring and the limits; the other crates (and the OS) supply the implementations:
//!
//! | trait | real implementation |
//! |---|---|
//! | [`HwBridge`] | `bridge::BridgeClient` (spawns and supervises `cb-bridge.exe`, the C# bridge in `bridge/`) |
//! | [`BiosReader`] | `crates/bios`, wired in `bios_real` |
//! | [`EventSource`], [`Ledger`] | `crates/events`, `crates/ledger`, wired in `events_real` and `ledger_real` |
//! | [`BenchRunner`] | `crates/bench` |
//!
//! The traits are deliberately minimal and synchronous (except the bridge): each real crate sits behind a thin adapter.
//! benchd calls the synchronous ones on the blocking thread pool. Fakes live in `fakes.rs`.
//! `Unavailable` is the non-fake stand-in used when a backend is not linked or could not be opened: it answers with an
//! explicit error and never fakes data.

use crate::rpc::RpcFail;
use async_trait::async_trait;
use cb_types::{BiosTune, BoardInfo, Event, LedgerRow, Recipe, RunProgress, Snapshot, TestDef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

// ====================================================================================================
// Hardware bridge
// ====================================================================================================

/// The commands benchd can send. A command outside this enum cannot be expressed, so there is no way to ask for a write.
/// (`quit` is sent only by the supervisor on shutdown and is not part of this enum.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeCmd {
    Hello,
    Probe,
    Sensors,
    CoRead,
    PboRead,
    ShaperRead,
    /// PawnIO state and HWiNFO's shared memory, for the status lamps (no hardware access in the bridge).
    Status,
}

impl BridgeCmd {
    pub fn wire(self) -> &'static str {
        match self {
            BridgeCmd::Hello => "hello",
            BridgeCmd::Probe => "probe",
            BridgeCmd::Sensors => "sensors",
            BridgeCmd::CoRead => "co_read",
            BridgeCmd::PboRead => "pbo_read",
            BridgeCmd::ShaperRead => "shaper_read",
            BridgeCmd::Status => "status",
        }
    }
    /// `None` for anything off the allowlist (including `quit`, which is internal).
    pub fn parse(s: &str) -> Option<BridgeCmd> {
        Some(match s {
            "hello" => BridgeCmd::Hello,
            "probe" => BridgeCmd::Probe,
            "sensors" => BridgeCmd::Sensors,
            "co_read" => BridgeCmd::CoRead,
            "pbo_read" => BridgeCmd::PboRead,
            "shaper_read" => BridgeCmd::ShaperRead,
            "status" => BridgeCmd::Status,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BridgeError {
    /// Not running, or the one allowed restart is used up.
    Down,
    /// No answer within the request timeout (the process was killed and counted as a death).
    Timeout,
    /// The bridge spoke nonsense.
    Protocol(String),
    /// The bridge answered `ok:false`. `status` is the SMU status string when there is one (e.g. `UNKNOWN_CMD`).
    Command { error: String, status: Option<String> },
    /// The command is not on the allowlist; nothing was sent.
    NotAllowed(String),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BridgeError::Down => write!(f, "bridge is down"),
            BridgeError::Timeout => write!(f, "bridge did not answer in time"),
            BridgeError::Protocol(m) => write!(f, "bridge protocol error: {m}"),
            BridgeError::Command { error, status: Some(s) } => write!(f, "{error} ({s})"),
            BridgeError::Command { error, status: None } => write!(f, "{error}"),
            BridgeError::NotAllowed(c) => write!(f, "bridge command {c:?} is not allowed"),
        }
    }
}

impl From<BridgeError> for RpcFail {
    fn from(e: BridgeError) -> RpcFail {
        match e {
            BridgeError::Down | BridgeError::Timeout | BridgeError::Protocol(_) => RpcFail::bridge_down().with("detail", Value::String(e.to_string())),
            BridgeError::Command { error, status: Some(s) } => RpcFail::unsupported(format!("{error} ({s})")).with("status", Value::String(s)),
            BridgeError::Command { error, status: None } if error == "refused" => {
                RpcFail::limit("bridge.allowlist", "cb-bridge refused the command")
            }
            BridgeError::Command { error, status: None } => RpcFail::internal(format!("bridge error: {error}")),
            BridgeError::NotAllowed(c) => RpcFail::limit("bridge.allowlist", format!("bridge command {c:?} is not on the allowlist")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeStatus {
    Up,
    Down,
    /// Linux has no bridge.
    NotApplicable,
}

impl BridgeStatus {
    /// The `SystemInfo.bridge` string.
    pub fn as_str(self) -> &'static str {
        match self {
            BridgeStatus::Up => "up",
            BridgeStatus::Down => "down",
            BridgeStatus::NotApplicable => "n/a",
        }
    }
}

/// Things the supervisor tells benchd about.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeNotice {
    /// The bridge process was restarted after dying: caps must be re-probed.
    Restarted,
    /// The restart budget is used up. benchd records a `bridge_down` event.
    Down(String),
}

/// How the supervisor sees the bridge process, for the `bridge` status lamp.
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeHealth {
    pub status: BridgeStatus,
    /// The restart budget is used up: the bridge stays down until benchd restarts.
    pub gave_up: bool,
    /// How often a process was started again after a death, since benchd started.
    pub restarts: u32,
    /// Time since the last such restart; `None` when it never restarted.
    pub restarted_ago: Option<Duration>,
    /// When the last restart happened (RFC 3339).
    pub restarted_at: Option<String>,
    /// Why the process last died or could not be started.
    pub last_failure: Option<String>,
    /// A process has answered the handshake at least once.
    pub ever_started: bool,
}

impl BridgeHealth {
    /// What a bridge that only knows its up/down flag can say.
    pub fn from_status(status: BridgeStatus) -> Self {
        BridgeHealth { status, gave_up: false, restarts: 0, restarted_ago: None, restarted_at: None, last_failure: None, ever_started: status == BridgeStatus::Up }
    }
}

#[async_trait]
pub trait HwBridge: Send + Sync {
    /// Run one read command. Returns the bridge's `result` value.
    async fn call(&self, cmd: BridgeCmd, args: Value) -> Result<Value, BridgeError>;
    fn status(&self) -> BridgeStatus;
    /// Restart accounting for the status lamp. The default knows only up or down.
    fn health(&self) -> BridgeHealth {
        BridgeHealth::from_status(self.status())
    }
    /// Stop the bridge cleanly (`quit`, then kill after a grace period).
    async fn shutdown(&self) {}
    /// Hand over the notice channel (once). Fakes return `None`.
    fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<BridgeNotice>> {
        None
    }
}

// ====================================================================================================
// Errors from the synchronous backends
// ====================================================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendErrorKind {
    /// This hardware, firmware, or build cannot do it.
    Unsupported,
    NotFound,
    /// A test is already running (a runner may enforce this too). `data["run_id"]` names it when known.
    Busy,
    /// The request itself was bad.
    Invalid,
    /// A hard limit refused the request: `data["limit"]` names it (CONTRACTS -32003).
    Limit,
    /// The sensors a test needs are not available (CONTRACTS -32005).
    BridgeDown,
    Other,
}

#[derive(Debug, Clone)]
pub struct BackendError {
    pub kind: BackendErrorKind,
    pub message: String,
    /// Extra fields for `error.data` (`limit`, `run_id`). Empty for most errors.
    pub data: serde_json::Map<String, Value>,
}

impl BackendError {
    pub fn new(kind: BackendErrorKind, message: impl Into<String>) -> Self {
        BackendError { kind, message: message.into(), data: serde_json::Map::new() }
    }
    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.data.insert(key.to_string(), value);
        self
    }
    pub fn unsupported(m: impl Into<String>) -> Self { Self::new(BackendErrorKind::Unsupported, m) }
    pub fn not_found(m: impl Into<String>) -> Self { Self::new(BackendErrorKind::NotFound, m) }
    pub fn other(m: impl Into<String>) -> Self { Self::new(BackendErrorKind::Other, m) }
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl From<BackendError> for RpcFail {
    fn from(e: BackendError) -> RpcFail {
        let mut f = match e.kind {
            BackendErrorKind::Unsupported => RpcFail::unsupported(e.message),
            BackendErrorKind::NotFound => RpcFail::not_found(e.message),
            BackendErrorKind::Busy => {
                let run_id = e.data.get("run_id").and_then(Value::as_str).unwrap_or("").to_string();
                RpcFail::busy(&run_id).with("detail", Value::String(e.message))
            }
            BackendErrorKind::Invalid => RpcFail::invalid_params(e.message),
            BackendErrorKind::Limit => {
                let limit = e.data.get("limit").and_then(Value::as_str).unwrap_or("runner").to_string();
                RpcFail::limit(&limit, e.message)
            }
            BackendErrorKind::BridgeDown => RpcFail::bridge_down().with("detail", Value::String(e.message)),
            BackendErrorKind::Other => RpcFail::internal(e.message),
        };
        for (k, v) in e.data {
            f.data.entry(k).or_insert(v);
        }
        f
    }
}

// ====================================================================================================
// BIOS reader
// ====================================================================================================

/// What the BIOS reader can do on this board and BIOS version. Feeds `SystemInfo.caps`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BiosCaps {
    pub nvram_read: bool,
    /// e.g. `asus-ocmr/1804`; `None` when no layout is known.
    pub ifr_layout: Option<String>,
}

pub trait BiosReader: Send + Sync {
    fn caps(&self) -> BiosCaps;
    /// Board vendor/model and BIOS version/date (SMBIOS). `None` when unknown.
    fn board(&self) -> Option<BoardInfo>;
    /// Read-only. Never a write path.
    fn read(&self) -> Result<BiosTune, BackendError>;
    /// Like [`BiosReader::read`] with the CPU core count from `system.info` (the settings variable holds 64 per-core
    /// Curve Optimizer slots and does not say how many are real). `None` = unknown. Readers that do not need it
    /// (the fakes) keep this default.
    fn read_with_cores(&self, cores: Option<u32>) -> Result<BiosTune, BackendError> {
        let _ = cores;
        self.read()
    }
    /// What the BIOS lamp shows. The default is derived from [`BiosReader::caps`] (no layout = nothing was tried).
    fn health(&self) -> BiosHealth {
        let c = self.caps();
        // a reader that cannot say (the fakes) decodes the whole tune, Shaper included, whenever it has a layout and can read
        let shaper = c.ifr_layout.is_some() && c.nvram_read;
        BiosHealth {
            nvram_readable: if c.ifr_layout.is_some() || c.nvram_read { Some(c.nvram_read) } else { None },
            layout: c.ifr_layout,
            bios_version: self.board().map(|b| b.bios_version),
            problem: None,
            shaper,
        }
    }
}

/// The BIOS reader as the status lamp sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BiosHealth {
    /// The layout chosen for this board and BIOS (`asus-ocmr/1804`); `None` = no layout for it.
    pub layout: Option<String>,
    /// Whether the settings variable can be read: `Some` after a read was tried, `None` = not tried.
    pub nvram_readable: Option<bool>,
    /// This BIOS's version text, for the message.
    pub bios_version: Option<String>,
    /// Why the read failed (or why there is no layout), when known.
    pub problem: Option<String>,
    /// The matched layout decodes the Curve Shaper grid and the settings variable is readable, so `tune.bios` carries the Shaper
    /// (the SMU lamp counts that as "Shaper from BIOS" when the SMU cannot read it).
    pub shaper: bool,
}

// ====================================================================================================
// Events and ledger
// ====================================================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BootSel {
    Current,
    Previous,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EventQuery {
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub boot: Option<BootSel>,
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

/// The live event watch as the status lamp sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum EventsHealth {
    /// There is no live watch in this build or on this OS (never a fault).
    Unsupported(String),
    /// The watch could not start (the event log did not open): no live events will arrive.
    Stopped(String),
    /// The watch is running. `error`: the last live read failed and has not recovered yet (it retries by itself).
    Watching { error: Option<String> },
}

pub trait EventSource: Send + Sync {
    fn list(&self, q: &EventQuery) -> Result<Vec<Event>, BackendError>;
    /// Register the (single) sink for live events. Called once by benchd at start.
    fn subscribe(&self, sink: EventSink);
    /// State of the live watch. The default claims nothing.
    fn health(&self) -> EventsHealth {
        EventsHealth::Unsupported("this event source does not report its state".into())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LedgerQuery {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub trait Ledger: Send + Sync {
    /// Append-only. Returns the stored row id.
    fn append(&self, row: LedgerRow) -> Result<String, BackendError>;
    fn query(&self, q: &LedgerQuery) -> Result<Vec<LedgerRow>, BackendError>;
    /// The profile now in effect (the newest `profile` row that has taken effect), `None` when the ledger has none.
    /// Used to tag events benchd raises itself. Stores that cannot tell keep the default.
    fn latest_profile(&self) -> Result<Option<String>, BackendError> {
        Ok(None)
    }
}

// ====================================================================================================
// Bench runner
// ====================================================================================================

#[derive(Debug, Clone, Default)]
pub struct TestList {
    pub builtin: Vec<TestDef>,
    pub recipes: Vec<Recipe>,
}

/// What benchd asks the runner to start. For an external recipe `recipe` carries the exact recipe benchd just
/// verified (approved, hash re-checked); the runner must launch THAT, not re-read a file, so nothing can change in between.
#[derive(Debug, Clone)]
pub struct StartRequest {
    pub test: String,
    pub params: Value,
    pub profile: Option<String>,
    pub recipe: Option<Recipe>,
}

pub type ProgressSink = Arc<dyn Fn(RunProgress) + Send + Sync>;

/// The latest sensor snapshot benchd has, or `None` when there is none young enough to trust (bridge down, no poll yet).
/// Never a stale reading: a runner that gets `None` leaves the sensor columns out instead of writing old values.
pub type SensorFeed = Arc<dyn Fn() -> Option<Snapshot> + Send + Sync>;

/// A run that was still marked `running` when benchd started: the machine froze, lost power, or benchd was killed.
/// The runner has already closed it (state `failed`, the last crumb, and the reason); benchd writes the ledger row.
#[derive(Debug, Clone)]
pub struct RecoveredRun {
    pub progress: RunProgress,
    /// The profile the run was started on.
    pub profile: Option<String>,
}

pub trait BenchRunner: Send + Sync {
    fn tests(&self) -> Result<TestList, BackendError>;
    /// The stored recipe with this id, as the runner would launch it.
    fn recipe(&self, id: &str) -> Result<Option<Recipe>, BackendError>;
    /// Store a recipe (benchd has already checked approval and recorded the hash).
    fn save_recipe(&self, recipe: &Recipe) -> Result<(), BackendError>;
    /// Start a run; returns the run id. Progress goes to the sink, ending with a terminal state.
    fn start(&self, req: &StartRequest) -> Result<String, BackendError>;
    fn stop(&self, run_id: &str) -> Result<(), BackendError>;
    /// Register the (single) progress sink. Called once by benchd at start.
    fn set_progress_sink(&self, sink: ProgressSink);
    /// Hand the runner benchd's live sensor snapshot (what the bridge poller last read). Called once by benchd at start,
    /// before any run. Runners that read no sensors keep this default.
    fn set_sensor_source(&self, feed: SensorFeed) {
        let _ = feed;
    }
    /// Close every run a crash left `running` and return them, so benchd can record them. Called once at start, before
    /// the endpoint is served. Idempotent: a run it returned once is not returned again.
    fn recover_interrupted(&self) -> Vec<RecoveredRun> {
        Vec::new()
    }
    /// How many CCDs the CPU has (`system.info` `cpu.ccds`), told to the runner whenever benchd learns it from the bridge. The core
    /// probe needs it to pick each core's own CCD temperature; until it is told, the runner treats it as unknown. Runners that do not
    /// care keep this default.
    fn set_cpu_ccds(&self, ccds: u32) {
        let _ = ccds;
    }
}

// ====================================================================================================
// Unavailable: the non-fake stand-in for a backend whose crate is not linked yet
// ====================================================================================================

/// Answers every call with `Unsupported` and a message naming what is missing. Used instead of silently faking data.
pub struct Unavailable {
    pub what: String,
    /// `true`: the backend exists but could not be opened (`what` is then the whole reason); `false`: not linked at all.
    pub broken: bool,
}

impl Unavailable {
    /// A backend that is not part of this build.
    pub fn new(what: &str) -> Self {
        Unavailable { what: what.to_string(), broken: false }
    }
    /// A backend that is part of this build but failed to open; `reason` is shown to the caller as is.
    pub fn broken(reason: impl Into<String>) -> Self {
        Unavailable { what: reason.into(), broken: true }
    }
    fn err(&self) -> BackendError {
        if self.broken {
            BackendError::unsupported(self.what.clone())
        } else {
            BackendError::unsupported(format!("{} is not linked into this benchd build", self.what))
        }
    }
}

impl BiosReader for Unavailable {
    fn caps(&self) -> BiosCaps { BiosCaps::default() }
    fn board(&self) -> Option<BoardInfo> { None }
    fn read(&self) -> Result<BiosTune, BackendError> { Err(self.err()) }
}

impl EventSource for Unavailable {
    fn list(&self, _q: &EventQuery) -> Result<Vec<Event>, BackendError> { Err(self.err()) }
    fn subscribe(&self, _sink: EventSink) {}
    fn health(&self) -> EventsHealth {
        EventsHealth::Unsupported(if self.broken { self.what.clone() } else { format!("{} is not linked into this benchd build", self.what) })
    }
}

impl Ledger for Unavailable {
    fn append(&self, _row: LedgerRow) -> Result<String, BackendError> { Err(self.err()) }
    fn query(&self, _q: &LedgerQuery) -> Result<Vec<LedgerRow>, BackendError> { Err(self.err()) }
}

impl BenchRunner for Unavailable {
    fn tests(&self) -> Result<TestList, BackendError> { Err(self.err()) }
    fn recipe(&self, _id: &str) -> Result<Option<Recipe>, BackendError> { Err(self.err()) }
    fn save_recipe(&self, _r: &Recipe) -> Result<(), BackendError> { Err(self.err()) }
    fn start(&self, _r: &StartRequest) -> Result<String, BackendError> { Err(self.err()) }
    fn stop(&self, _id: &str) -> Result<(), BackendError> { Err(self.err()) }
    fn set_progress_sink(&self, _s: ProgressSink) {}
}

/// Linux has no bridge (CONTRACTS: `bridge: "n/a"`). Every command is `Unsupported`.
pub struct NoBridge;

#[async_trait]
impl HwBridge for NoBridge {
    async fn call(&self, _cmd: BridgeCmd, _args: Value) -> Result<Value, BridgeError> {
        Err(BridgeError::Command { error: "no hardware bridge on this platform".into(), status: Some("NOT_APPLICABLE".into()) })
    }
    fn status(&self) -> BridgeStatus {
        BridgeStatus::NotApplicable
    }
}

/// The set of backends a benchd instance runs with.
#[derive(Clone)]
pub struct Backends {
    pub bridge: Arc<dyn HwBridge>,
    pub bios: Arc<dyn BiosReader>,
    pub events: Arc<dyn EventSource>,
    pub ledger: Arc<dyn Ledger>,
    pub bench: Arc<dyn BenchRunner>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_cmd_roundtrip_and_refusals() {
        for c in [BridgeCmd::Hello, BridgeCmd::Probe, BridgeCmd::Sensors, BridgeCmd::CoRead, BridgeCmd::PboRead, BridgeCmd::ShaperRead, BridgeCmd::Status] {
            assert_eq!(BridgeCmd::parse(c.wire()), Some(c));
            assert!(crate::limits::bridge_cmd_allowed(c.wire()));
        }
        // quit is internal; writes do not exist
        for bad in ["quit", "co_write", "set_co", "smu"] {
            assert_eq!(BridgeCmd::parse(bad), None);
        }
    }

    #[test]
    fn bridge_errors_map_to_contract_codes() {
        use cb_types::err;
        assert_eq!(RpcFail::from(BridgeError::Down).code, err::BRIDGE_DOWN);
        assert_eq!(RpcFail::from(BridgeError::Timeout).code, err::BRIDGE_DOWN);
        let e = RpcFail::from(BridgeError::Command { error: "x".into(), status: Some("UNKNOWN_CMD".into()) });
        assert_eq!(e.code, err::UNSUPPORTED);
        assert_eq!(e.data["status"], "UNKNOWN_CMD");
        let e = RpcFail::from(BridgeError::Command { error: "refused".into(), status: None });
        assert_eq!(e.code, err::LIMIT_REFUSED);
        assert_eq!(RpcFail::from(BridgeError::NotAllowed("set_co".into())).code, err::LIMIT_REFUSED);
    }

    #[test]
    fn unavailable_is_explicit_not_fake() {
        let u = Unavailable::new("the ledger");
        let e = Ledger::query(&u, &LedgerQuery::default()).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Unsupported);
        assert!(e.message.contains("not linked"));
        assert!(BiosReader::read(&u).is_err());
        assert!(BiosReader::board(&u).is_none());
    }

    #[test]
    fn a_broken_backend_says_why_it_failed() {
        let u = Unavailable::broken("the ledger could not be opened: disk is full");
        let e = Ledger::query(&u, &LedgerQuery::default()).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Unsupported);
        assert_eq!(e.message, "the ledger could not be opened: disk is full");
        assert!(!e.message.contains("not linked"));
    }

    #[test]
    fn trait_defaults_do_not_invent_values() {
        let u = Unavailable::new("x");
        // the default read_with_cores is read(): the stand-in's error, never data
        assert!(BiosReader::read_with_cores(&u, Some(16)).is_err());
        // a ledger that cannot tell has no current profile
        struct Plain;
        impl Ledger for Plain {
            fn append(&self, _r: LedgerRow) -> Result<String, BackendError> { Ok("x".into()) }
            fn query(&self, _q: &LedgerQuery) -> Result<Vec<LedgerRow>, BackendError> { Ok(vec![]) }
        }
        assert_eq!(Plain.latest_profile().unwrap(), None);
    }

    #[test]
    fn bridge_status_strings() {
        assert_eq!(BridgeStatus::Up.as_str(), "up");
        assert_eq!(BridgeStatus::Down.as_str(), "down");
        assert_eq!(BridgeStatus::NotApplicable.as_str(), "n/a");
    }
}
