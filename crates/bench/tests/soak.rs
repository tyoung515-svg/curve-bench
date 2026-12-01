//! Overnight soaks through the executor and the runner: a fake load driver (no CPU load at all), fake sensors, events and power, and a
//! scripted tool that starts no process. A "night" here is under a second.
//!
//! What it proves: the cycle repeats until the clock says stop; the keep-awake request is held for the run and let go on EVERY way
//! out (finish, stop, abort, a panic); the idle gap's crumbs are thinned and name their cycle; the summary counts what the run saw;
//! `soak_heavy` loops an approved recipe, refuses an unapproved one, and does not call the last, clipped iteration a failure; and a
//! soak a freeze cut short is closed at the next start with its last crumb, the time and the unclean-shutdown event.

use cb_bench::builtin::{execute, Env, Finish};
use cb_bench::crumb::{CrumbLog, Entry, Outcome};
use cb_bench::fakes::*;
use cb_bench::journal::{Journal, JournalEntry};
use cb_bench::load::{LoadDriver, LoadSpec, LoadStats};
use cb_bench::plan::{build_plan_at, Plan};
use cb_bench::progress::Reporter;
use cb_bench::recipe::RecipeStore;
use cb_bench::util::StopFlag;
use cb_bench::{Backends, BenchConfig, BenchError, BenchRunner, Topology};
use cb_types::{Launch, Recipe, RunProgress, RunState, SoakSummary};
use chrono::TimeZone;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn now_fixed() -> chrono::DateTime<chrono::FixedOffset> {
    chrono::FixedOffset::east_opt(7 * 3600).unwrap().with_ymd_and_hms(2026, 12, 2, 22, 0, 0).unwrap()
}

