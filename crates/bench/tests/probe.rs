//! The core probe through `BenchRunner` with a fake load driver (no CPU load at all): phase layout on disk, the per-core means in
//! `RunProgress.result`, and the safety rules every built-in run keeps (stop, WHEA, sensors lost, sensors needed).

mod common;
use cb_bench::crumb::{CrumbLog, Outcome};
use cb_bench::fakes::{whea_event, CollectSink, FakeEvents, FakeLoad, NoSensors};
use cb_bench::load::Kernel;
use cb_bench::{Backends, BenchConfig, BenchError, BenchRunner, Sensors, Topology};
use cb_types::{err, ProbeResult, Reading, RunProgress, RunState, Snapshot};
use common::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Sensors that follow the load: the core the fake load driver is pinned to right now (16 cores, 2 threads each, so logical CPU / 2;
/// the probe pins both siblings, the first one names the core) shows busy-core numbers that depend on which core it is; every other core, and every core while nothing runs, shows idle numbers.
/// For the first four snapshots after a load starts the loaded core reports junk (1.0 everywhere), so a probe that counted the
/// settling seconds would visibly get a wrong mean. CCD0 reads 60 C, CCD1 70 C.
struct LoadAware {
    load: Arc<FakeLoad>,
    /// (loads started when last seen, snapshots since that load was first seen)
    seen: Mutex<(usize, u32)>,
}

impl LoadAware {
    fn new(load: Arc<FakeLoad>) -> Self {
        LoadAware { load, seen: Mutex::new((0, 0)) }
    }
}

fn rd(id: String, unit: &str, value: f64, core: Option<u32>) -> Reading {
    let mut r = Reading::new(id.clone(), id, "test", unit, value);
    r.core = core;
    r
}

impl Sensors for LoadAware {
    fn snapshot(&self) -> Option<Snapshot> {
        let loaded_cpu: Option<usize> = {
            let log = self.load.log.lock().unwrap();
            if log.last().is_some_and(|l| l.starts_with("start")) {
                self.load.specs.lock().unwrap().last().and_then(|s| s.cpus.as_ref()).and_then(|c| c.first().copied())
            } else {
                None
            }
        };
        let starts = self.load.starts();
        let since = {
            let mut g = self.seen.lock().unwrap();
            if g.0 != starts {
                *g = (starts, 0);
            } else {
                g.1 += 1;
            }
            g.1
        };
        let loaded_core = loaded_cpu.map(|c| (c / 2) as u32);
        let settled = since >= 4;
        let mut readings = Vec::new();
        for c in 0..16u32 {
            let busy = loaded_core == Some(c);
            let (eff, clock, usage, usage_min, vid, power) = match (busy, settled) {
                (true, true) => (5000.0 + 10.0 * c as f64, 5100.0 + c as f64, 99.5, 98.7, 1.0 + 0.01 * c as f64, 10.0 + 0.1 * c as f64),
                (true, false) => (1.0, 1.0, 1.0, 1.0, 1.0, 1.0),
                (false, _) => (400.0, 3000.0, 1.0, 0.5, 0.9, 0.5),
            };
            readings.push(rd(format!("cpu.core.{c}.eff_clock"), "MHz", eff, Some(c)));
            readings.push(rd(format!("cpu.core.{c}.clock"), "MHz", clock, Some(c)));
            readings.push(rd(format!("cpu.core.{c}.usage"), "%", usage, Some(c)));
            readings.push(rd(format!("cpu.core.{c}.usage_min"), "%", usage_min, Some(c)));
            readings.push(rd(format!("cpu.core.{c}.vid"), "V", vid, Some(c)));
            readings.push(rd(format!("cpu.core.{c}.power"), "W", power, Some(c)));
        }
        let tctl = match (loaded_core, settled) {
            (Some(c), true) => 65.0 + c as f64,
            (Some(_), false) => 1.0,
            (None, _) => 40.0,
        };
        readings.push(rd("cpu.tctl".into(), "C", tctl, None));
        readings.push(rd("cpu.ccd0.temp".into(), "C", 60.0, None));
        readings.push(rd("cpu.ccd1.temp".into(), "C", 70.0, None));
        readings.push(rd("cpu.vcore".into(), "V", if loaded_core.is_some() && settled { 1.2 } else { 0.9 }, None));
        Some(Snapshot { ts: cb_bench::util::now_ts(), readings })
    }
}

struct Rig {
    runner: BenchRunner,
    load: Arc<FakeLoad>,
    events: Arc<FakeEvents>,
    _dir: tempfile::TempDir,
}

fn rig(ccds: u32, tweak: impl FnOnce(&mut BenchConfig)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    cfg.tick = Duration::from_millis(2);
    cfg.events_poll = Duration::from_millis(20);
    cfg.progress_interval = Duration::from_millis(0);
    cfg.tool_paths = Default::default();
    cfg.set_ccds(ccds);
    tweak(&mut cfg);
    let load = Arc::new(FakeLoad::new());
    let events = Arc::new(FakeEvents::new());
    let runner = BenchRunner::new(
        cfg,
        Backends {
            sensors: Arc::new(LoadAware::new(load.clone())),
            events: events.clone(),
            spawner: Arc::new(cb_bench::spawn::StdSpawner),
            load: load.clone(),
            sink: Arc::new(CollectSink::new()),
        },
    );
    Rig { runner, load, events, _dir: dir }
}

impl Rig {
    fn run(&self, params: Value) -> RunProgress {
        let id = self.runner.run("probe", &params, Some("C9")).unwrap();
        let p = self.runner.wait(&id, Duration::from_secs(20)).expect("run is known");
        assert_ne!(p.state, RunState::Running, "{p:?}");
        p
    }
    fn log(&self) -> (std::path::PathBuf, CrumbLog) {
        let d = self.runner.config().runs_dir("probe");
        let mut logs: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
        logs.sort();
        assert_eq!(logs.len(), 1, "{logs:?}");
        (logs[0].clone(), CrumbLog::read(&logs[0]).unwrap())
    }
}

#[test]
fn a_probe_passes_and_reports_the_loaded_cores_own_numbers_after_the_settling_seconds() {
    let r = rig(2, |_| {});
    let p = r.run(json!({"seconds_per_core": 8, "cores": [3, 9]}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    assert_eq!(p.pct, 100.0);
    let res = p.result.clone().unwrap();
    assert_eq!((res["outcome"].as_str(), res["reason"].as_str()), (Some("finished"), Some("none")));
    assert_eq!(res["whea"], json!([]));
    assert_eq!(res["summary"], "2 core(s) probed, 8 s each, no WHEA");
    // the contract result, with the usual run keys beside it
    assert_eq!((res["secs_per_core"].as_u64(), res["load"].as_str(), res["profile"].as_str()), (Some(8), Some("2 threads (both SMT siblings), spin, pinned"), Some("C9")));
    let probe: ProbeResult = serde_json::from_value(res.clone()).expect("the result parses as a ProbeResult");
    assert_eq!(probe.cores.len(), 2);
    // core 3 (CCD0) and core 9 (CCD1), 8 s per core = 3 counted samples (steps 6, 7, 8): the junk of the settling steps is not in the mean
    let (c3, c9) = (&probe.cores[0], &probe.cores[1]);
    assert_eq!((c3.core, c3.samples), (3, 3));
    assert_eq!((c3.eff_mhz, c3.clock_mhz, c3.usage_pct, c3.vid_v, c3.power_w), (Some(5030.0), Some(5103.0), Some(99.5), Some(1.03), Some(10.3)));
    assert_eq!((c3.usage_min_pct, c9.usage_min_pct), (Some(98.7), Some(98.7)), "the less busy thread of the loaded core");
    assert_eq!((c3.tctl_c, c3.ccd_temp_c, c3.vcore_v), (Some(68.0), Some(60.0), Some(1.2)));
    assert_eq!((c9.core, c9.samples), (9, 3));
    assert_eq!((c9.eff_mhz, c9.clock_mhz, c9.vid_v, c9.power_w), (Some(5090.0), Some(5109.0), Some(1.09), Some(10.9)));
    assert_eq!((c9.tctl_c, c9.ccd_temp_c), (Some(74.0), Some(70.0)), "core 9 is on CCD1");
    // `cores` is the per-core objects, not the plain list the other tests put under that key
    assert!(res["cores"][0].is_object());
    // a pinned 100 % spin thread on EACH logical CPU of the core (core 3 -> CPUs 6 and 7, core 9 -> CPUs 18 and 19), never more than two
    let specs = r.load.specs.lock().unwrap();
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].cpus, Some(vec![6, 7]));
    assert_eq!(specs[1].cpus, Some(vec![18, 19]));
    assert!(specs.iter().all(|s| s.thread_count() == 2 && s.continuous() && s.kernel == Kernel::Spin));
    assert_eq!(r.load.events().last().unwrap(), "stop");
}

#[test]
fn the_crumb_log_shows_four_seconds_of_rest_then_the_load_for_each_core() {
    let r = rig(2, |_| {});
    let p = r.run(json!({"seconds_per_core": 9, "cores": [3, 9]}));
    assert_eq!(p.state, RunState::Passed);
    let (path, log) = r.log();
    assert!(path.file_name().unwrap().to_string_lossy().starts_with("probe-C9-"));
    let s = log.summary();
    assert_eq!(s.outcome, Outcome::Finished);
    assert_eq!(s.test, "probe");
    assert_eq!(s.cores, vec![3, 9]);
    assert_eq!(s.steps, 2 * (4 + 9), "every second of the plan is a step line, so a freeze names the core and the second");
    assert_eq!(log.unparsed, 0);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.lines().next().unwrap().ends_with(" START test=probe profile=C9 cores=3,9 sensors=True"), "{}", text.lines().next().unwrap());
    assert!(text.ends_with(" DONE all cores probed\r\n"));
    for needle in ["core=3 phase=rest sec=1 ", "core=3 phase=rest sec=4 ", "core=3 phase=load sec=1 ", "core=3 phase=load sec=9 ", "core=9 phase=rest sec=1 ", "core=9 phase=load sec=9 "] {
        assert!(text.contains(needle), "{needle:?} missing from\n{text}");
    }
    assert!(!text.contains("core=3 phase=rest sec=5"), "the rest is 4 s");
    // the rest comes before the load of the same core
    assert!(text.find("core=3 phase=rest sec=1 ").unwrap() < text.find("core=3 phase=load sec=1 ").unwrap());
}

