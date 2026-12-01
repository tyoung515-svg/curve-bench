//! The real bench runner (cb-bench) behind benchd's methods, in process: the real runner, the real SQLite ledger (a temp
//! database) and benchd's own daemon, with a fake load driver (no CPU load at all), a scripted event source and the in-process
//! fake bridge as the sensor source. Requests go through the real request handler, like `tests/methods.rs`.
//!
//! What it proves: a finished run is in the ledger exactly once; `bench.progress` is announced once per state change; the
//! sensor poller's readings reach the crumb log; a crash-interrupted run is closed and written to the ledger; and a recipe
//! is launched from the object benchd verified, not from the file.
//!
//! Nothing here starts a stress test. The only child process is `cb-fake-bridge` (a test double that reads stdin, finds it
//! closed and exits 0), used as the "external tool" of a recipe.

use benchd::backends::*;
use benchd::bench_real::CbBench;
use benchd::daemon::{Daemon, DaemonConfig, Session};
use benchd::fakes::{FakeBiosReader, FakeBridge};
use benchd::ledger_real::CbLedger;
use benchd::paths::DataDir;
use benchd::server::handle_line;
use cb_bench::fakes::{unclean_shutdown_event, whea_event, FakeLoad, FakePower};
use cb_bench::journal::{Journal, JournalEntry};
use cb_bench::{BenchConfig, Topology};
use cb_types::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

// ---------- doubles ----------

#[derive(Default)]
struct Scripted {
    events: Mutex<Vec<Event>>,
    fail: AtomicBool,
}

impl EventSource for Scripted {
    fn list(&self, q: &EventQuery) -> Result<Vec<Event>, BackendError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(BackendError::other("event log unreadable"));
        }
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