/// A moment that is surely not before the run's start (events are counted from the run's second-resolution start time).
fn soon() -> String {
    (chrono::Local::now() + chrono::Duration::minutes(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn summary(f: &Finish) -> SoakSummary {
    serde_json::from_value(f.result["soak"].clone()).unwrap_or_else(|e| panic!("no soak summary ({e}) in {}", f.result))
}

fn read_log(f: &Finish) -> (String, CrumbLog) {
    let path = f.result["log"].as_str().unwrap().to_string();
    let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).to_string();
    let log = CrumbLog::parse(&text);
    (text, log)
}

// ---------------------------------------------------------------------------------------------------------------------
// Executor, directly

struct Rig {
    _dir: tempfile::TempDir,
    cfg: Arc<BenchConfig>,
    sensors: Arc<FakeSensors>,
    events: Arc<FakeEvents>,
    load: Arc<FakeLoad>,
    power: Arc<FakePower>,
    sink: Arc<CollectSink>,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    cfg.tick = Duration::ZERO; // no sleeping between steps (a 1 ms sleep is 15 ms on Windows): a step costs only its crumb write
    cfg.poll = Duration::from_millis(5);
    cfg.events_poll = Duration::from_millis(5);
    cfg.timeout_unit = Duration::from_millis(100);
    cfg.progress_interval = Duration::from_millis(0);
    cfg.soak_hour = Duration::from_millis(600);
    cfg.tool_paths = Default::default();
    Rig {
        _dir: dir,
        cfg: Arc::new(cfg),
        sensors: Arc::new(FakeSensors::typical(16)),
        events: Arc::new(FakeEvents::new()),
        load: Arc::new(FakeLoad::new()),
        power: Arc::new(FakePower::new()),
        sink: Arc::new(CollectSink::new()),
    }
}

impl Rig {
    fn env_with(&self, load: Arc<dyn LoadDriver>) -> Env {
        Env { cfg: self.cfg.clone(), sensors: self.sensors.clone(), events: self.events.clone(), load, power: self.power.clone() }
    }

    /// A light soak on core 0 with one catch round and a short idle gap, for `run_ms`.
    fn light(&self, run_ms: u64, idle_secs: u32) -> Plan {
        let mut p = build_plan_at("soak_light", &json!({"catch_rounds": 1, "cores": [0], "idle_min": 5}), &self.cfg, &now_fixed()).unwrap();
        p.phases.last_mut().unwrap().secs = idle_secs;
        p.soak.as_mut().unwrap().run_for = Duration::from_millis(run_ms);
        p
    }

    fn reporter(&self, test: &str) -> Arc<Reporter> {
        let journal = Arc::new(Journal::new(self.cfg.journal_dir()));
        Reporter::start(self.sink.clone(), journal, Duration::from_millis(0), "run-t", test, Some("C10"), json!({})).unwrap()
    }

    fn run(&self, plan: &Plan) -> Finish {
        self.run_stoppable(plan, &StopFlag::new())
    }

    fn run_stoppable(&self, plan: &Plan, stop: &StopFlag) -> Finish {
        execute(&self.env_with(self.load.clone()), &self.reporter(plan.test), stop, plan, "C10")
    }
}

#[test]
fn the_cycle_repeats_until_the_clock_says_stop_and_the_run_passes() {
    let r = rig();
    r.power.set_plan(30);
    r.power.set_idle_secs(Some(7 * 3600));
    let plan = r.light(900, 30);
    let f = r.run(&plan);
    assert_eq!(f.state, RunState::Passed, "{}", f.result);
    assert_eq!(f.pct, Some(100.0));
    assert_eq!((f.result["outcome"].as_str(), f.result["reason"].as_str()), (Some("finished"), Some("none")));
    let s = summary(&f);
    assert_eq!((s.kind.as_str(), s.outcome.as_str()), ("soak_light", "finished"));
    assert!(s.cycles >= 2, "a 900 ms night of 100 ms cycles repeats the cycle: {s:?}");
    assert!(s.cycles_complete >= 1 && s.cycles_complete <= s.cycles);
    assert_eq!(s.whea.total, 0);
    assert_eq!(s.unclean_shutdowns, 0);
    assert_eq!(f.result["summary"].as_str(), Some(s.text.as_str()));
    assert_eq!(f.crumb, s.text);
    // the crumb log: one START, markers per cycle, DONE at the end, and nothing lost
    let (text, log) = read_log(&f);
    let sm = log.summary();
    assert_eq!(sm.outcome, Outcome::Finished, "{text}");
    assert_eq!(sm.test, "soak_light");
    assert!(text.contains("PHASE cycle=1 catch start") && text.contains("PHASE cycle=1 idle start 5 min") && text.contains("PHASE cycle=1 done"), "{text}");
    assert!(text.contains("PHASE cycle=2 catch start"), "{text}");
    let start = log.lines.iter().find_map(|l| if let Entry::Start { extra, .. } = &l.entry { Some(extra.clone()) } else { None }).unwrap();
    assert_eq!(start["idle_min"], "5");
    assert!(start["hours"].parse::<f64>().is_ok());
    // every step of a soak names its cycle
    let steps: Vec<_> = log.lines.iter().filter_map(|l| if let Entry::Step(s) = &l.entry { Some(s.clone()) } else { None }).collect();
    assert!(steps.iter().all(|s| s.cycle.is_some()), "a step without a cycle");
    assert_eq!(steps.iter().filter_map(|s| s.cycle).min(), Some(1));
    assert!(f.result["last_step"]["cycle"].as_u64().unwrap() >= 2);
    // the load was stopped at the end
    assert_eq!(r.load.events().last().map(String::as_str), Some("stop"));
}

#[test]
fn the_idle_gap_names_its_cycle_and_writes_a_crumb_every_ten_seconds_not_every_second() {
    let r = rig();
    let plan = r.light(1500, 30); // the gap is 30 steps
    let f = r.run(&plan);
    let (text, log) = read_log(&f);
    // cycle 1's gap, whole: steps 1, 11 and 21 of 30, and the PowerShell soak's wording: "idle cycle=1"
    let idle1: Vec<u32> = log.lines.iter().filter_map(|l| if let Entry::Step(s) = &l.entry { Some(s.clone()) } else { None }).filter(|s| s.phase == "idle" && s.cycle == Some(1)).map(|s| s.sec).collect();
    assert_eq!(idle1, vec![1, 11, 21], "{text}");
    assert!(text.contains("phase=idle cycle=1 sec=11 tctl=50.75"), "{text}");
    // the catch part is written every second, with cycle and round and core
    assert!(text.contains("round=1 core=0 phase=full cycle=1 sec=1 "), "{text}");
    let full: usize = log.lines.iter().filter(|l| matches!(&l.entry, Entry::Step(s) if s.phase == "full" && s.cycle == Some(1))).count();
    assert_eq!(full, 8);
}

#[test]
fn the_idle_heartbeat_carries_the_ccd_and_dimm_temperatures_and_only_the_heartbeat_does() {
    let r = rig();
    r.sensors.set("cpu.ccd1.temp", 61.0);
    r.sensors.set("cpu.ccd0.temp", 66.24);
    r.sensors.set("mem.dimm.B2.temp", 40.0);
    r.sensors.set("mem.dimm.A2.temp", 41.5);
    let f = r.run(&r.light(1500, 30));
    let (text, log) = read_log(&f);
    // the idle heartbeat: Tctl and Vcore as before, then the CCDs in order, then the DIMM slots in order
    let beat = text.lines().find(|l| l.contains("phase=idle cycle=1 sec=11 ")).unwrap_or_else(|| panic!("{text}"));
    assert!(beat.contains(" tctl=50.75 ") && beat.ends_with(" ccd0=66.24 ccd1=61 dimm.A2=41.5 dimm.B2=40"), "{beat}");
    // the per-second load lines keep what they had
    let load_line = text.lines().find(|l| l.contains("round=1 core=0 phase=full cycle=1 sec=1 ")).unwrap_or_else(|| panic!("{text}"));
    assert!(!load_line.contains("ccd") && !load_line.contains("dimm"), "{load_line}");
    // the digest of the log has the peaks
    let d = log.soak_digest();
    assert_eq!(d.ccd_peaks, BTreeMap::from([("0".to_string(), 66.24), ("1".to_string(), 61.0)]));
    assert_eq!(d.dimm_peaks, BTreeMap::from([("A2".to_string(), 41.5), ("B2".to_string(), 40.0)]));
    // a machine without CCD or DIMM sensors writes the heartbeat as before
    let r = rig();
    for id in ["cpu.ccd0.temp", "cpu.ccd1.temp", "mem.dimm.A2.temp", "mem.dimm.B2.temp"] {
        r.sensors.remove(id);
    }
    let f = r.run(&r.light(1500, 30));
    let (text, log) = read_log(&f);
    assert!(!text.contains("ccd") && !text.contains("dimm."), "{text}");
    assert!(text.contains("phase=idle cycle=1 sec=11 tctl=50.75"), "{text}");
    let d = log.soak_digest();
    assert!(d.ccd_peaks.is_empty() && d.dimm_peaks.is_empty());
    // a sensor that is not a number is not written as one
    let r = rig();
    r.sensors.set("cpu.ccd0.temp", f64::NAN);
    r.sensors.set("cpu.ccd1.temp", 55.5);
    let f = r.run(&r.light(1500, 30));
    let (text, _) = read_log(&f);
    assert!(text.contains(" ccd1=55.5") && !text.contains("ccd0="), "{text}");
}

#[test]
fn a_crumb_is_on_disk_before_the_load_of_its_phase_starts_also_in_a_soak() {
    // the discipline of every built-in test: the line is written first. ProbeLoad reads the log when `start` is called.
    struct SeeLog {
        inner: FakeLoad,
        dir: std::path::PathBuf,
        seen: Mutex<Vec<String>>,
    }
    impl LoadDriver for SeeLog {
        fn start(&self, spec: &LoadSpec) -> io::Result<()> {
            let newest = std::fs::read_dir(&self.dir).ok().and_then(|rd| rd.flatten().map(|e| e.path()).max());
            let last = newest.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| t.lines().last().map(String::from)).unwrap_or_default();
            self.seen.lock().unwrap().push(last);
            self.inner.start(spec)
        }
        fn stats(&self) -> LoadStats {
            self.inner.stats()
        }
        fn stop(&self) -> LoadStats {
            self.inner.stop()
        }
    }
    let r = rig();
    let probe = Arc::new(SeeLog { inner: FakeLoad::new(), dir: r.cfg.runs_dir("soak_light"), seen: Mutex::default() });
    let plan = r.light(250, 30);
    let f = execute(&r.env_with(probe.clone()), &r.reporter("soak_light"), &StopFlag::new(), &plan, "C10");
    assert_eq!(f.state, RunState::Passed);
    let seen = probe.seen.lock().unwrap().clone();
    assert!(seen.len() >= 4, "{seen:?}");
    // the first cycle starts a load for full, burst and tick (the rest has none)
    for (i, l) in seen.iter().take(3).enumerate() {
        assert!(l.contains("phase=") && l.contains("sec=1") && l.contains("cycle=1"), "load start #{i} saw {l:?}");
    }
}

#[test]
fn keep_awake_is_held_for_the_whole_run_and_let_go_at_the_end() {
    let r = rig();
    struct Held(FakeLoad, Arc<FakePower>, Mutex<Vec<bool>>);
    impl LoadDriver for Held {
        fn start(&self, spec: &LoadSpec) -> io::Result<()> {
            self.2.lock().unwrap().push(self.1.held());
            self.0.start(spec)
        }
        fn stats(&self) -> LoadStats {
            self.0.stats()
        }
        fn stop(&self) -> LoadStats {
            self.0.stop()
        }
    }
    let probe = Arc::new(Held(FakeLoad::new(), r.power.clone(), Mutex::default()));
    let f = execute(&r.env_with(probe.clone()), &r.reporter("soak_light"), &StopFlag::new(), &r.light(200, 30), "C10");
    assert_eq!(f.state, RunState::Passed);
    assert!(!probe.2.lock().unwrap().is_empty() && probe.2.lock().unwrap().iter().all(|h| *h), "the request is held whenever load runs");
    let log = r.power.log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].starts_with("acquire: Curve Bench overnight soak (soak_light)"), "{log:?}");
    assert_eq!(log[1], "release");
    assert!(!r.power.held());
    assert_eq!(summary(&f).keep_awake, "held");
    // other tests never touch power
    let r2 = rig();
    let p = build_plan_at("catch", &json!({"rounds": 1, "cores": [0]}), &r2.cfg, &now_fixed()).unwrap();
    let f2 = r2.run(&p);
    assert_eq!(f2.state, RunState::Passed);
    assert!(r2.power.log().is_empty(), "a catch run does not ask for keep-awake");
    assert!(f2.result.get("soak").is_none());
}

