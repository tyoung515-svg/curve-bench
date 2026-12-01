//! Unit tests for `bench_real`: the adapters one by one, then the real cb-bench runner behind them with a fake load driver
//! (no CPU load is generated anywhere in this file) and a scripted event source.

use super::*;
use crate::rpc::RpcFail;
use cb_bench::fakes::{unclean_shutdown_event, whea_event, FakeLoad};
use cb_bench::journal::{Journal, JournalEntry};
use cb_types::{err, Launch, Reading};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

// ---------- doubles ----------

/// An event source that returns what it was given and remembers what it was asked.
#[derive(Default)]
struct Scripted {
    events: Mutex<Vec<Event>>,
    fail: AtomicBool,
    asked: Mutex<Vec<EventQuery>>,
}

impl Scripted {
    fn push(&self, e: Event) {
        self.events.lock().unwrap().push(e);
    }
}

impl EventSource for Scripted {
    fn list(&self, q: &EventQuery) -> Result<Vec<Event>, BackendError> {
        self.asked.lock().unwrap().push(q.clone());
        if self.fail.load(Ordering::SeqCst) {
            return Err(BackendError::other("cannot open the Windows event log: access denied"));
        }
        // like the real source: `since` trims on the event's own time
        let since = q.since.as_deref().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| match (&since, chrono::DateTime::parse_from_rfc3339(&e.ts)) {
                (Some(s), Ok(t)) => t >= *s,
                _ => true,
            })
            .cloned()
            .collect())
    }
    fn subscribe(&self, _sink: EventSink) {}
}

fn reading(id: &str, unit: &str, value: f64, core: Option<u32>) -> Reading {
    Reading { id: id.into(), label: id.into(), group: "g".into(), unit: unit.into(), value, core, device: None, integrated: None, source: None }
}

/// What the poller would hold on a loaded 16-core part: Tctl, per-core effective clock and per-core VID.
fn poller_snapshot() -> Snapshot {
    let mut readings = vec![reading("cpu.tctl", "C", 61.5, None), reading("cpu.vcore", "V", 1.1021, None), reading("cpu.vid", "V", 1.2, None)];
    for c in 0..16u32 {
        readings.push(reading(&format!("cpu.core.{c}.eff_clock"), "MHz", 5100.0 + c as f64, Some(c)));
        readings.push(reading(&format!("cpu.core.{c}.vid"), "V", 1.0125, Some(c)));
    }
    Snapshot { ts: "2026-12-01T10:00:00+07:00".into(), readings }
}

struct Rig {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    bench: Arc<CbBench>,
    events: Arc<Scripted>,
    load: Arc<FakeLoad>,
    seen: Arc<Mutex<Vec<RunProgress>>>,
}

fn rig(tick_ms: u64) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut cfg = BenchConfig::new(data.clone(), Topology::uniform(16, 2));
    cfg.tick = Duration::from_millis(tick_ms);
    cfg.events_poll = Duration::from_millis(20);
    cfg.progress_interval = Duration::from_millis(0);
    cfg.timeout_unit = Duration::from_millis(400);
    cfg.tool_paths = Default::default();
    let events = Arc::new(Scripted::default());
    let load = Arc::new(FakeLoad::new());
    let bench = Arc::new(CbBench::new(cfg, events.clone(), Arc::new(cb_bench::spawn::StdSpawner), load.clone()));
    let seen: Arc<Mutex<Vec<RunProgress>>> = Arc::default();
    let s2 = seen.clone();
    bench.set_progress_sink(Arc::new(move |p| s2.lock().unwrap().push(p)));
    Rig { _dir: dir, data, bench, events, load, seen }
}

