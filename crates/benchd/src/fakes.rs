//! Fake backends that answer from `fixtures/json` (embedded at build time). Used by `benchd run --console --fake`,
//! by the unit tests and by the integration test. Nothing here is reachable in a non-fake run.

use crate::backends::*;
use async_trait::async_trait;
use cb_types::{BiosTune, BoardInfo, Event, LedgerRow, LiveTune, Recipe, RunProgress, RunState, Snapshot, SystemInfo, TestDef};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const FIX_SYSTEM_INFO: &str = include_str!("../../../fixtures/json/system_info.json");
pub const FIX_SNAPSHOT: &str = include_str!("../../../fixtures/json/snapshot.json");
pub const FIX_LIVE_TUNE: &str = include_str!("../../../fixtures/json/live_tune.json");
pub const FIX_BIOS_TUNE: &str = include_str!("../../../fixtures/json/bios_tune.json");
pub const FIX_EVENTS: &str = include_str!("../../../fixtures/json/events.json");
pub const FIX_LEDGER: &str = include_str!("../../../fixtures/json/ledger.json");
pub const FIX_RECIPE: &str = include_str!("../../../fixtures/json/recipe_corecycler.json");
pub const FIX_PROBE: &str = include_str!("../../../fixtures/json/probe_result.json");
pub const FIX_BRIDGE_STATUS: &str = include_str!("../../../fixtures/json/bridge_status.json");
pub const FIX_STATUS: &str = include_str!("../../../fixtures/json/status.json");

// ====================================================================================================
// Bridge
// ====================================================================================================

/// What a bridge answers for `cmd`. `n` counts requests so sensor values move a little between polls.
/// `Err((error, status))` is an `ok:false` answer. Shared by the in-process [`FakeBridge`] and the `cb-fake-bridge` binary.
pub fn fake_bridge_answer(cmd: &str, n: u64) -> Result<Value, (String, Option<String>)> {
    match cmd {
        "hello" => Ok(json!({
            "bridge_version": "fake-0.1", "zenstates_version": "1.93.770", "lhm_version": "fake", "pawnio": "ok",
            "smu_version": "98.82.0", "codename": "GraniteRidge", "cpu_name": "AMD Ryzen 9 9950X 16-Core Processor",
            "cores": 16, "ccds": 2
        })),
        "probe" => Ok(json!({
            "co_read": true, "pbo_read": true, "shaper_read": false,
            "statuses": {"GetDldoPsmMargin": "OK", "GetPBOScalar": "OK", "GetAllCurveShaperMargins": "UNKNOWN_CMD"}
        })),
        "sensors" => {
            let snap: Snapshot = serde_json::from_str(FIX_SNAPSHOT).expect("snapshot fixture");
            let mut readings = serde_json::to_value(&snap.readings).expect("readings serialize");
            for r in readings.as_array_mut().expect("array").iter_mut() {
                let id = r["id"].as_str().unwrap_or("").to_string();
                let bump = match id.as_str() {
                    "cpu.tctl" => Some((n % 5) as f64),
                    "cpu.package_power" => Some((n % 7) as f64),
                    _ => None,
                };
                if let (Some(b), Some(v)) = (bump, r["value"].as_f64()) {
                    r["value"] = json!(v + b);
                }
            }
            Ok(json!({ "readings": readings }))
        }
        "co_read" => {
            let t: LiveTune = serde_json::from_str(FIX_LIVE_TUNE).expect("live fixture");
            Ok(json!({ "co": t.co }))
        }
        "pbo_read" => {
            let t: LiveTune = serde_json::from_str(FIX_LIVE_TUNE).expect("live fixture");
            Ok(serde_json::to_value(t.pbo).expect("pbo serializes"))
        }
        "shaper_read" => Err(("SMU 0x84 answered UNKNOWN_CMD on SMU 98.82.0".into(), Some("UNKNOWN_CMD".into()))),
        "status" => Ok(serde_json::from_str(FIX_BRIDGE_STATUS).expect("bridge_status fixture")),
        "quit" => Ok(json!({ "ok": true })),
        _ => Err(("refused".into(), None)),
    }
}

/// In-process bridge that answers from [`fake_bridge_answer`]. `set_down(true)` simulates a dead bridge (one that has given up).
pub struct FakeBridge {
    n: AtomicU64,
    down: AtomicBool,
    /// What the `status` command answers, and what the supervisor says about restarts: tests change them.
    status_report: Mutex<Value>,
    status_error: Mutex<Option<BridgeError>>,
    restarted_ago: Mutex<Option<Duration>>,
}