#[test]
fn keep_awake_is_let_go_on_stop_abort_and_even_a_panic() {
    // stop
    let r = rig();
    let stop = StopFlag::new();
    let s2 = stop.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        s2.request();
    });
    let f = r.run_stoppable(&r.light(10_000, 30), &stop);
    t.join().unwrap();
    assert_eq!(f.state, RunState::Stopped, "{}", f.result);
    assert_eq!(f.result["outcome"], "stopped");
    let s = summary(&f);
    assert_eq!(s.outcome, "stopped");
    assert!(s.text.starts_with("stopped after "), "{}", s.text);
    assert!(f.pct.unwrap() < 100.0);
    assert_eq!((r.power.acquired(), r.power.released()), (1, 1));
    let (text, log) = read_log(&f);
    assert_eq!(log.summary().outcome, Outcome::Stopped, "{text}");
    // abort at the temperature limit
    let r = rig();
    r.sensors.set("cpu.tctl", 96.0);
    let f = r.run(&r.light(10_000, 30));
    assert_eq!((f.state, f.result["reason"].as_str()), (RunState::Failed, Some("temp_stop")));
    assert_eq!(summary(&f).outcome, "aborted");
    assert_eq!((r.power.acquired(), r.power.released()), (1, 1));
    // sensors that go quiet
    let r = rig();
    r.sensors.set_silent(true);
    let mut cfg = (*r.cfg).clone();
    cfg.sensors_lost_after = Duration::from_millis(30);
    let env = Env { cfg: Arc::new(cfg), sensors: r.sensors.clone(), events: r.events.clone(), load: r.load.clone(), power: r.power.clone() };
    let f = execute(&env, &r.reporter("soak_light"), &StopFlag::new(), &r.light(10_000, 30), "C10");
    assert_eq!(f.result["reason"], "sensors_lost");
    assert_eq!((r.power.acquired(), r.power.released()), (1, 1));
    // a panic in the middle of the run
    struct Boom;
    impl LoadDriver for Boom {
        fn start(&self, _: &LoadSpec) -> io::Result<()> {
            panic!("load driver blew up")
        }
        fn stats(&self) -> LoadStats {
            LoadStats::default()
        }
        fn stop(&self) -> LoadStats {
            LoadStats::default()
        }
    }
    let r = rig();
    let plan = r.light(10_000, 30);
    let env = r.env_with(Arc::new(Boom));
    let rep = r.reporter("soak_light");
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(&env, &rep, &StopFlag::new(), &plan, "C10")));
    assert!(res.is_err(), "the panic went through");
    assert_eq!((r.power.acquired(), r.power.released()), (1, 1), "the guard let go while unwinding: {:?}", r.power.log());
}

#[test]
fn a_run_goes_on_without_keep_awake_and_says_so() {
    let r = rig();
    r.power.fail_with("PowerCreateRequest failed (error 5)");
    let f = r.run(&r.light(150, 30));
    assert_eq!(f.state, RunState::Passed);
    let s = summary(&f);
    assert_eq!(s.keep_awake, "not_held: PowerCreateRequest failed (error 5)");
    let (text, _) = read_log(&f);
    assert!(text.contains("NOTE keep-awake: not_held: PowerCreateRequest failed (error 5)"), "{text}");
    assert_eq!(r.power.released(), 0);
}

#[test]
fn the_summary_counts_whea_per_core_unclean_shutdowns_and_peak_temperatures() {
    let r = rig();
    for (id, core) in [("w3a", 3), ("w3b", 3), ("w5", 5)] {
        let mut e = whea_event(core, Some(soon()));
        e.id = id.into();
        r.events.push(e);
    }
    r.events.push(unclean_shutdown_event(soon()));
    r.sensors.set("cpu.tctl", 72.46);
    r.sensors.set("cpu.ccd0.temp", 66.24);
    r.sensors.set("cpu.ccd1.temp", 61.0);
    r.sensors.set("mem.dimm.A2.temp", 41.5);
    r.sensors.set("mem.dimm.B2.temp", 40.0);
    let f = r.run(&r.light(250, 30));
    // WHEA fails the run (as in every test), the soak still ran to its time
    assert_eq!((f.state, f.result["reason"].as_str(), f.result["outcome"].as_str()), (RunState::Failed, Some("whea"), Some("finished")));
    let s = summary(&f);
    assert_eq!(s.whea.total, 3);
    assert_eq!(s.whea.by_core, BTreeMap::from([("3".to_string(), 2), ("5".to_string(), 1)]));
    assert_eq!(s.unclean_shutdowns, 1);
    assert_eq!(s.tctl_peak_c, Some(72.5));
    assert_eq!(s.ccd_peak_c, BTreeMap::from([("0".to_string(), 66.2), ("1".to_string(), 61.0)]));
    assert_eq!(s.dimm_peak_c, BTreeMap::from([("A2".to_string(), 41.5), ("B2".to_string(), 40.0)]));
    assert!(s.text.contains("3 WHEA events (core 3 x2, core 5)") && s.text.contains("1 unclean shutdown") && s.text.contains("peak Tctl 72.5 C"), "{}", s.text);
    // the log carries the three WHEA lines (the digest reads them after a freeze)
    let (text, log) = read_log(&f);
    let whea_lines = log.lines.iter().filter(|l| matches!(&l.entry, Entry::Note { text } if text.starts_with("WHEA "))).count();
    assert_eq!(whea_lines, 3, "{text}");
    assert_eq!(log.soak_digest().whea_by_core.get(&3), Some(&2));
    // a machine without DIMM or CCD sensors leaves those out
    let r = rig();
    let f = r.run(&r.light(120, 30));
    let s = summary(&f);
    assert!(s.ccd_peak_c.is_empty() && s.dimm_peak_c.is_empty());
    assert_eq!(s.tctl_peak_c, Some(50.8));
    assert!(f.result["soak"].get("dimm_peak_c").is_some(), "the key is there, empty");
}

#[test]
fn stop_on_whea_ends_a_soak_at_the_first_event() {
    let r = rig();
    r.events.push(whea_event(7, Some(soon())));
    let mut plan = r.light(10_000, 30);
    plan.stop_on_whea = true;
    let f = r.run(&plan);
    assert_eq!((f.state, f.result["reason"].as_str()), (RunState::Failed, Some("whea")));
    assert_eq!(summary(&f).whea.by_core.get("7"), Some(&1));
    assert_eq!(r.power.released(), 1);
}