impl Rig {
    fn feed(&self, snap: Option<Snapshot>) {
        self.bench.set_sensor_source(Arc::new(move || snap.clone()));
    }
    fn req(&self, test: &str, params: Value) -> StartRequest {
        StartRequest { test: test.into(), params, profile: Some("C9".into()), recipe: None }
    }
    /// The run's terminal progress, waiting up to 10 s.
    fn end_of(&self, run_id: &str) -> RunProgress {
        let t = Instant::now();
        loop {
            if let Some(p) = self.seen.lock().unwrap().iter().find(|p| p.run_id == run_id && p.state != RunState::Running) {
                return p.clone();
            }
            assert!(t.elapsed() < Duration::from_secs(10), "run {run_id} did not end: {:?}", self.seen.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn crumb_logs(&self) -> Vec<std::path::PathBuf> {
        let d = self.data.join("runs").join("catch");
        let mut v: Vec<_> = std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        v.sort();
        v
    }
}

// ---------- adapters ----------

#[test]
fn the_recipes_folder_is_the_one_benchd_names() {
    let d = DataDir::new(std::path::PathBuf::from("X").join("CurveBench"));
    let setup = BenchSetup::new(d.clone(), Topology::uniform(16, 2));
    assert_eq!(setup.config().recipes_dir(), d.recipes_dir());
    assert_eq!(setup.config().data_dir, d.root);
    // and the defaults the runner derives agree with benchd's paths module on this OS
    assert_eq!(BenchConfig::default_data_dir(), DataDir::default_for_os().root);
}

#[test]
fn setup_overrides_only_what_it_is_given() {
    let mut s = BenchSetup::new(DataDir::new("X"), Topology::uniform(16, 2));
    let base = s.config();
    assert_eq!(base.max_load_threads, 32);
    assert_eq!(base.tick, Duration::from_millis(950));
    s.tick = Some(Duration::from_millis(5));
    s.max_load_threads = Some(0);
    let c = s.config();
    assert_eq!(c.tick, Duration::from_millis(5));
    assert_eq!(c.max_load_threads, 1, "never below one thread");
}

#[test]
fn the_sensor_bridge_is_empty_until_fed_and_hands_over_the_pollers_readings_unchanged() {
    use cb_bench::Sensors;
    let b = SensorBridge::default();
    assert!(b.snapshot().is_none(), "no feed yet: no sensors, not zeros");
    let snap = poller_snapshot();
    let s2 = snap.clone();
    b.set(Arc::new(move || Some(s2.clone())));
    let got = b.snapshot().expect("fed");
    assert_eq!(serde_json::to_value(&got.readings).unwrap(), serde_json::to_value(&snap.readings).unwrap());
    assert!(got.readings.iter().any(|r| r.id == "cpu.tctl" && r.value == 61.5));
    assert!(got.readings.iter().any(|r| r.id == "cpu.core.7.eff_clock" && r.value == 5107.0));
    assert!(got.readings.iter().any(|r| r.id == "cpu.core.7.vid" && r.value == 1.0125));
    // the poller says there is nothing young enough: the runner sees no sensors
    b.set(Arc::new(|| None));
    assert!(b.snapshot().is_none());
}

#[test]
fn the_event_bridge_asks_since_the_start_and_passes_only_what_the_runner_looks_at() {
    use cb_bench::Events;
    let src = Arc::new(Scripted::default());
    let mut temp = whea_event(1, Some("2026-12-01T10:00:07+07:00".into()));
    temp.kind = EventKind::TempWarn;
    src.push(whea_event(3, Some("2026-12-01T10:00:05+07:00".into())));
    src.push(temp);
    src.push(unclean_shutdown_event("2026-12-01T10:00:09+07:00".into()));
    let mut fatal = whea_event(4, Some("2026-12-01T10:00:10+07:00".into()));
    fatal.kind = EventKind::WheaFatal;
    src.push(fatal);
    let b = EventBridge::new(src.clone(), Arc::default());
    let got = b.events_since("2026-12-01T10:00:00+07:00");
    let kinds: Vec<EventKind> = got.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, vec![EventKind::WheaCorrected, EventKind::UncleanShutdown, EventKind::WheaFatal]);
    let asked = src.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].since.as_deref(), Some("2026-12-01T10:00:00+07:00"));
    assert!(asked[0].boot.is_none());
}

fn progress(run_id: &str, state: RunState) -> RunProgress {
    RunProgress { run_id: run_id.into(), test: "catch".into(), state, pct: 0.0, crumb: "x".into(), started: "t".into(), ended: None, result: Some(json!({"outcome": "finished"})) }
}

#[test]
fn progress_is_forwarded_as_it_is_and_dropped_before_a_sink_exists() {
    use cb_bench::ProgressSink as _;
    let p = ProgressBridge::new(Arc::default());
    p.emit(&progress("r1", RunState::Running)); // no sink yet: nothing to lose it to, nothing to panic on
    let seen: Arc<Mutex<Vec<RunProgress>>> = Arc::default();
    let s2 = seen.clone();
    p.set(Arc::new(move |x| s2.lock().unwrap().push(x)));
    p.emit(&progress("r1", RunState::Running));
    p.emit(&progress("r1", RunState::Passed));
    let v = seen.lock().unwrap();
    assert_eq!(v.iter().map(|x| x.state).collect::<Vec<_>>(), vec![RunState::Running, RunState::Passed]);
    assert_eq!(v[1].result.as_ref().unwrap(), &json!({"outcome": "finished"}), "an untroubled run's result is not touched");
}