impl FakeBridge {
    pub fn new() -> Self {
        FakeBridge {
            n: AtomicU64::new(0),
            down: AtomicBool::new(false),
            status_report: Mutex::new(serde_json::from_str(FIX_BRIDGE_STATUS).expect("bridge_status fixture")),
            status_error: Mutex::new(None),
            restarted_ago: Mutex::new(None),
        }
    }
    pub fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }
    /// The whole answer of the `status` command.
    pub fn set_status_report(&self, v: Value) {
        *self.status_report.lock().unwrap() = v;
    }
    /// Only HWiNFO's part of the `status` answer: state ("ok" | "stale" | "off"), `running`, `was_ok`.
    pub fn set_hwinfo(&self, state: &str, running: Option<bool>, was_ok: bool) {
        let mut r = self.status_report.lock().unwrap();
        r["hwinfo"] = json!({"state": state, "poll_age_s": if state == "off" { Value::Null } else { json!(1) }, "running": running, "was_ok": was_ok, "reason": Value::Null});
    }
    pub fn set_pawnio(&self, state: &str) {
        self.status_report.lock().unwrap()["pawnio"] = json!(state);
    }
    /// Make `status` fail with this error (`Command{error:"refused"}` is a bridge too old for the command).
    pub fn set_status_error(&self, e: Option<BridgeError>) {
        *self.status_error.lock().unwrap() = e;
    }
    /// Pretend the supervisor restarted the bridge this long ago.
    pub fn set_restarted_ago(&self, ago: Option<Duration>) {
        *self.restarted_ago.lock().unwrap() = ago;
    }
}

impl Default for FakeBridge {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HwBridge for FakeBridge {
    async fn call(&self, cmd: BridgeCmd, _args: Value) -> Result<Value, BridgeError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(BridgeError::Down);
        }
        let n = self.n.fetch_add(1, Ordering::SeqCst);
        if cmd == BridgeCmd::Status {
            if let Some(e) = self.status_error.lock().unwrap().clone() {
                return Err(e);
            }
            return Ok(self.status_report.lock().unwrap().clone());
        }
        fake_bridge_answer(cmd.wire(), n).map_err(|(error, status)| BridgeError::Command { error, status })
    }
    fn status(&self) -> BridgeStatus {
        if self.down.load(Ordering::SeqCst) { BridgeStatus::Down } else { BridgeStatus::Up }
    }
    fn health(&self) -> BridgeHealth {
        let ago = *self.restarted_ago.lock().unwrap();
        BridgeHealth {
            status: self.status(),
            gave_up: self.down.load(Ordering::SeqCst),
            restarts: u32::from(ago.is_some()),
            restarted_ago: ago,
            restarted_at: ago.map(|_| "2026-12-01T09:41:07+07:00".to_string()),
            last_failure: if self.down.load(Ordering::SeqCst) { Some("fake bridge set down".into()) } else { None },
            ever_started: true,
        }
    }
}

// ====================================================================================================
// BIOS reader
// ====================================================================================================

pub struct FakeBiosReader;

impl BiosReader for FakeBiosReader {
    fn caps(&self) -> BiosCaps {
        let si: SystemInfo = serde_json::from_str(FIX_SYSTEM_INFO).expect("system_info fixture");
        BiosCaps { nvram_read: si.caps.nvram_read, ifr_layout: si.caps.ifr_layout }
    }
    fn board(&self) -> Option<BoardInfo> {
        let si: SystemInfo = serde_json::from_str(FIX_SYSTEM_INFO).expect("system_info fixture");
        Some(si.board)
    }
    fn read(&self) -> Result<BiosTune, BackendError> {
        Ok(serde_json::from_str(FIX_BIOS_TUNE).expect("bios_tune fixture"))
    }
}

// ====================================================================================================
// Events
// ====================================================================================================

pub struct FakeEventSource {
    events: Vec<Event>,
    sink: Arc<Mutex<Option<EventSink>>>,
    stop: Arc<AtomicBool>,
}