#[test]
fn the_power_note_is_in_the_summary_only_when_the_pc_would_sleep() {
    let r = rig();
    r.power.set_plan(30);
    r.power.set_idle_secs(Some(6 * 3600));
    let s = summary(&r.run(&r.light(120, 30)));
    let p = s.power.unwrap();
    assert!(p.may_sleep);
    assert_eq!(p.note.as_deref(), Some("the PC may go to sleep right after this run"));
    assert_eq!((p.plan.as_deref(), p.ac_sleep_min, p.idle_source.as_deref()), (Some("Balanced"), Some(30), Some("last_input")));
    // someone was at the keyboard a minute ago
    let r = rig();
    r.power.set_plan(30);
    r.power.set_idle_secs(Some(60));
    let p = summary(&r.run(&r.light(120, 30))).power.unwrap();
    assert!(!p.may_sleep && p.note.is_none());
    // no plan readable: no claim
    let r = rig();
    assert!(summary(&r.run(&r.light(120, 30))).power.is_none());
}

#[test]
fn progress_carries_cycle_phase_elapsed_and_remaining_and_never_reaches_100_before_the_end() {
    let r = rig();
    let plan = r.light(500, 30);
    let ends_at = plan.soak.as_ref().unwrap().ends_at.clone();
    let f = r.run(&plan);
    assert_eq!(f.state, RunState::Passed);
    let all: Vec<RunProgress> = r.sink.all();
    let running: Vec<&RunProgress> = all.iter().filter(|p| p.state == RunState::Running).collect();
    assert!(running.len() > 20, "{} reports", running.len());
    let lives: Vec<&Value> = running.iter().filter_map(|p| p.result.as_ref()).filter_map(|v| v.get("live")).collect();
    assert!(lives.len() > 20, "while it runs, the result is {{live}}");
    for l in &lives {
        assert_eq!(l["kind"], "soak_light");
        assert_eq!(l["ends_at"].as_str(), Some(ends_at.as_str()));
        assert!(l["cycle"].as_u64().unwrap() >= 1);
        assert!(["catch", "idle"].contains(&l["phase"].as_str().unwrap()), "{l}");
        assert!(l["detail"].as_str().unwrap().contains("sec"), "{l}");
        assert!(l["elapsed_s"].is_u64() && l["remaining_s"].is_u64() && l["cycles_done"].is_u64() && l["whea"].is_u64());
    }
    assert!(lives.iter().any(|l| l["phase"] == "catch") && lives.iter().any(|l| l["phase"] == "idle"));
    let pcts: Vec<f64> = running.iter().map(|p| p.pct).collect();
    assert!(pcts.windows(2).all(|w| w[1] >= w[0]), "pct never goes backwards");
    assert!(pcts.iter().all(|p| *p < 100.0), "100 is for the end");
    assert!(*pcts.last().unwrap() > 50.0, "the share of the clock that has passed");
    // crumb text names the cycle
    assert!(running.iter().any(|p| p.crumb.starts_with("cycle 1 round 1 core 0 full sec ")), "{:?}", running.iter().map(|p| &p.crumb).take(3).collect::<Vec<_>>());
    assert!(running.iter().any(|p| p.crumb.starts_with("cycle 1 idle sec ")));
}

// ---------------------------------------------------------------------------------------------------------------------
// Through the runner

struct RunnerRig {
    _dir: tempfile::TempDir,
    runner: BenchRunner,
    power: Arc<FakePower>,
    events: Arc<FakeEvents>,
    sensors: Arc<FakeSensors>,
    spawner: Arc<ScriptedSpawner>,
    sink: Arc<CollectSink>,
    tool_dir: std::path::PathBuf,
}

fn runner_rig(runs: Vec<ScriptedRun>, tweak: impl FnOnce(&mut BenchConfig)) -> RunnerRig {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    cfg.tick = Duration::ZERO; // no sleeping between steps (a 1 ms sleep is 15 ms on Windows): a step costs only its crumb write
    cfg.poll = Duration::from_millis(5);
    cfg.events_poll = Duration::from_millis(5);
    cfg.timeout_unit = Duration::from_millis(100);
    cfg.progress_interval = Duration::from_millis(0);
    cfg.soak_hour = Duration::from_millis(600);
    cfg.tool_paths = Default::default();
    tweak(&mut cfg);
    let power = Arc::new(FakePower::new());
    let events = Arc::new(FakeEvents::new());
    let sensors = Arc::new(FakeSensors::typical(16));
    let sink = Arc::new(CollectSink::new());
    let spawner = Arc::new(ScriptedSpawner::new(runs));
    let runner = BenchRunner::new(
        cfg,
        Backends { sensors: sensors.clone(), events: events.clone(), spawner: spawner.clone(), load: Arc::new(FakeLoad::new()), sink: sink.clone() },
    )
    .with_power(power.clone());
    let tool_dir = dir.path().join("tool");
    std::fs::create_dir_all(tool_dir.join("logs")).unwrap();
    RunnerRig { _dir: dir, runner, power, events, sensors, spawner, sink, tool_dir }
}

impl RunnerRig {
    fn recipe(&self, id: &str) -> Recipe {
        Recipe {
            id: id.into(),
            tool: "Scripted CoreCycler".into(),
            launch: Launch { exe: "scripted".into(), args: vec![], cwd: self.tool_dir.to_string_lossy().to_string(), env: BTreeMap::new() },
            done: json!({"log_glob": "logs/*.log", "pattern": "CoreCycler finished!"}),
            fail: json!({"patterns": ["ERROR", "FATAL"], "whea": true, "unclean_shutdown": true}),
            result: json!({"pattern": null}),
            timeout_min: 5, // 500 ms with this rig's time unit
            approved_by: None,
            approved_at: None,
        }
    }
    fn approve(&self, id: &str) -> Recipe {
        self.runner.recipe_save(self.recipe(id), "user").unwrap()
    }
    fn finish(&self, id: &str) -> RunProgress {
        let p = self.runner.wait(id, Duration::from_secs(15)).expect("run is known");
        assert_ne!(p.state, RunState::Running, "run did not finish in time: {p:?}");
        p
    }
    fn crumb_text(&self, test: &str) -> String {
        let d = self.runner.config().runs_dir(test);
        let mut logs: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
        logs.sort();
        assert_eq!(logs.len(), 1, "{logs:?}");
        String::from_utf8_lossy(&std::fs::read(&logs[0]).unwrap()).to_string()
    }
}

fn summary_of(p: &RunProgress) -> SoakSummary {
    serde_json::from_value(p.result.as_ref().unwrap()["soak"].clone()).unwrap_or_else(|e| panic!("no summary ({e}): {:?}", p.result))
}

