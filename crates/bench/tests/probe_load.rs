//! The load options of the core probe (`load`: spin | heavy | low) through `BenchRunner` with a fake load driver and a FAKE power plan:
//! no CPU load is generated and the real power plan is never read or written. What is checked is the contract of the `low` load: the cap goes
//! on after its crumb line, comes off on every way out of the run (stop, abort, panic, failed start), and a cap a dead process left on is put
//! back at the next start, from the crumb line.

mod common;
use cb_bench::crumb::CrumbWriter;
use cb_bench::fakes::{whea_event, CollectSink, FakeEvents, FakeLoad, FakePower, FakeSensors, FAKE_PLAN};
use cb_bench::journal::{Journal, JournalEntry};
use cb_bench::load::Kernel;
use cb_bench::{Backends, BenchConfig, BenchError, BenchRunner, Sensors, Topology};
use cb_types::{ProbeResult, RunProgress, RunState, Snapshot};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Sensors that remember what the fake power plan said at every snapshot (so a test can see the cap was on while the load ran), and that can
/// be told to panic at the Nth snapshot.
struct SpySensors {
    inner: FakeSensors,
    power: Arc<FakePower>,
    seen: Mutex<Vec<Option<u32>>>,
    calls: AtomicUsize,
    panic_at: AtomicUsize,
}

impl Sensors for SpySensors {
    fn snapshot(&self) -> Option<Snapshot> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.panic_at.load(Ordering::SeqCst) {
            panic!("the sensor source blew up (a test)");
        }
        self.seen.lock().unwrap().push(self.power.cpu_pct());
        self.inner.snapshot()
    }
}

struct Rig {
    runner: BenchRunner,
    load: Arc<FakeLoad>,
    events: Arc<FakeEvents>,
    power: Arc<FakePower>,
    spy: Arc<SpySensors>,
    dir: tempfile::TempDir,
}

fn rig(tweak: impl FnOnce(&mut BenchConfig)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let power = Arc::new(FakePower::new());
    let r = rig_in(dir, power, tweak);
    r
}

fn rig_in(dir: tempfile::TempDir, power: Arc<FakePower>, tweak: impl FnOnce(&mut BenchConfig)) -> Rig {
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    cfg.tick = Duration::from_millis(2);
    cfg.events_poll = Duration::from_millis(20);
    cfg.progress_interval = Duration::from_millis(0);
    cfg.tool_paths = Default::default();
    cfg.set_ccds(2);
    tweak(&mut cfg);
    let load = Arc::new(FakeLoad::new());
    let events = Arc::new(FakeEvents::new());
    let spy = Arc::new(SpySensors { inner: FakeSensors::typical(16), power: power.clone(), seen: Mutex::new(Vec::new()), calls: AtomicUsize::new(0), panic_at: AtomicUsize::new(0) });
    let runner = BenchRunner::new(cfg, Backends { sensors: spy.clone(), events: events.clone(), spawner: Arc::new(cb_bench::spawn::StdSpawner), load: load.clone(), sink: Arc::new(CollectSink::new()) })
        .with_power(power.clone());
    Rig { runner, load, events, power, spy, dir }
}

impl Rig {
    fn run(&self, params: Value) -> RunProgress {
        let id = self.runner.run("probe", &params, Some("C11")).unwrap();
        self.finish(&id)
    }
    fn finish(&self, id: &str) -> RunProgress {
        let p = self.runner.wait(id, Duration::from_secs(20)).expect("run is known");
        assert_ne!(p.state, RunState::Running, "{p:?}");
        p
    }
    /// The one probe crumb log, as text.
    fn crumbs(&self) -> String {
        let d = self.runner.config().runs_dir("probe");
        let mut logs: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
        logs.sort();
        assert_eq!(logs.len(), 1, "{logs:?}");
        std::fs::read_to_string(&logs[0]).unwrap()
    }
}

const QUICK: fn() -> Value = || json!({"seconds_per_core": 8, "cores": [3, 9], "load": "low"});

// ---- spin and heavy ----