#[test]
fn all_cores_default_run_lists_every_core_in_core_order_with_ten_samples_each() {
    let r = rig(2, |c| c.tick = Duration::from_millis(1));
    let p = r.run(json!({}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let res = p.result.unwrap();
    assert_eq!(res["secs_per_core"], 15);
    // the default order is deliberate (topology::default_core_order, from core-catch.ps1): CCD1 first, then CCD0, the same in every
    // probe so probes compare like for like; it is recorded as `core_order`
    let want: Vec<u32> = (8..16).chain(0..8).collect();
    assert_eq!(res["core_order"], json!(want));
    let probe: ProbeResult = serde_json::from_value(res).unwrap();
    assert_eq!(probe.cores.iter().map(|c| c.core).collect::<Vec<_>>(), (0..16).collect::<Vec<u32>>());
    assert!(probe.cores.iter().all(|c| c.samples == 10), "15 s per core, the last 10 s count");
    // the runs went in the default order (CCD1 first, as the catch test does): core 8 is CPUs 16 and 17
    assert_eq!(r.load.specs.lock().unwrap()[0].cpus, Some(vec![16, 17]));
    // each core got its own numbers
    assert_eq!(probe.cores[0].eff_mhz, Some(5000.0));
    assert_eq!(probe.cores[15].eff_mhz, Some(5150.0));
    assert_eq!(probe.cores[7].ccd_temp_c, Some(60.0));
    assert_eq!(probe.cores[8].ccd_temp_c, Some(70.0));
}

#[test]
fn without_a_ccd_count_the_ccd_temperature_is_left_out() {
    let r = rig(0, |_| {});
    let p = r.run(json!({"seconds_per_core": 8, "cores": [3]}));
    assert_eq!(p.state, RunState::Passed);
    let v = &p.result.unwrap()["cores"][0];
    assert!(v.get("ccd_temp_c").is_none(), "{v}");
    assert_eq!(v["tctl_c"], 68.0);
}

#[test]
fn a_sensor_the_machine_lacks_is_not_in_the_result_at_all() {
    // the harness's plain fake sensors have no per-core usage / vid / power and no CCD temperatures
    let h = harness_with(|c| {
        c.tick = Duration::from_millis(2);
        c.set_ccds(2);
    });
    let p = h.run_to_end("probe", json!({"seconds_per_core": 8, "cores": [2]}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let c = &p.result.unwrap()["cores"][0];
    assert_eq!((c["core"].as_u64(), c["samples"].as_u64()), (Some(2), Some(3)));
    assert_eq!((c["eff_mhz"].as_f64(), c["clock_mhz"].as_f64(), c["tctl_c"].as_f64(), c["vcore_v"].as_f64()), (Some(5444.6), Some(5450.0), Some(50.8), Some(1.102)));
    for absent in ["usage_pct", "usage_min_pct", "vid_v", "power_w", "ccd_temp_c"] {
        assert!(c.get(absent).is_none(), "{absent} should be left out: {c}");
    }
}

#[test]
fn a_thread_cap_of_one_refuses_the_probe_before_any_load_starts() {
    // the probe loads both SMT siblings of a core, so it needs two load threads
    let r = rig(2, |c| c.max_load_threads = 1);
    let e = r.runner.run("probe", &json!({"seconds_per_core": 8, "cores": [3]}), Some("C9")).unwrap_err();
    assert_eq!(e.to_rpc_error().data.unwrap()["limit"], "max_load_threads");
    assert!(r.runner.active_run().is_none());
    assert_eq!(r.load.starts(), 0);
}

#[test]
fn on_a_cpu_without_smt_the_probe_loads_one_thread_and_says_so() {
    // 16 cores, one logical CPU each: core 3 is CPU 3. The harness sensors are the plain fake ones; only the load shape and text matter.
    let h = harness_with(|c| {
        c.tick = Duration::from_millis(2);
        c.topology = Topology::uniform(16, 1);
        c.max_load_threads = 1;
    });
    let p = h.run_to_end("probe", json!({"seconds_per_core": 8, "cores": [3]}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    assert_eq!(p.result.unwrap()["load"], "1 thread, spin, pinned");
    let specs = h.load.specs.lock().unwrap();
    assert_eq!(specs[0].cpus, Some(vec![3]));
}

#[test]
fn whea_fails_a_probe_and_it_keeps_its_per_core_numbers() {
    // Found 2026-12-01: the 18:00 spin with a WHEA kept only the core order; the per-core lines had to be rebuilt from the log
    let r = rig(2, |_| {});
    r.events.push(whea_event(3, None));
    let p = r.run(json!({"seconds_per_core": 8, "cores": [3]}));
    assert_eq!(p.state, RunState::Failed);
    let res = p.result.unwrap();
    assert_eq!((res["outcome"].as_str(), res["reason"].as_str()), (Some("finished"), Some("whea")));
    assert_eq!(res["whea"][0]["core"], 3);
    assert_eq!(res["secs_per_core"], 8, "a failed probe still carries its numbers: {res}");
    assert_eq!(res["cores"][0]["core"], 3);
    assert!(res["cores"][0]["samples"].as_u64().unwrap() > 0);
    assert_eq!(res["core_order"], json!([3]), "the order the cores ran in");
}

#[test]
fn stop_ends_a_probe_promptly_and_stops_the_load() {
    let r = rig(2, |c| c.tick = Duration::from_millis(30));
    let id = r.runner.run("probe", &json!({"seconds_per_core": 60, "cores": [0]}), Some("C9")).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let t = std::time::Instant::now();
    r.runner.stop(&id).unwrap();
    let p = r.runner.wait(&id, Duration::from_secs(5)).unwrap();
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(p.state, RunState::Stopped);
    let res = p.result.unwrap();
    assert_eq!(res["outcome"], "stopped");
    // stopped part-way: the core it reached keeps its line
    assert_eq!(res["secs_per_core"], 60);
    assert_eq!(res["core_order"], json!([0]));
    assert_eq!(r.load.events().last().unwrap(), "stop");
    let (path, log) = r.log();
    assert_eq!(log.summary().outcome, Outcome::Stopped);
    assert!(!std::fs::read_to_string(path).unwrap().contains(" DONE "));
}

#[test]
fn a_probe_aborts_when_the_sensors_go_silent_and_stops_its_load() {
    let h = harness_with(|c| {
        c.tick = Duration::from_millis(20);
        c.sensors_lost_after = Duration::from_millis(150);
    });
    let id = h.runner.run("probe", &json!({"seconds_per_core": 20, "cores": [3]}), Some("C9")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    h.sensors.set_silent(true);
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Failed, "{p:?}");
    let res = p.result.unwrap();
    assert_eq!((res["outcome"].as_str(), res["reason"].as_str()), (Some("aborted"), Some("sensors_lost")));
    // cut short: the lines gathered so far are kept
    assert_eq!(res["cores"][0]["core"], 3);
    assert_eq!(h.load.events().last().unwrap(), "stop");
    let log = CrumbLog::read(&h.crumb_logs("probe")[0]).unwrap();
    assert_eq!(log.summary().outcome, Outcome::Aborted);
}

#[test]
fn the_temperature_limit_stops_a_probe_like_any_other_test() {
    let h = harness_with(|c| c.tick = Duration::from_millis(2));
    h.sensors.set("cpu.tctl", 96.0);
    let p = h.run_to_end("probe", json!({"seconds_per_core": 8, "cores": [0]}));
    assert_eq!(p.state, RunState::Failed);
    let res = p.result.unwrap();
    assert_eq!((res["outcome"].as_str(), res["reason"].as_str()), (Some("aborted"), Some("temp_stop")));
    assert_eq!(res["secs_per_core"], 8, "a probe cut short keeps what it gathered");
}

#[test]
fn a_probe_needs_sensor_readings_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    let runner = BenchRunner::new(
        cfg,
        Backends {
            sensors: Arc::new(NoSensors),
            events: Arc::new(FakeEvents::new()),
            spawner: Arc::new(cb_bench::spawn::StdSpawner),
            load: Arc::new(FakeLoad::new()),
            sink: Arc::new(cb_bench::fakes::NullSink),
        },
    );
    let e = runner.run("probe", &json!({}), None).unwrap_err();
    assert!(matches!(e, BenchError::SensorsDown(_)), "{e:?}");
    assert_eq!(e.code(), err::BRIDGE_DOWN);
    assert!(runner.active_run().is_none());
}

#[test]
fn bad_probe_params_are_refused_before_anything_starts() {
    let h = harness();
    for bad in [
        json!({"seconds_per_core": 7}),
        json!({"seconds_per_core": 61}),
        json!({"seconds_per_core": "15"}),
        json!({"cores": [16]}),
        json!({"cores": [2, 2]}),
        json!({"cores": []}),
        json!({"rounds": 2}),
        json!({"stop_on_whea": true}),
    ] {
        assert_eq!(h.runner.run("probe", &bad, None).unwrap_err().code(), -32602, "{bad}");
    }
    assert!(h.runner.active_run().is_none());
    assert_eq!(h.load.starts(), 0);
}

#[test]
fn the_probe_is_listed_with_its_params() {
    let h = harness();
    let t = h.runner.tests();
    let d = t.builtin.iter().find(|d| d.id == "probe").expect("probe is a built-in test");
    assert_eq!((d.name.as_str(), d.kind.as_str(), d.destructive), ("Core probe", "builtin", false));
    assert_eq!(d.params["seconds_per_core"], json!({"type": "int", "default": 15, "min": 8, "max": 60}));
    assert_eq!(d.params["cores"], json!({"type": "int_list", "default": "all"}));
}