#[test]
fn a_soak_through_the_runner_keeps_the_journal_live_and_ends_with_the_summary() {
    let h = runner_rig(vec![], |_| {});
    h.power.set_plan(30);
    h.power.set_idle_secs(Some(7 * 3600));
    // 1 "hour" is 600 ms; one idle-transition round on core 0 is 106 steps, the gap 5 min = 300 steps
    let id = h.runner.run("soak_idle", &json!({"hours": 2, "rounds": 1, "cores": [0], "idle_min": 5}), Some("C10")).unwrap();
    // while it runs: the live status says cycle / phase / time, and the journal has the log path for a freeze
    let t = std::time::Instant::now();
    let live = loop {
        if let Some(l) = h.runner.status(&id).and_then(|p| p.result).and_then(|r| r.get("live").cloned()) {
            break l;
        }
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(live["kind"], "soak_idle");
    assert!(live["remaining_s"].as_u64().unwrap() <= 2, "{live}"); // 1.2 s of night
    let j = Journal::new(h.runner.config().journal_dir()).read(&id).unwrap();
    assert_eq!(j.progress.state, RunState::Running);
    assert!(j.log.as_deref().is_some_and(|l| l.contains("soak_idle")));
    assert_eq!(j.params["rounds"], 1);
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Passed, "{:?}", p.result);
    // the final report replaces the live result with the summary
    assert!(p.result.as_ref().unwrap().get("live").is_none() && p.result.as_ref().unwrap().get("soak").is_some());
    let s = summary_of(&p);
    assert_eq!((s.kind.as_str(), s.outcome.as_str()), ("soak_idle", "finished"));
    assert!(s.cycles >= 1);
    assert!(s.power.as_ref().unwrap().may_sleep);
    assert_eq!((h.power.acquired(), h.power.released()), (1, 1));
    let text = h.crumb_text("soak_idle");
    assert!(text.contains("PHASE cycle=1 idle-transition start"), "{text}");
    assert!(text.contains("round=1 core=0 phase=b10 cycle=1 sec=1 "), "{text}");
    // the slot is free and the next run can start
    assert!(h.runner.active_run().is_none());
}

#[test]
fn a_soak_needs_sensors_and_a_valid_time() {
    let h = runner_rig(vec![], |_| {});
    h.sensors.set_silent(true);
    for test in ["soak_light", "soak_idle"] {
        assert!(matches!(h.runner.run(test, &json!({}), None), Err(BenchError::SensorsDown(_))), "{test}");
    }
    h.approve("r");
    assert!(matches!(h.runner.run("soak_heavy", &json!({"recipe": "r"}), None), Err(BenchError::SensorsDown(_))));
    h.sensors.set_silent(false);
    assert!(matches!(h.runner.run("soak_light", &json!({"until": "99:00"}), None), Err(BenchError::Invalid(_))));
    assert!(matches!(h.runner.run("soak_light", &json!({"hours": 17}), None), Err(BenchError::Invalid(_))));
    assert!(h.runner.active_run().is_none(), "nothing started");
    assert_eq!(h.power.acquired(), 0);
}

// ---- soak_heavy ----

fn finish_after(ms: u64) -> ScriptedRun {
    ScriptedRun { after: Duration::from_millis(ms), end: ScriptEnd::Finish }
}

#[test]
fn a_heavy_soak_runs_the_approved_recipe_again_and_again_until_the_time_is_up() {
    let h = runner_rig(vec![finish_after(60)], |_| {});
    h.approve("cc-screen");
    h.power.set_plan(0);
    let id = h.runner.run("soak_heavy", &json!({"recipe": "cc-screen", "hours": 1}), Some("C10")).unwrap(); // 600 ms of night
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Passed, "{:?}", p.result);
    let r = p.result.as_ref().unwrap();
    assert_eq!((r["outcome"].as_str(), r["recipe"].as_str(), r["test"].as_str()), (Some("finished"), Some("cc-screen"), Some("soak_heavy")));
    let s = summary_of(&p);
    assert_eq!((s.kind.as_str(), s.outcome.as_str()), ("soak_heavy", "finished"));
    assert!(s.cycles >= 3, "60 ms iterations in 600 ms: {s:?}");
    assert_eq!(h.spawner.launches() as u32, s.cycles, "one launch per iteration");
    assert!(s.cycles_complete >= 2);
    assert_eq!(s.iterations.len() as u32, s.cycles);
    assert!(s.iterations.iter().all(|i| i.outcome == "passed" || i.outcome == "cut_at_end"), "{:?}", s.iterations);
    assert!(s.iterations.iter().filter(|i| i.outcome == "passed").count() as u32 == s.cycles_complete);
    assert_eq!(s.iterations[0].n, 1);
    assert_eq!(s.power.as_ref().unwrap().ac_sleep_min, Some(0));
    assert!(!s.power.as_ref().unwrap().may_sleep, "a plan that never sleeps");
    assert_eq!((h.power.acquired(), h.power.released()), (1, 1));
    let text = h.crumb_text("soak_heavy");
    assert!(text.contains("START test=soak_heavy profile=C10"), "{text}");
    assert!(text.contains("PHASE cycle=1 heavy start recipe=cc-screen timeout_min=5"), "{text}");
    assert!(text.contains("PHASE cycle=1 heavy end passed") && text.contains("PHASE cycle=2 heavy start"), "{text}");
    assert!(text.contains("phase=heavy cycle=1 sec="), "{text}");
    let log = CrumbLog::parse(&text);
    assert_eq!(log.summary().outcome, Outcome::Finished, "{text}");
    assert!(log.soak_digest().max_cycle >= 3);
    // progress was live while it ran: cycle, phase "heavy", the tool's last line
    let lives: Vec<Value> = h.sink.all().iter().filter(|p| p.state == RunState::Running).filter_map(|p| p.result.as_ref()?.get("live").cloned()).collect();
    assert!(!lives.is_empty() && lives.iter().all(|l| l["phase"] == "heavy" && l["kind"] == "soak_heavy"), "{lives:?}");
}