#[test]
fn a_run_that_could_not_read_the_event_log_says_so_instead_of_claiming_no_whea() {
    use cb_bench::{Events as _, ProgressSink as _};
    let src = Arc::new(Scripted::default());
    let health = Arc::new(EventHealth::default());
    let ev = EventBridge::new(src.clone(), health.clone());
    let p = ProgressBridge::new(health);
    let seen: Arc<Mutex<Vec<RunProgress>>> = Arc::default();
    let s2 = seen.clone();
    p.set(Arc::new(move |x| s2.lock().unwrap().push(x)));

    // a failure BEFORE the run began is not this run's problem
    src.fail.store(true, Ordering::SeqCst);
    assert!(ev.events_since("t").is_empty());
    p.emit(&progress("r1", RunState::Running));
    p.emit(&progress("r1", RunState::Passed));
    assert!(seen.lock().unwrap().last().unwrap().result.as_ref().unwrap().get("events_unavailable").is_none());

    // a failure DURING the run is on its terminal progress, and the state is left alone (unknown is not a fail)
    p.emit(&progress("r2", RunState::Running));
    assert!(ev.events_since("t").is_empty());
    p.emit(&progress("r2", RunState::Passed));
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(last.state, RunState::Passed);
    let r = last.result.unwrap();
    assert_eq!(r["outcome"], "finished", "the runner's own result is kept");
    assert!(r["events_unavailable"].as_str().unwrap().contains("access denied"), "{r}");

    // and the next run, with a readable log, is clean again
    src.fail.store(false, Ordering::SeqCst);
    p.emit(&progress("r3", RunState::Running));
    assert!(ev.events_since("t").is_empty());
    p.emit(&progress("r3", RunState::Passed));
    assert!(seen.lock().unwrap().last().unwrap().result.as_ref().unwrap().get("events_unavailable").is_none());
}

#[test]
fn every_runner_error_keeps_its_contract_code_and_data() {
    let f = |e: BenchError| RpcFail::from(map_err(e));
    let busy = f(BenchError::Busy { run_id: "run-7".into() });
    assert_eq!((busy.code, busy.data["run_id"].as_str()), (err::BUSY, Some("run-7")));
    assert_eq!(f(BenchError::NotFound("recipe x".into())).code, err::NOT_FOUND);
    let lim = f(BenchError::limit("recipe_hash", "changed"));
    assert_eq!((lim.code, lim.data["limit"].as_str()), (err::LIMIT_REFUSED, Some("recipe_hash")));
    assert_eq!(f(BenchError::invalid("bad")).code, -32602);
    assert_eq!(f(BenchError::SensorsDown("no readings".into())).code, err::BRIDGE_DOWN);
    assert_eq!(f(BenchError::Io("disk".into())).code, -32603);
}

// ---------- the runner ----------

#[test]
fn a_built_in_run_reads_the_pollers_snapshot_and_reports_every_step_through_the_sink() {
    let r = rig(5);
    r.feed(Some(poller_snapshot()));
    let id = r.bench.start(&r.req("catch", json!({"rounds": 1, "cores": [3]}))).unwrap();
    assert!(id.starts_with("run-"));
    let end = r.end_of(&id);
    assert_eq!(end.state, RunState::Passed, "{end:?}");
    assert_eq!(end.result.as_ref().unwrap()["outcome"], "finished");
    let seen = r.seen.lock().unwrap().clone();
    assert_eq!(seen.first().unwrap().state, RunState::Running);
    assert_eq!(seen.iter().filter(|p| p.state != RunState::Running).count(), 1, "exactly one terminal progress per run");
    assert!(seen.iter().all(|p| p.run_id == id && p.test == "catch"));
    // the crumb log carries the poller's readings for the core under test (Tctl, effective clock, per-core VID)
    let logs = r.crumb_logs();
    assert_eq!(logs.len(), 1);
    let text = std::fs::read_to_string(&logs[0]).unwrap();
    assert!(text.contains("tctl=61.5"), "{text}");
    assert!(text.contains("eff=5103"), "core 3's effective clock: {text}");
    assert!(text.contains("vid=1.0125"), "core 3's own VID, not the package one: {text}");
    assert!(r.load.starts() > 0, "the fake load driver was asked to load; no real load ran");
}