impl FakeEventSource {
    /// `emit_every`: when set, a background thread pushes the fixture events to the sink in a cycle, one per period.
    pub fn new(emit_every: Option<Duration>) -> Self {
        let events: Vec<Event> = serde_json::from_str(FIX_EVENTS).expect("events fixture");
        let sink: Arc<Mutex<Option<EventSink>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(period) = emit_every {
            let (evs, sink2, stop2) = (events.clone(), sink.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut i = 0usize;
                while !stop2.load(Ordering::SeqCst) {
                    std::thread::sleep(period);
                    if let Some(s) = sink2.lock().unwrap().clone() {
                        let mut e = evs[i % evs.len()].clone();
                        e.id = format!("{}-live{}", e.id, i);
                        s(e);
                        i += 1;
                    }
                }
            });
        }
        FakeEventSource { events, sink, stop }
    }
    /// Push one event to the registered sink (tests).
    pub fn emit(&self, e: Event) {
        if let Some(s) = self.sink.lock().unwrap().clone() {
            s(e);
        }
    }
}

impl Drop for FakeEventSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn ts_ge(a: &str, b: &str) -> bool {
    match (chrono::DateTime::parse_from_rfc3339(a), chrono::DateTime::parse_from_rfc3339(b)) {
        (Ok(x), Ok(y)) => x >= y,
        _ => a >= b,
    }
}

impl EventSource for FakeEventSource {
    fn list(&self, q: &EventQuery) -> Result<Vec<Event>, BackendError> {
        // The fixture has no boot information; `previous` returns only the events that describe a previous boot's end.
        let mut v: Vec<Event> = self
            .events
            .iter()
            .filter(|e| q.since.as_deref().is_none_or(|s| ts_ge(&e.ts, s)))
            .filter(|e| match q.boot {
                Some(BootSel::Previous) => e.kind == cb_types::EventKind::UncleanShutdown,
                _ => true,
            })
            .cloned()
            .collect();
        v.sort_by(|a, b| a.ts.cmp(&b.ts));
        Ok(v)
    }
    fn subscribe(&self, sink: EventSink) {
        *self.sink.lock().unwrap() = Some(sink);
    }
    fn health(&self) -> EventsHealth {
        EventsHealth::Watching { error: None }
    }
}

// ====================================================================================================
// Ledger
// ====================================================================================================

pub struct FakeLedger {
    rows: Mutex<Vec<LedgerRow>>,
}

impl FakeLedger {
    pub fn new() -> Self {
        FakeLedger { rows: Mutex::new(serde_json::from_str(FIX_LEDGER).expect("ledger fixture")) }
    }
    pub fn rows(&self) -> Vec<LedgerRow> {
        self.rows.lock().unwrap().clone()
    }
}

impl Default for FakeLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl Ledger for FakeLedger {
    fn append(&self, row: LedgerRow) -> Result<String, BackendError> {
        let mut rows = self.rows.lock().unwrap();
        if rows.iter().any(|r| r.id == row.id) {
            return Err(BackendError::new(BackendErrorKind::Invalid, format!("ledger row {} already exists (append-only)", row.id)));
        }
        let id = row.id.clone();
        rows.push(row);
        Ok(id)
    }
    fn query(&self, q: &LedgerQuery) -> Result<Vec<LedgerRow>, BackendError> {
        let mut v: Vec<LedgerRow> = self.rows.lock().unwrap().iter().filter(|r| q.kind.as_deref().is_none_or(|k| r.kind == k)).cloned().collect();
        v.sort_by(|a, b| b.ts.cmp(&a.ts)); // newest first
        if let Some(l) = q.limit {
            v.truncate(l);
        }
        Ok(v)
    }
}

// ====================================================================================================
// Bench runner
// ====================================================================================================

fn fake_builtin_tests() -> Vec<TestDef> {
    vec![
        TestDef {
            id: "catch".into(),
            name: "Catch test".into(),
            kind: "builtin".into(),
            params: json!({"rounds": {"type": "int", "default": 4, "min": 1, "max": 48}, "cores": {"type": "int_list", "default": "all"}}),
            destructive: false,
            group: None,
        },
        TestDef { id: "idle-transition".into(), name: "Idle transition".into(), kind: "builtin".into(), params: json!({}), destructive: false, group: None },
        TestDef {
            id: "probe".into(),
            name: "Core probe".into(),
            kind: "builtin".into(),
            params: json!({"seconds_per_core": {"type": "int", "default": 15, "min": 8, "max": 60}, "cores": {"type": "int_list", "default": "all"}, "load": {"type": "choice", "options": ["spin", "heavy", "low"], "default": "spin"}, "low_cap_pct": {"type": "int", "default": 50, "min": 20, "max": 90}}),
            destructive: false,
            group: None,
        },
    ]
}

struct FakeRunnerState {
    sink: Option<ProgressSink>,
    runs: HashMap<String, RunProgress>,
    recipes: Vec<Recipe>,
    started: Vec<StartRequest>,
    next: u64,
    /// The profile each run was started with (the fake probe result names it).
    profiles: HashMap<String, Option<String>>,
}