#[test]
fn a_heavy_soak_refuses_an_unapproved_unknown_or_unnamed_recipe() {
    let h = runner_rig(vec![finish_after(10)], |_| {});
    // a recipe file that nobody approved
    RecipeStore::new(h.runner.config().recipes_dir()).install_pending(h.recipe("pending")).unwrap();
    match h.runner.run("soak_heavy", &json!({"recipe": "pending"}), None) {
        Err(BenchError::LimitRefused { limit, .. }) => assert_eq!(limit, "recipe_approval"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(h.runner.run("soak_heavy", &json!({"recipe": "nope"}), None), Err(BenchError::NotFound(_))));
    assert!(matches!(h.runner.run("soak_heavy", &json!({}), None), Err(BenchError::Invalid(_))));
    assert!(matches!(h.runner.run("soak_heavy", &json!({"recipe": "../x"}), None), Err(BenchError::NotFound(_))));
    // an approved recipe whose file was edited afterwards
    h.approve("edited");
    let path = h.runner.config().recipes_dir().join("edited.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["launch"]["exe"] = json!("evil.exe");
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    match h.runner.run("soak_heavy", &json!({"recipe": "edited"}), None) {
        Err(BenchError::LimitRefused { limit, .. }) => assert_eq!(limit, "recipe_hash"),
        other => panic!("{other:?}"),
    }
    // the object benchd hands over is checked against the runner's record too
    let unapproved = h.recipe("handed");
    assert!(matches!(h.runner.run_soak_heavy(unapproved, &json!({"recipe": "handed"}), None), Err(BenchError::LimitRefused { limit: "recipe_approval", .. })));
    let ok = h.approve("named");
    assert!(matches!(h.runner.run_soak_heavy(ok, &json!({"recipe": "other"}), None), Err(BenchError::Invalid(_))), "the params must name the recipe handed over");
    assert_eq!(h.spawner.launches(), 0, "nothing was launched");
    assert_eq!(h.power.acquired(), 0);
    assert!(h.runner.active_run().is_none());
}

#[test]
fn a_failed_iteration_ends_the_soak_and_is_not_hidden() {
    let h = runner_rig(vec![finish_after(30), ScriptedRun { after: Duration::from_millis(30), end: ScriptEnd::Error("ERROR: There has been an error while running YCRUNCHER! Core 3".into()) }], |_| {});
    h.approve("cc");
    let id = h.runner.run("soak_heavy", &json!({"recipe": "cc", "hours": 1}), None).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Failed, "{:?}", p.result);
    let r = p.result.as_ref().unwrap();
    assert_eq!((r["outcome"].as_str(), r["reason"].as_str()), (Some("aborted"), Some("fail_pattern")));
    assert!(r["detail"].as_str().unwrap().contains("YCRUNCHER"), "{r}");
    assert!(r["iteration_result"]["matched_line"].is_string() || r["iteration_result"]["reason"] == "fail_pattern");
    let s = summary_of(&p);
    assert_eq!(s.outcome, "aborted");
    let outcomes: Vec<&str> = s.iterations.iter().map(|i| i.outcome.as_str()).collect();
    assert_eq!(outcomes, vec!["passed", "failed"]);
    assert_eq!(s.iterations[1].reason.as_deref(), Some("fail_pattern"));
    assert_eq!(h.spawner.launches(), 2, "no third launch after a failure");
    assert!(h.spawner.killed.load(std::sync::atomic::Ordering::SeqCst) >= 1, "the tool was killed");
    assert_eq!((h.power.acquired(), h.power.released()), (1, 1));
    let text = h.crumb_text("soak_heavy");
    assert!(text.contains("PHASE cycle=2 heavy end failed reason=fail_pattern") && text.contains("ABORT fail_pattern: ERROR"), "{text}");
    assert_eq!(CrumbLog::parse(&text).summary().outcome, Outcome::Aborted);
}

#[test]
fn the_last_iteration_is_clipped_to_the_end_and_that_is_not_a_failure() {
    // a tool that never finishes; recipe timeout 5 "minutes" (500 ms) but the night is 300 ms
    let h = runner_rig(vec![ScriptedRun { after: Duration::from_millis(60_000), end: ScriptEnd::Hang }], |c| c.soak_hour = Duration::from_millis(300));
    h.approve("cc");
    let id = h.runner.run("soak_heavy", &json!({"recipe": "cc", "hours": 1}), None).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Passed, "{:?}", p.result);
    let s = summary_of(&p);
    assert_eq!(s.outcome, "finished");
    assert_eq!(s.iterations.len(), 1);
    assert_eq!(s.iterations[0].outcome, "cut_at_end");
    assert!(s.iterations[0].seconds < 0.5, "{:?}", s.iterations);
    assert_eq!(s.cycles_complete, 0);
    assert!(h.spawner.killed.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    let text = h.crumb_text("soak_heavy");
    assert!(text.contains("PHASE cycle=1 heavy start recipe=cc timeout_min=3"), "clamped to the 3 'minutes' left: {text}");
    assert!(text.contains("PHASE cycle=1 heavy end cut_at_end"), "{text}");
}

#[test]
fn stop_ends_a_heavy_soak_and_kills_the_tool() {
    let h = runner_rig(vec![ScriptedRun { after: Duration::from_millis(60_000), end: ScriptEnd::Hang }], |c| c.soak_hour = Duration::from_secs(30));
    h.approve("cc");
    let id = h.runner.run("soak_heavy", &json!({"recipe": "cc", "hours": 1}), None).unwrap();
    let t = std::time::Instant::now();
    while h.spawner.launches() == 0 {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(60));
    h.runner.stop(&id).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Stopped, "{:?}", p.result);
    assert_eq!(p.result.as_ref().unwrap()["outcome"], "stopped");
    assert_eq!(summary_of(&p).outcome, "stopped");
    assert!(h.spawner.killed.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    assert_eq!((h.power.acquired(), h.power.released()), (1, 1));
    assert!(p.pct < 100.0);
}

#[test]
fn a_recipe_changed_during_the_night_ends_the_soak_before_the_next_launch() {
    let h = runner_rig(vec![finish_after(120)], |c| c.soak_hour = Duration::from_secs(30));
    h.approve("cc");
    let id = h.runner.run("soak_heavy", &json!({"recipe": "cc", "hours": 1}), None).unwrap();
    let t = std::time::Instant::now();
    while h.spawner.launches() == 0 {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    // someone re-approves different content while the first iteration runs
    let mut other = h.recipe("cc");
    other.launch.args.push("--different".into());
    h.runner.recipe_save(other, "user").unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Failed, "{:?}", p.result);
    let r = p.result.as_ref().unwrap();
    assert_eq!(r["reason"], "recipe_not_approved");
    assert!(r["detail"].as_str().unwrap().contains("changed since it was approved"), "{r}");
    assert_eq!(h.spawner.launches(), 1, "the second launch never happened");
    assert_eq!(summary_of(&p).iterations.len(), 1);
}

#[test]
fn stop_on_whea_ends_a_heavy_soak_when_the_recipe_does_not_watch_for_it() {
    let h = runner_rig(vec![ScriptedRun { after: Duration::from_millis(60_000), end: ScriptEnd::Hang }], |c| c.soak_hour = Duration::from_secs(30));
    let mut r = h.recipe("quiet");
    r.fail = json!({"patterns": [], "whea": false, "unclean_shutdown": false});
    r.done = json!({});
    h.runner.recipe_save(r, "user").unwrap();
    let id = h.runner.run("soak_heavy", &json!({"recipe": "quiet", "hours": 1, "stop_on_whea": true}), None).unwrap();
    let t = std::time::Instant::now();
    while h.spawner.launches() == 0 {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    h.events.push(whea_event(9, None));
    let p = h.finish(&id);
    assert_eq!((p.state, p.result.as_ref().unwrap()["reason"].as_str()), (RunState::Failed, Some("whea")));
    let s = summary_of(&p);
    assert_eq!(s.whea.by_core.get("9"), Some(&1));
    assert_eq!(s.outcome, "aborted");
}

// ---------------------------------------------------------------------------------------------------------------------
// Crash attribution

/// A crumb log a soak left behind, written the way the executor writes it, from `t0` on: one line per `step_secs`.
fn plant(h: &RunnerRig, test: &str, run_id: &str, started: &str, lines: &[(i64, &str)]) -> std::path::PathBuf {
    let cfg = h.runner.config();
    let dir = cfg.runs_dir(test);
    std::fs::create_dir_all(&dir).unwrap();
    let t0 = chrono::DateTime::parse_from_rfc3339(started).unwrap();
    let mut text = String::new();
    for (off, l) in lines {
        let t = t0 + chrono::Duration::seconds(*off);
        text += &format!("{} {l}\r\n", t.format("%H:%M:%S%.3f"));
    }
    let log = dir.join(format!("{test}-C10-{run_id}.log"));
    std::fs::write(&log, text).unwrap();
    let progress = RunProgress { run_id: run_id.into(), test: test.into(), state: RunState::Running, pct: 40.0, crumb: "cycle 3 idle sec 21".into(), started: started.into(), ended: None, result: Some(json!({"live": {"cycle": 3}})) };
    Journal::new(cfg.journal_dir()).write(&JournalEntry { progress, profile: Some("C10".into()), params: json!({"hours": 6}), log: Some(log.to_string_lossy().to_string()), tool_pid: None }).unwrap();
    log
}

const FROZEN_IN_IDLE: [(i64, &str); 11] = [
    (0, "START test=soak_light profile=C10 cores=8,9 rounds=1 sensors=True hours=6.00 idle_min=40"),
    (1, "PHASE cycle=1 catch start"),
    (2, "round=1 core=8 phase=full cycle=1 sec=1 tctl=61.5"),
    (40, "WHEA Corrected machine check (WHEA 47) core=8 bank=0 status=0x1"),
    (60, "PHASE cycle=1 idle start 40 min"),
    (61, "phase=idle cycle=1 sec=1 tctl=44.1"),
    (2460, "PHASE cycle=1 done"),
    (2461, "PHASE cycle=2 catch start"),
    (2462, "round=1 core=9 phase=burst cycle=2 sec=4 tctl=70.25"),
    (2500, "PHASE cycle=2 idle start 40 min"),
    (9000, "phase=idle cycle=3 sec=21 tctl=40"),
];

/// The same night, from a build whose heartbeat carried the CCD and DIMM temperatures.
const FROZEN_WITH_TEMPS: [(i64, &str); 8] = [
    (0, "START test=soak_light profile=C10 cores=8,9 rounds=1 sensors=True hours=6.00 idle_min=40"),
    (1, "PHASE cycle=1 catch start"),
    (2, "round=1 core=8 phase=full cycle=1 sec=1 vid=1.2 eff=5400 tctl=71.5 vdd=1.1"),
    (60, "PHASE cycle=1 idle start 40 min"),
    (61, "phase=idle cycle=1 sec=1 tctl=44.1 vdd=0.9 ccd0=41.5 ccd1=39 dimm.A2=36.5 dimm.B2=37"),
    (71, "phase=idle cycle=1 sec=11 tctl=46.3 vdd=0.9 ccd0=48.2 ccd1=45.8 dimm.A2=38.5 dimm.B2=36"),
    (2460, "phase=idle cycle=1 sec=2400 tctl=40 vdd=0.9 ccd0=39.5 ccd1=38 dimm.A2=36 dimm.B2=36"),
    (9000, "phase=idle cycle=3 sec=21 tctl=40 vdd=0.9 ccd0=40 ccd1=3"), // torn by the freeze: the last value is cut, never invented
];

#[test]
fn a_frozen_soaks_summary_has_the_ccd_and_dimm_peaks_from_its_heartbeats() {
    let h = runner_rig(vec![], |_| {});
    plant(&h, "soak_light", "run-temps", "2026-12-02T03:07:11+07:00", &FROZEN_WITH_TEMPS);
    h.events.push(unclean_shutdown_event("2026-12-02T05:50:00+07:00".into()));
    let p = h.runner.recover_interrupted().pop().unwrap();
    let s = summary_of(&p);
    assert!(s.interrupted);
    assert_eq!(s.tctl_peak_c, Some(71.5));
    assert_eq!(s.ccd_peak_c, BTreeMap::from([("0".to_string(), 48.2), ("1".to_string(), 45.8)]), "the highest value a heartbeat saw");
    assert_eq!(s.dimm_peak_c, BTreeMap::from([("A2".to_string(), 38.5), ("B2".to_string(), 37.0)]));
    // the ledger-facing result carries them under the same keys as a finished soak's summary
    let wire = &p.result.as_ref().unwrap()["soak"];
    assert_eq!(wire["ccd_peak_c"]["0"], 48.2);
    assert_eq!(wire["dimm_peak_c"]["B2"], 37.0);
    // a log from before the heartbeat had them still closes, with the maps empty (as before)
    let h = runner_rig(vec![], |_| {});
    plant(&h, "soak_light", "run-old", "2026-12-02T03:07:11+07:00", &FROZEN_IN_IDLE);
    let s = summary_of(&h.runner.recover_interrupted().pop().unwrap());
    assert!(s.ccd_peak_c.is_empty() && s.dimm_peak_c.is_empty());
    assert_eq!(s.tctl_peak_c, Some(70.3));
}

#[test]
fn a_heavy_soaks_heartbeat_carries_the_temperatures_too() {
    let h = runner_rig(vec![finish_after(60)], |_| {});
    h.sensors.set("cpu.ccd0.temp", 77.5);
    h.sensors.set("mem.dimm.A2.temp", 44.0);
    h.approve("cc-screen");
    h.power.set_plan(0);
    let id = h.runner.run("soak_heavy", &json!({"recipe": "cc-screen", "hours": 1}), Some("C10")).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Passed, "{:?}", p.result);
    let text = h.crumb_text("soak_heavy");
    let beat = text.lines().find(|l| l.contains("phase=heavy cycle=1 sec=")).unwrap_or_else(|| panic!("{text}"));
    assert!(beat.contains(" ccd0=77.5") && beat.ends_with(" dimm.A2=44"), "{beat}");
    // and the summary of the finished run has them as before (from the live readings)
    let s = summary_of(&p);
    assert_eq!(s.ccd_peak_c.get("0"), Some(&77.5));
    assert_eq!(CrumbLog::parse(&text).soak_digest().ccd_peaks.get("0"), Some(&77.5));
}

#[test]
fn a_soak_that_froze_in_the_idle_gap_is_closed_with_its_last_crumb_the_time_and_the_unclean_shutdown() {
    let h = runner_rig(vec![], |_| {});
    let started = "2026-12-02T03:07:11+07:00";
    plant(&h, "soak_light", "run-frozen", started, &FROZEN_IN_IDLE);
    // Kernel-Power 41 is logged at the next boot, after the last crumb
    h.events.push(unclean_shutdown_event("2026-12-02T05:50:00+07:00".into()));
    let closed = h.runner.recover_interrupted();
    assert_eq!(closed.len(), 1);
    let p = &closed[0];
    assert_eq!((p.run_id.as_str(), p.state), ("run-frozen", RunState::Failed));
    assert!(p.crumb.starts_with("interrupted at cycle 3 idle sec 21: "), "{}", p.crumb);
    let r = p.result.as_ref().unwrap();
    assert_eq!((r["outcome"].as_str(), r["reason"].as_str()), (Some("interrupted"), Some("unclean_shutdown")));
    assert_eq!(r["last_step"], json!({"round": null, "core": null, "phase": "idle", "sec": 21, "cycle": 3}));
    // the time the machine stopped writing: the run's start + the log's span (3:07:11 + 9000 s = 05:37:11)
    assert_eq!(r["last_crumb_at"], "2026-12-02T05:37:11+07:00");
    assert_eq!(r["unclean_shutdown_at"], "2026-12-02T05:50:00+07:00");
    assert_eq!(r["unclean_shutdown"]["kind"], "unclean_shutdown");
    let s = summary_of(p);
    assert!(s.interrupted);
    assert_eq!((s.kind.as_str(), s.outcome.as_str(), s.cycles, s.cycles_complete, s.unclean_shutdowns), ("soak_light", "interrupted", 3, 1, 1));
    assert_eq!(s.whea.by_core.get("8"), Some(&1));
    assert_eq!((s.planned_hours, s.ran_hours, s.tctl_peak_c), (6.0, 2.5, Some(70.3)));
    assert!(s.text.starts_with("cut short after about 2.5 of 6.0 h, 3 cycles, 1 WHEA event (core 8), 1 unclean shutdown"), "{}", s.text);
    // once only; the journal now says failed
    assert!(h.runner.recover_interrupted().is_empty());
    assert_eq!(h.runner.status("run-frozen").unwrap().state, RunState::Failed);
}

#[test]
fn an_unclean_shutdown_from_before_the_soak_is_not_blamed_and_the_right_one_is_picked() {
    let h = runner_rig(vec![], |_| {});
    let started = "2026-12-02T03:07:11+07:00";
    plant(&h, "soak_idle", "run-a", started, &FROZEN_IN_IDLE);
    // last night's freeze is not this run's
    h.events.push(unclean_shutdown_event("2026-12-01T23:00:00+07:00".into()));
    let r = h.runner.recover_interrupted().pop().unwrap().result.unwrap();
    assert_eq!((r["reason"].as_str(), r["unclean_shutdown_at"].is_null()), (Some("interrupted"), true));
    assert_eq!(r["soak"]["unclean_shutdowns"], 0);
    assert_eq!(r["soak"]["interrupted"], true);
    // two after the start: the one at or after the last crumb is the freeze's (the earlier one is a different reboot)
    let h = runner_rig(vec![], |_| {});
    plant(&h, "soak_light", "run-b", started, &FROZEN_IN_IDLE);
    h.events.push(unclean_shutdown_event("2026-12-02T04:00:00+07:00".into()));
    h.events.push(unclean_shutdown_event("2026-12-02T06:05:00+07:00".into()));
    let r = h.runner.recover_interrupted().pop().unwrap().result.unwrap();
    assert_eq!(r["unclean_shutdown_at"], "2026-12-02T06:05:00+07:00");
    assert_eq!(r["soak"]["unclean_shutdowns"], 2, "both are in the summary's count");
}

#[test]
fn the_time_of_the_last_crumb_survives_midnight() {
    let h = runner_rig(vec![], |_| {});
    let started = "2026-12-01T23:50:00+07:00";
    let lines = [
        (0, "START test=soak_light profile=C10 cores=8 rounds=1 sensors=True hours=4.00 idle_min=40"),
        (1, "PHASE cycle=1 catch start"),
        (60, "round=1 core=8 phase=burst cycle=1 sec=2 tctl=55"),
        (1800, "phase=idle cycle=1 sec=31 tctl=41"),
    ];
    plant(&h, "soak_light", "run-mid", started, &lines);
    h.events.push(unclean_shutdown_event("2026-12-02T00:41:00+07:00".into()));
    let r = h.runner.recover_interrupted().pop().unwrap().result.unwrap();
    assert_eq!(r["last_crumb_at"], "2026-12-02T00:20:00+07:00");
    assert_eq!(r["reason"], "unclean_shutdown");
    assert_eq!(r["soak"]["ran_hours"], 0.5);
}

#[test]
fn a_heavy_soak_that_froze_is_attributed_to_its_iteration() {
    let h = runner_rig(vec![], |_| {});
    let started = "2026-12-02T03:00:00+07:00";
    let lines = [
        (0, "START test=soak_heavy profile=C10 sensors=True hours=6.00 recipe=cc"),
        (1, "PHASE cycle=1 heavy start recipe=cc timeout_min=40"),
        (100, "phase=heavy cycle=1 sec=99 tctl=80.5 vdd=1.2"),
        (101, "TOOL Core 7 iteration 3"),
        (1500, "PHASE cycle=1 heavy end passed"),
        (1500, "PHASE cycle=1 done"),
        (1501, "PHASE cycle=2 heavy start recipe=cc timeout_min=40"),
        (1900, "phase=heavy cycle=2 sec=399 tctl=88.25 vdd=1.1"),
    ];
    plant(&h, "soak_heavy", "run-heavy", started, &lines);
    h.events.push(unclean_shutdown_event("2026-12-02T03:45:00+07:00".into()));
    let p = h.runner.recover_interrupted().pop().unwrap();
    assert_eq!(p.crumb.split(':').next().unwrap(), "interrupted at cycle 2 heavy sec 399");
    let s = summary_of(&p);
    assert_eq!((s.kind.as_str(), s.cycles, s.cycles_complete, s.tctl_peak_c), ("soak_heavy", 2, 1, Some(88.3)));
    assert_eq!(p.result.as_ref().unwrap()["last_crumb_at"], "2026-12-02T03:31:40+07:00");
}

#[test]
fn a_catch_run_cut_short_still_reads_as_before_with_no_soak_in_it() {
    let h = runner_rig(vec![], |_| {});
    let started = "2026-12-02T03:00:00+07:00";
    plant(&h, "catch", "run-c", started, &[(0, "START profile=C10 cores=8 rounds=1 sensors=True"), (5, "round=1 core=8 phase=burst sec=5")]);
    let p = h.runner.recover_interrupted().pop().unwrap();
    assert_eq!(p.crumb, "interrupted at round 1 core 8 burst sec 5");
    let r = p.result.unwrap();
    assert!(r.get("soak").is_none());
    assert_eq!(r["last_step"], json!({"round": 1, "core": 8, "phase": "burst", "sec": 5}));
    let _ = Path::new(".");
}