fn now_ts() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn secs_ago(s: i64) -> String {
    (chrono::Local::now() - chrono::Duration::seconds(s)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// What a run cut short by a freeze leaves behind: a journal entry still saying `running` and a crumb log with no closing line.
fn plant_a_crashed_run(data: &Path, started: &str, profile: &str) {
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

// ---------- rig ----------

struct Rig {
    bridge: Arc<FakeBridge>,
    d: Arc<Daemon>,
    s: Arc<Session>,
    rx: mpsc::Receiver<String>,
    next_id: u64,
    ledger: Arc<CbLedger>,
    bench: Arc<CbBench>,
    events: Arc<Scripted>,
    power: Arc<FakePower>,
    data: PathBuf,
    _dir: tempfile::TempDir,
}

/// A started daemon over a fresh data folder (or `dir`'s, to simulate a restart): real runner with a fake load driver, real
/// ledger, in-process fake bridge for sensors. `tick_ms` is the runner's step (950 in production).
async fn rig_in(dir: tempfile::TempDir, tick_ms: u64, before: impl FnOnce(&Path)) -> Rig {
    rig_cfg(dir, tick_ms, |_| {}, before).await
}

async fn rig_cfg(dir: tempfile::TempDir, tick_ms: u64, tweak: impl FnOnce(&mut BenchConfig), before: impl FnOnce(&Path)) -> Rig {
    let data = dir.path().join("data");
    before(&data);
    let data_dir = DataDir::new(data.clone());
    data_dir.ensure().unwrap();
    let ledger = Arc::new(CbLedger::open(&data_dir.ledger_db()).unwrap());
    let events = Arc::new(Scripted::default());
    let mut bcfg = BenchConfig::new(data.clone(), Topology::uniform(16, 2));
    bcfg.tick = Duration::from_millis(tick_ms);
    bcfg.events_poll = Duration::from_millis(20);
    bcfg.progress_interval = Duration::from_millis(0);
    bcfg.timeout_unit = Duration::from_millis(400);
    bcfg.tool_paths = Default::default();
    tweak(&mut bcfg);
    let power = Arc::new(FakePower::new());
    let bench = Arc::new(CbBench::new_with_power(bcfg, events.clone(), Arc::new(cb_bench::spawn::StdSpawner), Arc::new(FakeLoad::new()), power.clone()));
    let bridge = Arc::new(FakeBridge::new());
    let backends = Backends { bridge: bridge.clone(), bios: Arc::new(FakeBiosReader), events: events.clone(), ledger: ledger.clone(), bench: bench.clone() };
    let mut cfg = DaemonConfig::new(data_dir);
    cfg.persist = false;
    cfg.default_poll = Duration::from_millis(250);
    let d = Daemon::new(cfg, backends);
    d.start();
    let (tx, rx) = mpsc::channel(256);
    let s = Session::new(d.hub.new_id(), tx);
    d.hub.add(s.clone());
    Rig { bridge, d, s, rx, next_id: 1, ledger, bench, events, power, data, _dir: dir }
}

async fn rig(tick_ms: u64) -> Rig {
    rig_in(tempfile::tempdir().unwrap(), tick_ms, |_| {}).await
}

impl Rig {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        let resp = handle_line(&self.d, &self.s, line.as_bytes()).await.expect("answered");
        serde_json::from_str(&resp).unwrap()
    }
    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("error").is_none(), "{method} failed: {v}");
        assert_eq!(v["result"]["v"], 1);
        v["result"].clone()
    }
    async fn err(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("result").is_none(), "{method} should have failed: {v}");
        v["error"].clone()
    }

    /// Wait (up to 10 s) until the sensor poller has a snapshot the runner can use.
    async fn wait_for_sensors(&self) {
        let t = Instant::now();
        while self.d.sensors.latest_snapshot(Duration::from_secs(5)).is_none() {
            assert!(t.elapsed() < Duration::from_secs(10), "the poller never produced a snapshot");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn run_rows(&self) -> Vec<LedgerRow> {
        self.ledger.query(&LedgerQuery { kind: Some("run".into()), limit: None }).unwrap()
    }

    /// Wait (up to 15 s) for the ledger to hold a run row with this id.
    async fn row_for(&self, run_id: &str) -> LedgerRow {
        let want = format!("run-{run_id}");
        let t = Instant::now();
        loop {
            if let Some(r) = self.run_rows().into_iter().find(|r| r.id == want) {
                return r;
            }
            assert!(t.elapsed() < Duration::from_secs(15), "no ledger row {want}; rows: {:?}", self.run_rows());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Every `bench.progress` notification received so far.
    fn progress_so_far(&mut self) -> Vec<RunProgress> {
        let mut out = vec![];
        while let Ok(l) = self.rx.try_recv() {
            let v: Value = serde_json::from_str(&l).unwrap();
            if v["method"] == "bench.progress" {
                out.push(serde_json::from_value(v["params"].clone()).unwrap());
            }
        }
        out
    }

    fn crumb_text(&self, test: &str) -> String {
        let dir = self.data.join("runs").join(test);
        let mut logs: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
        logs.sort();
        assert_eq!(logs.len(), 1, "one crumb log: {logs:?}");
        std::fs::read_to_string(&logs[0]).unwrap()
    }
}

// ====================================================================================================
// A built-in run, end to end
// ====================================================================================================

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_run_is_in_the_ledger_exactly_once_and_announced_once() {
    let mut r = rig(5).await;
    r.wait_for_sensors().await;
    let t = r.ok("bench.tests", json!({})).await;
    let ids: Vec<&str> = t["builtin"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["catch", "screen", "idle", "vmap", "probe", "soak_light", "soak_idle", "soak_heavy"], "the real runner's list, not the fake's");
    let groups: Vec<&str> = t["builtin"].as_array().unwrap().iter().map(|d| d["group"].as_str().unwrap()).collect();
    assert_eq!(groups, ["quick", "quick", "quick", "quick", "quick", "soak", "soak", "soak"]);

    let run = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await;
    let run_id = run["run_id"].as_str().unwrap().to_string();
    let row = r.row_for(&run_id).await;

    // give a (wrong) second writer every chance to show itself, then count
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rows = r.run_rows();
    assert_eq!(rows.len(), 1, "one run, one row: {rows:?}");
    assert_eq!(rows.iter().filter(|x| x.id == format!("run-{run_id}")).count(), 1);
    assert_eq!(row.kind, "run");
    assert_eq!(row.profile.as_deref(), Some("C9"));
    assert_eq!(row.data["test"], "catch");
    assert_eq!(row.data["bench"], "Catch test", "the old ledgers name a run by its display name");
    assert_eq!(row.data["result"], "pass");
    assert_eq!(row.data["run_id"], run_id.as_str());
    assert_eq!(row.data["detail"]["outcome"], "finished");
    assert_eq!(row.data["detail"]["sensors"], true);
    assert_eq!(row.data["detail"]["reason"], "none");
    assert!(row.data["ended"].is_string());
    assert!(r.d.gate.active().is_none(), "the slot is free again");

    // notifications: running first, exactly one terminal state, all for this run
    let progress = r.progress_so_far();
    assert_eq!(progress.first().unwrap().state, RunState::Running);
    assert_eq!(progress.iter().filter(|p| p.state != RunState::Running).count(), 1, "{progress:?}");
    assert_eq!(progress.last().unwrap().state, RunState::Passed);
    assert!(progress.iter().all(|p| p.run_id == run_id && p.test == "catch"));

    // the poller's readings reached the crumb log: the fixture's core 3 effective clock, and Tctl
    let crumbs = r.crumb_text("catch");
    assert!(crumbs.contains("eff=3060"), "{crumbs}");
    assert!(crumbs.contains("tctl=5"), "{crumbs}");

    // and the ledger answers over the method, newest first
    let q = r.ok("ledger.query", json!({"kind": "run"})).await;
    assert_eq!(q["rows"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_run_and_a_second_start_while_busy() {
    let mut r = rig(25).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    // benchd's gate answers Busy before the runner is asked, naming the run
    let busy = r.err("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [4]}})).await;
    assert_eq!(busy["code"], err::BUSY);
    assert_eq!(busy["data"]["run_id"], run_id.as_str());
    assert_eq!(r.err("bench.stop", json!({"run_id": "run-nope"})).await["code"], err::NOT_FOUND);
    assert_eq!(r.ok("bench.stop", json!({"run_id": run_id})).await["ok"], true);
    let row = r.row_for(&run_id).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.run_rows().len(), 1, "stopped is recorded once");
    assert_eq!(row.data["result"], "stopped");
    assert_eq!(row.data["detail"]["outcome"], "stopped");
    let progress = r.progress_so_far();
    assert_eq!(progress.iter().filter(|p| p.state != RunState::Running).count(), 1);
    assert_eq!(progress.last().unwrap().state, RunState::Stopped);
    // the slot is free: another run starts
    let again = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [4]}})).await["run_id"].as_str().unwrap().to_string();
    r.ok("bench.stop", json!({"run_id": again})).await;
    r.row_for(&again).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whea_event_during_the_run_fails_it_and_the_ledger_says_so_once() {
    let mut r = rig(5).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    // the event source (the real one, in production) reports a corrected machine check on core 3 after the run began
    r.events.events.lock().unwrap().push(whea_event(3, Some(now_ts())));
    let row = r.row_for(&run_id).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.run_rows().len(), 1);
    assert_eq!(row.data["result"], "fail");
    assert_eq!(row.data["detail"]["reason"], "whea");
    assert_eq!(row.data["detail"]["whea"][0]["core"], 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_event_log_is_said_on_the_run_that_could_not_check_it() {
    let mut r = rig(5).await;
    r.wait_for_sensors().await;
    r.events.fail.store(true, Ordering::SeqCst);
    let run_id = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    let row = r.row_for(&run_id).await;
    // not a fail (nothing was seen), and not a silent "no WHEA" either
    assert_eq!(row.data["result"], "pass");
    assert!(row.data["detail"]["events_unavailable"].as_str().unwrap().contains("event log"), "{}", row.data["detail"]);
    let last = r.progress_so_far().pop().unwrap();
    assert!(last.result.unwrap()["events_unavailable"].is_string());
}

// ====================================================================================================
// Crash recovery
// ====================================================================================================

#[tokio::test(flavor = "multi_thread")]
async fn a_run_left_running_by_a_freeze_is_closed_and_written_to_the_ledger_once() {
    let started = secs_ago(3600);
    let dir = tempfile::tempdir().unwrap();
    let mut r = rig_in(dir, 5, |data| plant_a_crashed_run(data, &started, "C9")).await;
    // Kernel-Power 41, logged at the next boot (after the run began)
    r.events.events.lock().unwrap().push(unclean_shutdown_event(secs_ago(1800)));

    r.d.recover_interrupted_runs().await;
    let rows = r.run_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.id, "run-run-crashed-1");
    assert_eq!(row.ts, started, "the row is dated when the run began; the end of a run that died is not known");
    assert_eq!(row.profile.as_deref(), Some("C9"), "the profile the run was started on, from the journal");
    assert_eq!(row.data["test"], "catch");
    assert_eq!(row.data["bench"], "Catch test");
    assert_eq!(row.data["result"], "fail");
    assert_eq!(row.data["interrupted"], true);
    assert_eq!(row.data["reason"], "unclean_shutdown");
    assert_eq!(row.data["note"], "interrupted at round 1 core 9 burst sec 5", "the last crumb");
    assert!(row.data["ended"].is_null());
    assert!(row.data["recovered_at"].is_string());
    assert_eq!(row.data["detail"]["outcome"], "interrupted");
    assert_eq!(row.data["detail"]["last_step"], json!({"round": 1, "core": 9, "phase": "burst", "sec": 5}));
    assert_eq!(row.data["detail"]["unclean_shutdown"]["kind"], "unclean_shutdown");

    // asking again changes nothing
    r.d.recover_interrupted_runs().await;
    assert_eq!(r.run_rows().len(), 1);

    // a restart over the same data folder: the journal says the run is closed, so there is nothing to recover and nothing doubled
    let data = r.data.clone();
    let dir = std::mem::replace(&mut r._dir, tempfile::tempdir().unwrap());
    drop(r);
    let r2 = rig_in(dir, 5, |_| {}).await;
    assert_eq!(r2.data, data);
    r2.d.recover_interrupted_runs().await;
    assert_eq!(r2.run_rows().len(), 1, "still one row after a restart");
    assert_eq!(r2.bench.runner().status("run-crashed-1").unwrap().state, RunState::Failed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_freeze_without_a_kernel_power_41_is_recorded_as_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let r = rig_in(dir, 5, |data| plant_a_crashed_run(data, &secs_ago(3600), "C8")).await;
    r.d.recover_interrupted_runs().await;
    let rows = r.run_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].data["reason"], "interrupted");
    assert_eq!(rows[0].profile.as_deref(), Some("C8"));
}

// ====================================================================================================
// Recipes: what benchd verified is what runs
// ====================================================================================================

fn tool_recipe(data: &Path) -> Recipe {
    Recipe {
        id: "test-tool".into(),
        tool: "Test tool".into(),
        // a test double that exits 0 at once (its stdin is closed): no log, so "done" is the exit code
        launch: Launch { exe: env!("CARGO_BIN_EXE_cb-fake-bridge").into(), args: vec![], cwd: data.to_string_lossy().to_string(), env: Default::default() },
        done: json!({}),
        fail: json!({"whea": true}),
        result: json!({}),
        timeout_min: 1,
        approved_by: None,
        approved_at: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_recipe_runs_through_benchd_and_a_changed_file_is_refused() {
    let mut r = rig(5).await;
    let rec = tool_recipe(&r.data);
    // not approved yet: not runnable
    r.bench.runner().recipe_save(rec.clone(), "user").unwrap(); // stored by the runner, but benchd has no approval on record
    let e = r.err("bench.run", json!({"test": "test-tool"})).await;
    assert_eq!((e["code"].as_i64(), e["data"]["limit"].as_str()), (Some(err::LIMIT_REFUSED), Some("recipe.not_approved")));

    // approved through the method: runs, and is in the ledger once under the tool's name
    assert_eq!(r.ok("bench.recipe_save", json!({"recipe": rec, "approved_by": "user"})).await["ok"], true);
    let run_id = r.ok("bench.run", json!({"test": "test-tool", "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    let row = r.row_for(&run_id).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.run_rows().len(), 1);
    assert_eq!((row.data["result"].as_str(), row.data["bench"].as_str()), (Some("pass"), Some("Test tool")));
    assert_eq!(row.data["detail"]["exit_code"], 0);

    // the stored file is edited afterwards: benchd's own hash check refuses it before the runner is asked
    let file = r.data.join("recipes").join("test-tool.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["launch"]["args"] = json!(["--evil"]);
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
    let e = r.err("bench.run", json!({"test": "test-tool"})).await;
    assert_eq!(e["data"]["limit"], "recipe.hash_mismatch");
    assert_eq!(r.run_rows().len(), 1, "a refused run leaves no row");
    assert!(r.d.gate.active().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recipe_benchd_verified_is_launched_even_if_the_file_changes_after_the_check() {
    let r = rig(5).await;
    let rec = tool_recipe(&r.data);
    r.bench.save_recipe(&Recipe { approved_by: Some("user".into()), ..rec }).unwrap();
    // benchd reads the recipe and verifies it (its check is covered above) ...
    let verified = r.bench.recipe("test-tool").unwrap().expect("stored");
    assert!(verified.launch.args.is_empty());
    // ... and then the file on disk is replaced by something that would run a different program
    let file = r.data.join("recipes").join("test-tool.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["launch"]["exe"] = json!("C:/this/does/not/exist/evil.exe");
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
    // the verified object is what starts: it runs and passes (evil.exe would fail to spawn)
    let id = r.bench.start(&StartRequest { test: "test-tool".into(), params: json!({}), profile: Some("C9".into()), recipe: Some(verified.clone()) }).unwrap();
    let t = Instant::now();
    let end = loop {
        let p = r.bench.runner().status(&id).unwrap();
        if p.state != RunState::Running {
            break p;
        }
        assert!(t.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(end.state, RunState::Passed, "{end:?}");
    assert_eq!(end.result.unwrap()["exit_code"], 0);
    // handing over an object that is not what was approved is refused by the runner as well
    let mut forged = verified;
    forged.launch.exe = "C:/this/does/not/exist/evil.exe".into();
    let e = r.bench.start(&StartRequest { test: "test-tool".into(), params: json!({}), profile: None, recipe: Some(forged) }).unwrap_err();
    assert_eq!(e.kind, BackendErrorKind::Limit);
    assert_eq!(e.data["limit"], "recipe_hash");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clean_shutdown_stops_the_run_and_records_it_instead_of_abandoning_it() {
    let mut r = rig(25).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    assert!(r.d.gate.is_active(&run_id));
    r.d.shutdown().await; // what the service stop does
    // by the time shutdown returns the run has ended and its row is written
    let rows = r.run_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].id, format!("run-{run_id}"));
    assert_eq!(rows[0].data["result"], "stopped");
    assert!(r.d.gate.active().is_none());
    assert_eq!(r.bench.runner().status(&run_id).unwrap().state, RunState::Stopped);
    // so the next start has nothing to recover
    assert!(r.bench.recover_interrupted().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_that_dies_mid_run_fails_the_run_with_sensors_lost_and_the_ledger_says_so() {
    // 76 steps of 50 ms (3.8 s); the runner gives up on missing sensors after 500 ms
    let mut r = rig_cfg(tempfile::tempdir().unwrap(), 50, |c| c.sensors_lost_after = Duration::from_millis(500), |_| {}).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 2, "cores": [3]}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(r.d.gate.is_active(&run_id), "running fine while the bridge answers");
    r.bridge.set_down(true); // the poller gets no more readings; the feed goes quiet about 2 s later
    let t = Instant::now();
    let row = r.row_for(&run_id).await;
    assert!(t.elapsed() < Duration::from_secs(3), "the run was cut off well before its end (3.8 s): {:?}", t.elapsed());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.run_rows().len(), 1);
    assert_eq!(row.data["result"], "fail");
    assert_eq!(row.data["detail"]["outcome"], "aborted");
    assert_eq!(row.data["detail"]["reason"], "sensors_lost");
    assert!(r.d.gate.active().is_none());
    let last = r.progress_so_far().pop().unwrap();
    assert_eq!((last.state, last.result.unwrap()["reason"].as_str().map(String::from)), (RunState::Failed, Some("sensors_lost".into())));
}

// ====================================================================================================
// The core probe (0.2), end to end
// ====================================================================================================

#[tokio::test(flavor = "multi_thread")]
async fn a_core_probe_is_in_the_ledger_with_data_probe_and_its_own_cores_numbers() {
    // the fake bridge's `hello` says 2 CCDs; benchd tells the runner when bench.run asks for a probe. Its sensor fixture is static, which is
    // enough to see WHICH core's numbers and WHICH CCD's temperature end up in the result.
    let mut r = rig(5).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "probe", "params": {"seconds_per_core": 8, "cores": [3, 9]}, "profile": "C10"})).await["run_id"].as_str().unwrap().to_string();
    let row = r.row_for(&run_id).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.run_rows().len(), 1, "one run, one row");
    assert_eq!((row.data["test"].as_str(), row.data["bench"].as_str(), row.data["result"].as_str()), (Some("probe"), Some("Core probe"), Some("pass")));
    assert_eq!(row.profile.as_deref(), Some("C10"));

    // data.probe is the contract object
    let probe: ProbeResult = serde_json::from_value(row.data["probe"].clone()).expect("data.probe is a ProbeResult");
    assert_eq!((probe.secs_per_core, probe.load.as_str(), probe.profile.as_str()), (8, "2 threads (both SMT siblings), spin, pinned", "C10"));
    assert_eq!(probe.cores.iter().map(|c| (c.core, c.samples)).collect::<Vec<_>>(), vec![(3, 3), (9, 3)]);
    let keys: Vec<&str> = row.data["probe"].as_object().unwrap().keys().map(|k| k.as_str()).collect();
    let mut keys = keys;
    keys.sort_unstable();
    assert_eq!(keys, ["cores", "load", "load_kind", "profile", "secs_per_core"], "nothing but the contract's keys under data.probe (a spin carries only the kind beside the original four)");
    assert_eq!(probe.load_kind.as_deref(), Some("spin"));
    // core 3 and core 9 read their own rows of the fixture, and their own CCD (0 and 1)
    let (c3, c9) = (&probe.cores[0], &probe.cores[1]);
    assert_eq!((c3.eff_mhz, c3.clock_mhz, c3.usage_pct, c3.power_w, c3.ccd_temp_c), (Some(3060.0), Some(5100.0), Some(15.0), Some(1.8), Some(53.8)));
    assert_eq!((c9.eff_mhz, c9.clock_mhz, c9.usage_pct, c9.power_w, c9.ccd_temp_c), (Some(3060.0), Some(5100.0), Some(21.0), Some(1.9), Some(50.3)));
    assert!(c3.tctl_c.is_some() && c3.vcore_v == Some(1.062));
    // the fixture's usage_min readings (the less busy thread) reach the probe result, and are never above the busier thread
    for c in [c3, c9] {
        assert!(c.usage_min_pct.is_some_and(|m| m > 0.0 && m <= c.usage_pct.unwrap()), "{c:?}");
    }
    // the fixture is the HWiNFO machine: each core's own VID (never the package cpu.vid, the max over cores, which is 1.285)
    assert_eq!((c3.vid_v, c9.vid_v), (Some(1.285), Some(1.28)));

    // the same object is RunProgress.result of the passed run (with the usual run keys beside it)
    let last = r.progress_so_far().pop().unwrap();
    assert_eq!(last.state, RunState::Passed);
    let res = last.result.unwrap();
    assert_eq!(serde_json::from_value::<ProbeResult>(res.clone()).unwrap(), probe);
    assert_eq!(res["outcome"], "finished");
    assert_eq!(row.data["detail"]["cores"], res["cores"]);
    // the log says rest-then-load, per core
    let crumbs = r.crumb_text("probe");
    assert!(crumbs.contains("core=9 phase=rest sec=4 ") && crumbs.contains("core=9 phase=load sec=8 "), "{crumbs}");
    assert!(crumbs.trim_end().ends_with("DONE all cores probed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_probe_that_does_not_pass_still_keeps_its_data_probe_on_its_ledger_row() {
    // Found 2026-12-01: a probe cut short keeps the per-core lines it gathered; scoring reads only rows with result "pass"
    let mut r = rig(25).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "probe", "params": {"seconds_per_core": 60, "cores": [3]}, "profile": "C10"})).await["run_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(200)).await;
    r.ok("bench.stop", json!({"run_id": run_id})).await;
    let row = r.row_for(&run_id).await;
    assert_eq!(row.data["result"], "stopped");
    assert_eq!(row.data["probe"]["cores"][0]["core"], 3, "{}", row.data);
    // every run row records the live tune read at its start and the CO check against its profile
    assert!(row.data.get("live_tune").is_some(), "{}", row.data);
    assert!(row.data["co_check"]["status"].is_string(), "{}", row.data);
}

#[tokio::test(flavor = "multi_thread")]
async fn other_tests_never_get_a_probe_key() {
    let mut r = rig(5).await;
    r.wait_for_sensors().await;
    let run_id = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    let row = r.row_for(&run_id).await;
    assert!(row.data.get("probe").is_none());
}


// ====================================================================================================
// Overnight soaks, end to end
// ====================================================================================================

#[tokio::test(flavor = "multi_thread")]
async fn an_overnight_soak_is_in_the_ledger_with_its_summary_and_gets_the_longer_backstop() {
    // 1 "hour" of the soak is 300 ms here; the runner's step is 0 ms (a step costs only its crumb write)
    // (progress is throttled: the test's notification queue holds 256, and a step of 0 ms would overflow it with one report per step)
    let mut r = rig_cfg(
        tempfile::tempdir().unwrap(),
        0,
        |c| {
            c.soak_hour = Duration::from_millis(300);
            c.progress_interval = Duration::from_millis(20);
        },
        |_| {},
    )
    .await;
    r.wait_for_sensors().await;
    r.power.set_plan(30);
    r.power.set_idle_secs(Some(6 * 3600));
    let run_id = r.ok("bench.run", json!({"test": "soak_light", "params": {"hours": 2, "catch_rounds": 1, "cores": [3], "idle_min": 5}, "profile": "C10"})).await["run_id"].as_str().unwrap().to_string();
    // the gate's backstop is 16.5 hours, not the 6 of the quick tests
    let a = r.d.gate.active().expect("running");
    assert!(a.deadline.duration_since(a.started) >= Duration::from_secs(16 * 3600 + 30 * 60), "{:?}", a.deadline.duration_since(a.started));
    let row = r.row_for(&run_id).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.run_rows().len(), 1, "one soak, one row");
    assert_eq!((row.data["test"].as_str(), row.data["bench"].as_str(), row.data["result"].as_str()), (Some("soak_light"), Some("Overnight light soak"), Some("pass")));
    assert_eq!(row.profile.as_deref(), Some("C10"));
    // data.summary is the contract object, and the note is its one-line text
    let s: SoakSummary = serde_json::from_value(row.data["summary"].clone()).expect("data.summary is a SoakSummary");
    assert_eq!((s.kind.as_str(), s.outcome.as_str(), s.keep_awake.as_str()), ("soak_light", "finished", "held"));
    assert!(s.cycles >= 1 && s.whea.total == 0 && s.tctl_peak_c.is_some(), "{s:?}");
    assert_eq!(row.data["note"], s.text.as_str());
    let p = s.power.expect("the power plan was read");
    assert_eq!((p.ac_sleep_min, p.may_sleep, p.note.as_deref()), (Some(30), true, Some("the PC may go to sleep right after this run")));
    // the keep-awake request was made once and let go before the run was over
    assert_eq!((r.power.acquired(), r.power.released()), (1, 1));
    // the progress notifications carried the live block while it ran, and the terminal one the summary
    let progress = r.progress_so_far();
    assert!(progress.iter().filter(|p| p.state == RunState::Running).any(|p| p.result.as_ref().is_some_and(|x| x["live"]["kind"] == "soak_light" && x["live"]["cycle"].as_u64() >= Some(1))));
    let last = progress.last().unwrap();
    assert_eq!(last.state, RunState::Passed);
    assert!(last.result.as_ref().unwrap().get("live").is_none() && last.result.as_ref().unwrap()["soak"]["kind"] == "soak_light");
    // a quick test never gets a summary key
    let id2 = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C10"})).await["run_id"].as_str().unwrap().to_string();
    assert!(r.row_for(&id2).await.data.get("summary").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_heavy_soak_needs_a_recipe_benchd_approved_and_blocks_editing_it_while_it_runs() {
    let mut r = rig_cfg(tempfile::tempdir().unwrap(), 0, |c| {
        c.soak_hour = Duration::from_millis(800);
        c.poll = Duration::from_millis(20);
    }, |_| {}).await;
    r.wait_for_sensors().await;
    let rec = tool_recipe(&r.data);
    // no recipe named, an unknown one, one the runner stored but benchd never approved
    assert_eq!(r.err("bench.run", json!({"test": "soak_heavy", "params": {}})).await["code"], -32602);
    assert_eq!(r.err("bench.run", json!({"test": "soak_heavy", "params": {"recipe": "nope"}})).await["code"], err::NOT_FOUND);
    r.bench.runner().recipe_save(rec.clone(), "user").unwrap();
    let e = r.err("bench.run", json!({"test": "soak_heavy", "params": {"recipe": "test-tool"}})).await;
    assert_eq!((e["code"].as_i64(), e["data"]["limit"].as_str()), (Some(err::LIMIT_REFUSED), Some("recipe.not_approved")));
    assert!(r.d.gate.active().is_none() && r.power.acquired() == 0, "nothing started");

    // approved through the method: it loops, and the recipe cannot be edited while the soak runs
    assert_eq!(r.ok("bench.recipe_save", json!({"recipe": rec, "approved_by": "user"})).await["ok"], true);
    let run_id = r.ok("bench.run", json!({"test": "soak_heavy", "params": {"recipe": "test-tool", "hours": 1}, "profile": "C10"})).await["run_id"].as_str().unwrap().to_string();
    assert_eq!(r.d.gate.active().unwrap().recipe.as_deref(), Some("test-tool"));
    let busy = r.err("bench.recipe_save", json!({"recipe": tool_recipe(&r.data), "approved_by": "user"})).await;
    assert_eq!(busy["code"], err::BUSY);
    let row = r.row_for(&run_id).await;
    let s: SoakSummary = serde_json::from_value(row.data["summary"].clone()).unwrap();
    assert_eq!((row.data["test"].as_str(), row.data["result"].as_str()), (Some("soak_heavy"), Some("pass")));
    assert_eq!((s.kind.as_str(), s.outcome.as_str()), ("soak_heavy", "finished"));
    assert!(s.cycles >= 2 && s.iterations.len() as u32 == s.cycles, "the recipe ran more than once: {s:?}");
    assert!(s.iterations.iter().all(|i| i.outcome == "passed" || i.outcome == "cut_at_end"));
    assert_eq!(row.data["detail"]["recipe"], "test-tool");
    // the stored file is edited afterwards: benchd's own hash check refuses the next soak
    let file = r.data.join("recipes").join("test-tool.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["launch"]["args"] = json!(["--evil"]);
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
    let e = r.err("bench.run", json!({"test": "soak_heavy", "params": {"recipe": "test-tool"}})).await;
    assert_eq!(e["data"]["limit"], "recipe.hash_mismatch");
    assert!(r.d.gate.active().is_none());
}

/// A soak that froze in the idle gap of its third cycle: the journal still says running, the crumb log has no closing line.
fn plant_a_frozen_soak(data: &Path, started: &str) {
    let cfg = BenchConfig::new(data.to_path_buf(), Topology::uniform(16, 2));
    let logs = cfg.runs_dir("soak_light");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("soak_light-C10-20261202-030711.log");
    let t0 = chrono::DateTime::parse_from_rfc3339(started).unwrap();
    let lines: [(i64, &str); 8] = [
        (0, "START test=soak_light profile=C10 cores=8,9 rounds=1 sensors=True hours=6.00 idle_min=40"),
        (1, "PHASE cycle=1 catch start"),
        (2, "round=1 core=8 phase=full cycle=1 sec=1 tctl=61.5"),
        (40, "WHEA Corrected machine check (WHEA 47) core=8 bank=0 status=0x1"),
        (2460, "PHASE cycle=1 done"),
        (2462, "round=1 core=9 phase=burst cycle=2 sec=4 tctl=70.25"),
        (5000, "PHASE cycle=2 idle start 40 min"),
        (9000, "phase=idle cycle=2 sec=1431 tctl=40"),
    ];
    let mut text = String::new();
    for (off, l) in lines {
        text += &format!("{} {l}\r\n", (t0 + chrono::Duration::seconds(off)).format("%H:%M:%S%.3f"));
    }
    std::fs::write(&log, text).unwrap();
    let progress = RunProgress { run_id: "run-frozen-soak".into(), test: "soak_light".into(), state: RunState::Running, pct: 40.0, crumb: "cycle 2 idle sec 1431".into(), started: started.into(), ended: None, result: None };
    Journal::new(cfg.journal_dir())
        .write(&JournalEntry { progress, profile: Some("C10".into()), params: json!({"hours": 6}), log: Some(log.to_string_lossy().to_string()), tool_pid: None })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_soak_that_froze_mid_night_is_in_the_ledger_with_what_was_running_and_when() {
    let started = "2026-12-02T03:07:11+07:00";
    let dir = tempfile::tempdir().unwrap();
    let r = rig_in(dir, 5, |data| plant_a_frozen_soak(data, started)).await;
    // Kernel-Power 41, logged at the next boot (after the last crumb, which was 2.5 hours into the run)
    r.events.events.lock().unwrap().push(unclean_shutdown_event("2026-12-02T05:52:30+07:00".into()));
    r.d.recover_interrupted_runs().await;
    let rows = r.run_rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!((row.id.as_str(), row.ts.as_str(), row.profile.as_deref()), ("run-run-frozen-soak", started, Some("C10")));
    assert_eq!((row.data["result"].as_str(), row.data["interrupted"].as_bool(), row.data["reason"].as_str()), (Some("fail"), Some(true), Some("unclean_shutdown")));
    assert_eq!((row.data["test"].as_str(), row.data["bench"].as_str()), (Some("soak_light"), Some("Overnight light soak")));
    // what was running: the last crumb, in the PowerShell soak's words
    let note = row.data["note"].as_str().unwrap();
    assert!(note.starts_with("interrupted at cycle 2 idle sec 1431: cut short after about 2.5 of 6.0 h, 2 cycles, 1 WHEA event (core 8), 1 unclean shutdown"), "{note}");
    // and when: the last crumb written, and the unclean shutdown that went with it
    assert_eq!(row.data["last_crumb_at"], "2026-12-02T05:37:11+07:00");
    assert_eq!(row.data["unclean_shutdown_at"], "2026-12-02T05:52:30+07:00");
    assert!(row.data["ended"].is_null() && row.data["recovered_at"].is_string());
    let s: SoakSummary = serde_json::from_value(row.data["summary"].clone()).unwrap();
    assert!(s.interrupted);
    assert_eq!((s.cycles, s.cycles_complete, s.unclean_shutdowns, s.whea.by_core.get("8").copied()), (2, 1, 1, Some(1)));
    assert_eq!(row.data["detail"]["last_step"], json!({"round": null, "core": null, "phase": "idle", "sec": 1431, "cycle": 2}));
    // once only
    r.d.recover_interrupted_runs().await;
    assert_eq!(r.run_rows().len(), 1);
}