#[test]
fn the_default_probe_is_a_spin_and_never_touches_the_power_plan() {
    let r = rig(|_| {});
    let p = r.run(json!({"seconds_per_core": 8, "cores": [3]}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let res = p.result.unwrap();
    let probe: ProbeResult = serde_json::from_value(res.clone()).unwrap();
    assert_eq!((probe.load_kind.as_deref(), probe.kernel, probe.max_cpu_state_pct), (Some("spin"), None, None));
    assert_eq!(probe.load, "2 threads (both SMT siblings), spin, pinned");
    assert!(r.power.cap_writes().is_empty(), "{:?}", r.power.log());
    assert!(res.get("power_cap").is_none());
    assert!(!r.crumbs().contains("POWERCAP"));
}

#[test]
fn a_heavy_probe_runs_the_vector_kernel_and_says_which_code_ran() {
    let r = rig(|_| {});
    let p = r.run(json!({"seconds_per_core": 8, "cores": [3, 9], "load": "heavy"}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let res = p.result.unwrap();
    let probe: ProbeResult = serde_json::from_value(res.clone()).unwrap();
    assert_eq!(probe.load_kind.as_deref(), Some("heavy"));
    assert_eq!(probe.kernel.as_deref(), Some(cb_bench::load::heavy_kernel_name()));
    assert_eq!(probe.max_cpu_state_pct, None);
    assert!(probe.load.contains("heavy ("), "{}", probe.load);
    let specs = r.load.specs.lock().unwrap();
    assert_eq!(specs.len(), 2);
    assert!(specs.iter().all(|s| s.kernel == Kernel::Heavy && s.thread_count() == 2 && s.continuous()));
    assert!(r.power.cap_writes().is_empty(), "heavy does not change the power plan");
    assert!(res.get("power_cap").is_none());
}

// ---- low: the cap goes on after its crumb and comes off again ----

#[test]
fn a_low_probe_caps_the_plan_for_the_run_and_puts_it_back() {
    let r = rig(|_| {});
    r.power.set_cpu_pct(100);
    let p = r.run(QUICK());
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let res = p.result.unwrap();
    let probe: ProbeResult = serde_json::from_value(res.clone()).unwrap();
    assert_eq!((probe.load_kind.as_deref(), probe.max_cpu_state_pct, probe.kernel), (Some("low"), Some(50), None));
    assert_eq!(probe.load, "2 threads (both SMT siblings), spin, max processor state 50 %, pinned");
    assert_eq!(res["power_cap"], json!({"asked_pct": 50, "original_pct": 100, "effective_pct": 50, "restore": "restored"}));
    // the plan was capped for the whole run and is back
    assert_eq!(r.power.cap_writes(), vec![format!("cap set {FAKE_PLAN} 50"), format!("cap set {FAKE_PLAN} 100")]);
    assert_eq!(r.power.cpu_pct(), Some(100));
    let seen = r.spy.seen.lock().unwrap().clone();
    assert!(seen.len() > 10, "{seen:?}");
    assert_eq!(&seen[..2], &[Some(100), Some(100)], "the admission check and the run's first look come before the cap");
    assert!(seen[2..].iter().all(|p| *p == Some(50)), "every step of the run saw the cap: {seen:?}");
    // the load is the plain spin
    assert!(r.load.specs.lock().unwrap().iter().all(|s| s.kernel == Kernel::Spin));
    // the crumb log: the original value is written before the first step line, and the restore line is before DONE
    let text = r.crumbs();
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle:?} missing from\n{text}"));
    assert!(at("POWERCAP set") < at("core=9 phase=rest sec=1 "));
    assert!(text.contains(&format!("POWERCAP set plan={FAKE_PLAN} original_ac=100 applied_ac=50")));
    assert!(at("POWERCAP restored") < at(" DONE "));
    // nothing is pending after a clean run
    assert_eq!(cb_bench::power::pending_cap_in_log(&text), None);
}

#[test]
fn a_low_probe_with_another_cap_uses_it() {
    let r = rig(|_| {});
    let p = r.run(json!({"seconds_per_core": 8, "cores": [3], "load": "low", "low_cap_pct": 30}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let probe: ProbeResult = serde_json::from_value(p.result.unwrap()).unwrap();
    assert_eq!(probe.max_cpu_state_pct, Some(30));
    assert_eq!(r.power.cap_writes()[0], format!("cap set {FAKE_PLAN} 30"));
}

#[test]
fn a_plan_already_below_the_cap_is_not_touched_and_the_result_says_what_the_cores_really_ran_under() {
    let r = rig(|_| {});
    r.power.set_cpu_pct(40);
    let p = r.run(QUICK());
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let res = p.result.unwrap();
    let probe: ProbeResult = serde_json::from_value(res.clone()).unwrap();
    assert_eq!(probe.max_cpu_state_pct, Some(40));
    assert!(probe.load.contains("max processor state 40 %"), "{}", probe.load);
    assert!(r.power.cap_writes().is_empty());
    assert_eq!(r.power.cpu_pct(), Some(40));
    assert_eq!(res["power_cap"]["restore"], "unchanged");
}

#[test]
fn a_low_probe_is_refused_up_front_where_the_plan_cannot_be_read() {
    let r = rig(|_| {});
    r.power.no_cpu_control();
    let e = r.runner.run("probe", &QUICK(), Some("C11")).unwrap_err();
    assert!(matches!(e, BenchError::Invalid(_)), "{e:?}");
    assert!(e.to_string().contains("maximum processor state"), "{e}");
    assert!(r.runner.active_run().is_none());
    assert_eq!(r.load.starts(), 0);
    // the other loads do not care
    assert_eq!(r.run(json!({"seconds_per_core": 8, "cores": [3]})).state, RunState::Passed);
    // and a runner nobody gave a power control (NullPower) refuses it too
    let dir = tempfile::tempdir().unwrap();
    let bare = BenchRunner::new(
        BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2)),
        Backends { sensors: Arc::new(FakeSensors::typical(16)), events: Arc::new(FakeEvents::new()), spawner: Arc::new(cb_bench::spawn::StdSpawner), load: Arc::new(FakeLoad::new()), sink: Arc::new(CollectSink::new()) },
    );
    assert!(matches!(bare.run("probe", &QUICK(), None), Err(BenchError::Invalid(_))));
}

#[test]
fn a_cap_that_cannot_be_set_fails_the_run_before_any_load_starts() {
    let r = rig(|_| {});
    r.power.fail_cpu_writes("access denied");
    let p = r.run(QUICK());
    assert_eq!(p.state, RunState::Failed, "{p:?}");
    let res = p.result.unwrap();
    assert_eq!((res["outcome"].as_str(), res["reason"].as_str()), (Some("not_started"), Some("power_cap_failed")));
    assert!(res["message"].as_str().unwrap().contains("access denied"));
    assert_eq!(r.load.starts(), 0, "a probe labelled low must never run uncapped");
    assert_eq!(r.power.cpu_pct(), Some(100));
    assert!(res.get("secs_per_core").is_none());
}

// ---- low: every way out puts the plan back ----

fn assert_plan_is_back(r: &Rig) {
    assert_eq!(r.power.cpu_pct(), Some(100), "the plan must be back at 100 %: {:?}", r.power.log());
    assert_eq!(r.load.events().last().map(String::as_str), Some("stop"));
}

#[test]
fn stop_puts_the_plan_back() {
    let r = rig(|c| c.tick = Duration::from_millis(30));
    let id = r.runner.run("probe", &json!({"seconds_per_core": 60, "cores": [0], "load": "low"}), Some("C11")).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(r.power.cpu_pct(), Some(50), "capped while it runs");
    r.runner.stop(&id).unwrap();
    let p = r.finish(&id);
    assert_eq!(p.state, RunState::Stopped);
    assert_eq!(p.result.as_ref().unwrap()["power_cap"]["restore"], "restored");
    assert_plan_is_back(&r);
    assert_eq!(cb_bench::power::pending_cap_in_log(&r.crumbs()), None);
}

#[test]
fn a_whea_event_a_temperature_stop_and_a_failed_load_start_all_put_the_plan_back() {
    // WHEA during the run: the probe finishes failed and keeps its per-core numbers
    let r = rig(|_| {});
    r.events.push(whea_event(3, None));
    let p = r.run(QUICK());
    assert_eq!(p.state, RunState::Failed);
    assert!(p.result.as_ref().unwrap().get("secs_per_core").is_some());
    assert_plan_is_back(&r);

    // the 95 C limit
    let r = rig(|_| {});
    r.spy.inner.set("cpu.tctl", 96.0);
    let p = r.run(QUICK());
    assert_eq!(p.result.as_ref().unwrap()["reason"], "temp_stop");
    assert_plan_is_back(&r);

    // the load cannot be started (a thread cannot be pinned)
    let r = rig(|_| {});
    r.load.fail_starts("cannot pin");
    let p = r.run(QUICK());
    assert_eq!(p.result.as_ref().unwrap()["reason"], "load_failed");
    assert_eq!(r.power.cpu_pct(), Some(100));
}

#[test]
fn sensors_going_silent_puts_the_plan_back() {
    let r = rig(|c| {
        c.tick = Duration::from_millis(20);
        c.sensors_lost_after = Duration::from_millis(150);
    });
    let id = r.runner.run("probe", &json!({"seconds_per_core": 20, "cores": [3], "load": "low"}), Some("C11")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    r.spy.inner.set_silent(true);
    let p = r.finish(&id);
    assert_eq!(p.result.as_ref().unwrap()["reason"], "sensors_lost");
    assert_plan_is_back(&r);
}

#[test]
fn a_panic_in_the_run_puts_the_plan_back() {
    let r = rig(|_| {});
    r.spy.panic_at.store(12, Ordering::SeqCst); // well into the run: the cap is on by then
    let p = r.run(QUICK());
    assert_eq!(p.state, RunState::Failed, "{p:?}");
    assert_eq!(p.result.as_ref().unwrap()["reason"], "internal_panic");
    assert_eq!(r.power.cpu_pct(), Some(100), "unwinding drops the guard: {:?}", r.power.log());
    assert_eq!(r.power.cap_writes().len(), 2);
}

#[test]
fn a_value_the_user_changed_during_the_run_is_left_alone() {
    let r = rig(|c| c.tick = Duration::from_millis(30));
    let id = r.runner.run("probe", &json!({"seconds_per_core": 60, "cores": [0], "load": "low"}), Some("C11")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    r.power.set_cpu_pct(75);
    r.runner.stop(&id).unwrap();
    let p = r.finish(&id);
    assert!(p.result.as_ref().unwrap()["power_cap"]["restore"].as_str().unwrap().starts_with("left at 75 %"));
    assert_eq!(r.power.cpu_pct(), Some(75));
}

// ---- low: a restore that fails, a process that dies, and the next start ----

#[test]
fn a_cap_that_cannot_come_off_fails_the_run_loudly_and_the_next_start_puts_it_back() {
    let r = rig(|_| {});
    r.power.fail_cpu_writes_after(1); // the cap goes on, nothing after that is accepted
    let p = r.run(QUICK());
    assert_eq!(p.state, RunState::Failed, "{p:?}");
    let res = p.result.unwrap();
    assert_eq!(res["reason"], "power_cap_restore_failed");
    assert!(res["message"].as_str().unwrap().contains("limited"), "{res}");
    assert!(p.crumb.contains("still capped"), "{}", p.crumb);
    assert_eq!(r.power.cpu_pct(), Some(50), "the machine is left capped, and says so");
    let text = r.crumbs();
    assert!(text.contains("POWERCAP restore_failed"));
    assert!(cb_bench::power::pending_cap_in_log(&text).is_some(), "the crumb log still carries the pending cap");

    // the helper starts again on a machine whose plan still says 50 %
    let power2 = Arc::new(FakePower::new());
    power2.set_cpu_pct(50);
    let dir = r.dir;
    let again = rig_in(dir, power2.clone(), |_| {});
    let found = again.runner.recover_power_cap();
    assert_eq!(found.len(), 1);
    assert!(found[0].1.contains("back at 100 %"), "{}", found[0].1);
    assert_eq!(power2.cpu_pct(), Some(100));
    // the outcome is in the crumb log, so it is never acted on twice
    let text = again.crumbs();
    assert!(text.contains("POWERCAP recovered"));
    assert_eq!(cb_bench::power::pending_cap_in_log(&text), None);
    assert!(again.runner.recover_power_cap().is_empty());
    assert_eq!(power2.cap_writes().len(), 1);
}

#[test]
fn a_process_that_died_with_the_cap_on_is_recovered_through_the_interrupted_run() {
    let dir = tempfile::tempdir().unwrap();
    let power = Arc::new(FakePower::new());
    let r0 = rig_in(dir, power.clone(), |_| {});
    // what a dead process leaves: a journal entry still `running` and a crumb log with the cap line and a few steps after it
    let cfg = r0.runner.config().clone();
    let mut w = CrumbWriter::create(&cfg.runs_dir("probe"), "probe", "C11").unwrap();
    w.line("START test=probe profile=C11 cores=3,9 sensors=True").unwrap();
    w.line(&format!("POWERCAP set plan={FAKE_PLAN} original_ac=100 applied_ac=50")).unwrap();
    w.line("core=3 phase=load sec=7 vid=1.2 eff=2900 tctl=51 vdd=0.9").unwrap();
    let log_path = w.path().to_string_lossy().to_string();
    drop(w);
    let j = Journal::new(cfg.journal_dir());
    j.write(&JournalEntry {
        progress: RunProgress { run_id: "run-dead-1".into(), test: "probe".into(), state: RunState::Running, pct: 40.0, crumb: "core 3 load sec 7".into(), started: "2026-12-01T14:41:00+07:00".into(), ended: None, result: None },
        profile: Some("C11".into()),
        params: json!({"load": "low"}),
        log: Some(log_path),
        tool_pid: None,
    })
    .unwrap();
    // the plan is still capped when the helper starts again
    power.set_cpu_pct(50);
    let closed = r0.runner.recover_interrupted();
    assert_eq!(closed.len(), 1);
    let res = closed[0].result.as_ref().unwrap();
    assert_eq!(res["outcome"], "interrupted");
    assert!(res["power_cap"]["recovered"].as_str().unwrap().contains("back at 100 %"), "{res}");
    assert!(closed[0].crumb.contains("power plan: the maximum processor state is back at 100 %"), "{}", closed[0].crumb);
    assert_eq!(power.cpu_pct(), Some(100));
    // a second start finds nothing to do
    assert!(r0.runner.recover_interrupted().is_empty());
    assert_eq!(power.cap_writes().len(), 1);
}

#[test]
fn recovery_does_not_touch_a_plan_the_user_has_changed_since() {
    let dir = tempfile::tempdir().unwrap();
    let power = Arc::new(FakePower::new());
    let r0 = rig_in(dir, power.clone(), |_| {});
    let cfg = r0.runner.config().clone();
    let mut w = CrumbWriter::create(&cfg.runs_dir("probe"), "probe", "C11").unwrap();
    w.line(&format!("POWERCAP set plan={FAKE_PLAN} original_ac=100 applied_ac=50")).unwrap();
    drop(w);
    power.set_cpu_pct(85); // not the cap's value any more
    let found = r0.runner.recover_power_cap();
    assert_eq!(found.len(), 1);
    assert!(found[0].1.starts_with("left at 85 %"), "{}", found[0].1);
    assert_eq!(power.cpu_pct(), Some(85));
    assert!(power.cap_writes().is_empty());
}

#[test]
fn recovery_waits_while_a_run_is_active() {
    let dir = tempfile::tempdir().unwrap();
    let power = Arc::new(FakePower::new());
    let r = rig_in(dir, power.clone(), |c| c.tick = Duration::from_millis(30));
    let id = r.runner.run("probe", &json!({"seconds_per_core": 60, "cores": [0], "load": "low"}), Some("C11")).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(r.runner.recover_power_cap().is_empty(), "the active run's cap is its own");
    assert_eq!(power.cpu_pct(), Some(50));
    r.runner.stop(&id).unwrap();
    r.finish(&id);
    assert_eq!(power.cpu_pct(), Some(100));
}