/// Runs "tests" that only change state. With `auto_finish` a run passes by itself after that long; without it a run
/// ends only on `stop` or `finish` (so tests can hold a run open to check Busy).
pub struct FakeBenchRunner {
    st: Arc<Mutex<FakeRunnerState>>,
    auto_finish: Option<Duration>,
}

impl FakeBenchRunner {
    pub fn new(auto_finish: Option<Duration>) -> Self {
        let recipe: Recipe = serde_json::from_str(FIX_RECIPE).expect("recipe fixture");
        FakeBenchRunner {
            st: Arc::new(Mutex::new(FakeRunnerState { sink: None, runs: HashMap::new(), recipes: vec![recipe], started: vec![], next: 1, profiles: HashMap::new() })),
            auto_finish,
        }
    }

    fn emit(st: &Arc<Mutex<FakeRunnerState>>, p: RunProgress) {
        let sink = {
            let mut g = st.lock().unwrap();
            g.runs.insert(p.run_id.clone(), p.clone());
            g.sink.clone()
        };
        if let Some(s) = sink {
            s(p);
        }
    }

    /// End a running run with `state` (tests).
    pub fn finish(&self, run_id: &str, state: RunState) {
        Self::end(&self.st, run_id, state);
    }

    fn end(st: &Arc<Mutex<FakeRunnerState>>, run_id: &str, state: RunState) {
        let (cur, profile) = {
            let g = st.lock().unwrap();
            (g.runs.get(run_id).cloned(), g.profiles.get(run_id).cloned().flatten())
        };
        if let Some(mut p) = cur {
            if p.state == RunState::Running {
                p.state = state;
                p.pct = if state == RunState::Passed { 100.0 } else { p.pct };
                p.ended = Some(crate::util::now_ts());
                p.result = Some(if p.test == "probe" && state == RunState::Passed { fake_probe_result(profile) } else { json!({"fake": true}) });
                Self::emit(st, p);
            }
        }
    }

    /// Requests the runner has been asked to start (tests check what benchd passed through).
    pub fn started(&self) -> Vec<StartRequest> {
        self.st.lock().unwrap().started.clone()
    }
}

impl BenchRunner for FakeBenchRunner {
    fn tests(&self) -> Result<TestList, BackendError> {
        Ok(TestList { builtin: fake_builtin_tests(), recipes: self.st.lock().unwrap().recipes.clone() })
    }
    fn recipe(&self, id: &str) -> Result<Option<Recipe>, BackendError> {
        Ok(self.st.lock().unwrap().recipes.iter().find(|r| r.id == id).cloned())
    }
    fn save_recipe(&self, recipe: &Recipe) -> Result<(), BackendError> {
        let mut g = self.st.lock().unwrap();
        g.recipes.retain(|r| r.id != recipe.id);
        g.recipes.push(recipe.clone());
        Ok(())
    }
    fn start(&self, req: &StartRequest) -> Result<String, BackendError> {
        let known = fake_builtin_tests().iter().any(|t| t.id == req.test) || req.recipe.as_ref().is_some_and(|r| r.id == req.test);
        if !known {
            return Err(BackendError::not_found(format!("unknown test {}", req.test)));
        }
        let run_id = {
            let mut g = self.st.lock().unwrap();
            let id = format!("fake-run-{}", g.next);
            g.next += 1;
            g.started.push(req.clone());
            g.profiles.insert(id.clone(), req.profile.clone());
            id
        };
        Self::emit(
            &self.st,
            RunProgress {
                run_id: run_id.clone(),
                test: req.test.clone(),
                state: RunState::Running,
                pct: 0.0,
                crumb: "fake: started".into(),
                started: crate::util::now_ts(),
                ended: None,
                result: None,
            },
        );
        if let Some(d) = self.auto_finish {
            let (st, id) = (self.st.clone(), run_id.clone());
            std::thread::spawn(move || {
                std::thread::sleep(d);
                FakeBenchRunner::end(&st, &id, RunState::Passed);
            });
        }
        Ok(run_id)
    }
    fn stop(&self, run_id: &str) -> Result<(), BackendError> {
        if !self.st.lock().unwrap().runs.contains_key(run_id) {
            return Err(BackendError::not_found(format!("unknown run {run_id}")));
        }
        Self::end(&self.st, run_id, RunState::Stopped);
        Ok(())
    }
    fn set_progress_sink(&self, sink: ProgressSink) {
        self.st.lock().unwrap().sink = Some(sink);
    }
}