#[test]
fn with_no_sensor_feed_the_columns_are_left_out_and_vmap_refuses() {
    let r = rig(5);
    // nothing is feeding the runner (poller not started / bridge down): never zeros
    let id = r.bench.start(&r.req("catch", json!({"rounds": 1, "cores": [3]}))).unwrap();
    assert_eq!(r.end_of(&id).state, RunState::Passed);
    let text = std::fs::read_to_string(&r.crumb_logs()[0]).unwrap();
    assert!(!text.contains("tctl="), "{text}");
    assert!(!text.contains("vid=") && !text.contains("eff="), "{text}");
    let e = r.bench.start(&r.req("vmap", json!({}))).unwrap_err();
    assert_eq!(e.kind, BackendErrorKind::BridgeDown, "vmap cannot run blind: {e}");
    assert_eq!(RpcFail::from(e).code, err::BRIDGE_DOWN);
}

#[test]
fn a_second_start_is_busy_and_stop_ends_the_run() {
    let r = rig(25);
    r.feed(Some(poller_snapshot()));
    let id = r.bench.start(&r.req("catch", json!({"rounds": 1, "cores": [3]}))).unwrap();
    let e = r.bench.start(&r.req("catch", json!({"rounds": 1, "cores": [4]}))).unwrap_err();
    assert_eq!(e.kind, BackendErrorKind::Busy);
    let f = RpcFail::from(e);
    assert_eq!((f.code, f.data["run_id"].as_str()), (err::BUSY, Some(id.as_str())));
    r.bench.stop(&id).unwrap();
    assert_eq!(r.end_of(&id).state, RunState::Stopped);
    // the slot is free again, and stopping a finished run is not an error; an unknown one is NotFound
    r.bench.stop(&id).unwrap();
    assert_eq!(r.bench.stop("run-nope").unwrap_err().kind, BackendErrorKind::NotFound);
    let id2 = r.bench.start(&r.req("catch", json!({"rounds": 1, "cores": [4]}))).unwrap();
    r.bench.stop(&id2).unwrap();
    r.end_of(&id2);
}

fn recipe(id: &str) -> Recipe {
    Recipe {
        id: id.into(),
        tool: "T".into(),
        launch: Launch { exe: "does-not-matter.exe".into(), args: vec![], cwd: ".".into(), env: BTreeMap::new() },
        done: json!({}),
        fail: json!({}),
        result: json!({}),
        timeout_min: 1,
        approved_by: None,
        approved_at: None,
    }
}

#[test]
fn bad_params_and_unverified_launches_are_refused_before_anything_starts() {
    let r = rig(5);
    // params are validated by the runner (strictly) and arrive as -32602
    let e = r.bench.start(&r.req("catch", json!({"rounds": 0}))).unwrap_err();
    assert_eq!(e.kind, BackendErrorKind::Invalid);
    let e = r.bench.start(&r.req("catch", json!({"bogus": 1}))).unwrap_err();
    assert_eq!(RpcFail::from(e).code, -32602);
    // a non-built-in id with no recipe handed over: nothing verified, nothing to launch (the runner is not asked to look for a file)
    let e = r.bench.start(&r.req("corecycler-screen-1iter", json!({}))).unwrap_err();
    assert_eq!(e.kind, BackendErrorKind::NotFound);
    let with = |test: &str, rec: Recipe, params: Value| StartRequest { test: test.into(), params, profile: None, recipe: Some(rec) };
    // handed a recipe for a different test, or for a built-in id
    assert_eq!(r.bench.start(&with("a", recipe("b"), json!({}))).unwrap_err().kind, BackendErrorKind::Invalid);
    assert_eq!(r.bench.start(&with("catch", recipe("catch"), json!({}))).unwrap_err().kind, BackendErrorKind::Invalid);
    // recipes take no params
    assert_eq!(r.bench.start(&with("a", recipe("a"), json!({"x": 1}))).unwrap_err().kind, BackendErrorKind::Invalid);
    // an object nobody approved never launches (the runner's own approval record is checked too)
    let e = r.bench.start(&with("a", recipe("a"), json!({}))).unwrap_err();
    assert_eq!(e.kind, BackendErrorKind::Limit);
    assert_eq!(RpcFail::from(e).data["limit"], "recipe_approval");
    assert!(r.seen.lock().unwrap().is_empty(), "no run was created");
    assert!(r.bench.runner().active_run().is_none());
}

