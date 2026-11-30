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
use cb_bench::fakes::{unclean_shutdown_event, whea_event, FakeLoad};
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
    let bench = Arc::new(CbBench::new(bcfg, events.clone(), Arc::new(cb_bench::spawn::StdSpawner), Arc::new(FakeLoad::new())));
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
    Rig { bridge, d, s, rx, next_id: 1, ledger, bench, events, data, _dir: dir }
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
    assert_eq!(ids, ["catch", "screen", "idle", "vmap"], "the real runner's list, not the fake's");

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