/// What a passed fake probe reports: the 16-core example of `fixtures/json/probe_result.json`, on the profile the run was started with.
pub fn fake_probe_result(profile: Option<String>) -> Value {
    let mut v: Value = serde_json::from_str(FIX_PROBE).expect("probe fixture");
    if let Some(p) = profile {
        v["profile"] = json!(p);
    }
    v
}

/// All-fake backend set (in-process bridge).
pub fn fake_backends(events_every: Option<Duration>, auto_finish: Option<Duration>) -> Backends {
    Backends {
        bridge: Arc::new(FakeBridge::new()),
        bios: Arc::new(FakeBiosReader),
        events: Arc::new(FakeEventSource::new(events_every)),
        ledger: Arc::new(FakeLedger::new()),
        bench: Arc::new(FakeBenchRunner::new(auto_finish)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::Pbo;

    #[test]
    fn bridge_answers_parse_into_cb_types() {
        let snap = fake_bridge_answer("sensors", 3).unwrap();
        let readings: Vec<cb_types::Reading> = serde_json::from_value(snap["readings"].clone()).unwrap();
        assert!(readings.iter().any(|r| r.id == "cpu.tctl"));
        let pbo: Pbo = serde_json::from_value(fake_bridge_answer("pbo_read", 0).unwrap()).unwrap();
        assert_eq!(pbo.ppt_w, Some(225.0));
        let co = fake_bridge_answer("co_read", 0).unwrap();
        assert_eq!(co["co"].as_array().unwrap().len(), 16);
        let (e, s) = fake_bridge_answer("shaper_read", 0).unwrap_err();
        assert!(e.contains("UNKNOWN_CMD"));
        assert_eq!(s.as_deref(), Some("UNKNOWN_CMD"));
        assert_eq!(fake_bridge_answer("set_co", 0).unwrap_err().0, "refused");
    }

    #[test]
    fn sensor_values_move_between_polls() {
        let a = fake_bridge_answer("sensors", 0).unwrap();
        let b = fake_bridge_answer("sensors", 1).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn fake_runner_lifecycle_and_sink() {
        let r = FakeBenchRunner::new(None);
        let seen: Arc<Mutex<Vec<RunProgress>>> = Arc::new(Mutex::new(vec![]));
        let s2 = seen.clone();
        r.set_progress_sink(Arc::new(move |p| s2.lock().unwrap().push(p)));
        let id = r.start(&StartRequest { test: "catch".into(), params: json!({}), profile: Some("C9".into()), recipe: None }).unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().state, RunState::Running);
        r.stop(&id).unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().state, RunState::Stopped);
        assert!(r.stop("nope").is_err());
        assert!(r.start(&StartRequest { test: "nope".into(), params: json!({}), profile: None, recipe: None }).is_err());
    }

    #[test]
    fn fake_probe_passes_with_the_fixture_numbers_on_the_started_profile() {
        let r = FakeBenchRunner::new(None);
        let seen: Arc<Mutex<Vec<RunProgress>>> = Arc::new(Mutex::new(vec![]));
        let s2 = seen.clone();
        r.set_progress_sink(Arc::new(move |p| s2.lock().unwrap().push(p)));
        let id = r.start(&StartRequest { test: "probe".into(), params: json!({}), profile: Some("C9".into()), recipe: None }).unwrap();
        r.finish(&id, RunState::Passed);
        let done = seen.lock().unwrap().last().unwrap().clone();
        let probe: cb_types::ProbeResult = serde_json::from_value(done.result.unwrap()).unwrap();
        assert_eq!((probe.profile.as_str(), probe.cores.len(), probe.secs_per_core), ("C9", 16, 15));
        // a stopped fake probe has no numbers
        let id = r.start(&StartRequest { test: "probe".into(), params: json!({}), profile: None, recipe: None }).unwrap();
        r.stop(&id).unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().result, Some(json!({"fake": true})));
    }

    #[test]
    fn fake_ledger_is_append_only_and_newest_first() {
        let l = FakeLedger::new();
        let rows = l.query(&LedgerQuery::default()).unwrap();
        assert!(rows.windows(2).all(|w| w[0].ts >= w[1].ts));
        let first = rows[0].clone();
        assert!(l.append(first).is_err());
        assert_eq!(l.query(&LedgerQuery { kind: Some("profile".into()), limit: None }).unwrap().len(), 1);
        assert_eq!(l.query(&LedgerQuery { kind: None, limit: Some(1) }).unwrap().len(), 1);
    }
}