#[test]
fn a_recipe_is_stored_listed_and_found_by_id() {
    let r = rig(5);
    let mut rec: Recipe = serde_json::from_str(crate::fakes::FIX_RECIPE).unwrap();
    rec.launch.cwd = r.data.to_string_lossy().to_string();
    rec.approved_by = Some("user".into());
    r.bench.save_recipe(&rec).unwrap();
    assert!(r.data.join("recipes").join(format!("{}.json", rec.id)).is_file());
    assert!(r.data.join("recipes").join(format!("{}.approval.json", rec.id)).is_file());
    let t = r.bench.tests().unwrap();
    assert_eq!(t.builtin.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["catch", "screen", "idle", "vmap", "probe", "soak_light", "soak_idle", "soak_heavy"]);
    assert_eq!(t.recipes.len(), 1);
    let found = r.bench.recipe(&rec.id).unwrap().expect("stored");
    assert_eq!(found.launch.cwd, rec.launch.cwd);
    assert_eq!(found.approved_by.as_deref(), Some("user"));
    assert!(r.bench.recipe("nope").unwrap().is_none());
    // no approver, no storing
    rec.approved_by = None;
    assert_eq!(r.bench.save_recipe(&rec).unwrap_err().kind, BackendErrorKind::Invalid);
}

// ---------- crash recovery ----------

/// What a run that was cut short leaves behind: a journal entry still saying `running` and a crumb log with no closing line.
pub fn plant_a_crashed_run(data: &std::path::Path, started: &str, profile: &str) {
    let cfg = BenchConfig::new(data.to_path_buf(), Topology::uniform(16, 2));
    let logs = cfg.runs_dir("catch");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("catch-C9-20261130-222501.log");
    std::fs::write(
        &log,
        "22:25:01.000 START profile=C9 cores=8,9 rounds=1 sensors=True\r\n22:25:02.000 round=1 core=8 phase=full sec=1 vid=1.2\r\n22:25:03.000 round=1 core=9 phase=burst sec=5 vid=1.1\r\n",
    )
    .unwrap();
    let progress = RunProgress {
        run_id: "run-crashed-1".into(),
        test: "catch".into(),
        state: RunState::Running,
        pct: 20.0,
        crumb: "round 1 core 9 burst sec 5".into(),
        started: started.into(),
        ended: None,
        result: None,
    };
    Journal::new(cfg.journal_dir())
        .write(&JournalEntry { progress, profile: Some(profile.into()), params: json!({}), log: Some(log.to_string_lossy().to_string()), tool_pid: None })
        .unwrap();
}

fn hours_ago(h: i64) -> String {
    (chrono::Local::now() - chrono::Duration::hours(h)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

#[test]
fn a_run_left_running_by_a_crash_is_closed_with_its_last_crumb_and_the_unclean_shutdown_reason() {
    let r = rig(5);
    let started = hours_ago(1);
    plant_a_crashed_run(&r.data, &started, "C9");
    // Kernel-Power 41 logged after the run began
    r.events.push(unclean_shutdown_event(hours_ago(0)));
    let rec = r.bench.recover_interrupted();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].profile.as_deref(), Some("C9"), "the profile comes from the journal");
    let p = &rec[0].progress;
    assert_eq!((p.run_id.as_str(), p.state), ("run-crashed-1", RunState::Failed));
    assert_eq!(p.crumb, "interrupted at round 1 core 9 burst sec 5");
    let res = p.result.as_ref().unwrap();
    assert_eq!(res["reason"], "unclean_shutdown");
    assert_eq!(res["outcome"], "interrupted");
    assert_eq!(res["last_step"], json!({"round": 1, "core": 9, "phase": "burst", "sec": 5}));
    // it asked the event source for events since the run began
    assert_eq!(r.events.asked.lock().unwrap()[0].since.as_deref(), Some(started.as_str()));
    // recovery is once only
    assert!(r.bench.recover_interrupted().is_empty());
}

#[test]
fn without_a_kernel_power_41_after_the_start_the_run_is_just_interrupted() {
    let r = rig(5);
    plant_a_crashed_run(&r.data, &hours_ago(1), "C8");
    r.events.push(unclean_shutdown_event(hours_ago(5))); // an older crash is not this run's
    let rec = r.bench.recover_interrupted();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].progress.result.as_ref().unwrap()["reason"], "interrupted");
    assert_eq!(rec[0].profile.as_deref(), Some("C8"));
}

#[test]
fn with_nothing_to_recover_the_event_log_is_not_even_read() {
    let r = rig(5);
    assert!(r.bench.recover_interrupted().is_empty());
    assert!(r.events.asked.lock().unwrap().is_empty());
}
