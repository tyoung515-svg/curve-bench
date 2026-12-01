//! Built-in tests through `BenchRunner` with a fake load driver (no CPU load at all): crumb discipline, stop,
//! WHEA, temperature stop, compute mismatch, vmap data.

mod common;
use cb_bench::crumb::{CrumbLog, Entry, Outcome};
use cb_bench::fakes::{whea_event, NoSensors};
use cb_bench::load::{LoadDriver, LoadSpec, LoadStats};
use cb_bench::{Backends, BenchConfig, BenchError, BenchRunner, Topology};
use cb_types::{err, RunState};
use common::*;
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn read_log(h: &Harness, test: &str) -> (PathBuf, CrumbLog) {
    let logs = h.crumb_logs(test);
    assert_eq!(logs.len(), 1, "one crumb log per run: {logs:?}");
    (logs[0].clone(), CrumbLog::read(&logs[0]).unwrap())
}

/// Load driver that records, at the moment `start` is called, the last line already on disk in the crumb log.
struct ProbeLoad {
    dir: PathBuf,
    seen: Mutex<Vec<String>>,
    inner: cb_bench::fakes::FakeLoad,
}
impl LoadDriver for ProbeLoad {
    fn start(&self, spec: &LoadSpec) -> io::Result<()> {
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let t = e.metadata().and_then(|m| m.modified()).unwrap();
                if newest.as_ref().map(|(n, _)| t >= *n).unwrap_or(true) {
                    newest = Some((t, e.path()));
                }
            }
        }
        let last = newest.and_then(|(_, p)| std::fs::read_to_string(p).ok()).and_then(|t| t.lines().last().map(|s| s.to_string())).unwrap_or_default();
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

#[test]
fn a_catch_run_writes_the_old_log_format_and_passes() {
    let h = harness();
    let p = h.run_to_end("catch", json!({"rounds": 2, "cores": [3, 5]}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    assert_eq!(p.pct, 100.0);
    let (path, log) = read_log(&h, "catch");
    assert!(path.file_name().unwrap().to_string_lossy().starts_with("catch-C9-"));
    let s = log.summary();
    assert_eq!(s.outcome, Outcome::Finished);
    assert_eq!(s.profile.as_deref(), Some("C9"));
    assert_eq!(s.rounds_planned, Some(2));
    assert_eq!(s.rounds_complete, 2);
    assert_eq!(s.cores, vec![3, 5]);
    assert_eq!(s.steps, 2 * 2 * 38);
    assert_eq!(log.unparsed, 0);
    // byte-level format: START line as the PowerShell tool wrote it, CRLF, a DONE line with its leading space
    let text = std::fs::read_to_string(&path).unwrap();
    let first = text.lines().next().unwrap();
    assert!(first.ends_with(" START profile=C9 cores=3,5 rounds=2 sensors=True"), "{first}");
    assert!(text.ends_with(" DONE all rounds finished, no freeze\r\n"), "{:?}", &text[text.len() - 60..]);
    assert!(text.contains("round=1 core=3 phase=full sec=1 vid=0.975 eff=5444.6 tctl=50.75 vdd=1.1021\r\n"));
    assert!(text.contains(" round=2 complete\r\n"));
    // result summary
    let r = p.result.unwrap();
    assert_eq!(r["outcome"], "finished");
    assert_eq!(r["reason"], "none");
    assert_eq!(r["whea"], json!([]));
    assert_eq!(r["rounds"], 2);
    assert!(r["summary"].as_str().unwrap().contains("no WHEA"));
    // load: 3 loaded phases per core pass, pinned to the first thread of cores 3 and 5 (logical CPUs 6 and 10), never more than one thread
    let specs = h.load.specs.lock().unwrap();
    assert_eq!(specs.len(), 2 * 2 * 3);
    assert!(specs.iter().all(|s| s.thread_count() == 1));
    assert_eq!(specs[0].cpus, Some(vec![6]));
    assert_eq!(specs[3].cpus, Some(vec![10]));
    let ev = h.load.events();
    assert_eq!(ev.last().unwrap(), "stop", "load is stopped at the end");
}

#[test]
fn the_crumb_is_on_disk_before_the_load_of_that_step_starts() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    cfg.tick = Duration::from_millis(2);
    cfg.events_poll = Duration::from_millis(50);
    let probe = Arc::new(ProbeLoad { dir: cfg.runs_dir("catch"), seen: Mutex::new(vec![]), inner: Default::default() });
    let runner = BenchRunner::new(
        cfg,
        Backends {
            sensors: Arc::new(cb_bench::fakes::FakeSensors::typical(16)),
            events: Arc::new(cb_bench::fakes::FakeEvents::new()),
            spawner: Arc::new(cb_bench::spawn::StdSpawner),
            load: probe.clone(),
            sink: Arc::new(cb_bench::fakes::NullSink),
        },
    );
    let id = runner.run("catch", &json!({"rounds": 1, "cores": [9]}), Some("T")).unwrap();
    let p = runner.wait(&id, Duration::from_secs(10)).unwrap();
    assert_eq!(p.state, RunState::Passed);
    let seen = probe.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    for (line, phase) in seen.iter().zip(["full", "burst", "tick"]) {
        assert!(line.ends_with(&format!("round=1 core=9 phase={phase} sec=1 vid=0.975 eff=5444.6 tctl=50.75 vdd=1.1021")), "load of phase {phase} started when the last crumb was: {line}");
    }
}

#[test]
fn stop_ends_a_catch_run_promptly_and_stops_the_load() {
    let h = harness_with(|c| c.tick = Duration::from_millis(50));
    let id = h.runner.run("catch", &json!({"rounds": 48}), Some("C9")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let t = std::time::Instant::now();
    h.runner.stop(&id).unwrap();
    let p = h.finish(&id);
    assert!(t.elapsed() < Duration::from_secs(2), "stop took {:?}", t.elapsed());
    assert_eq!(p.state, RunState::Stopped);
    assert!(p.pct < 5.0);
    let r = p.result.unwrap();
    assert_eq!(r["outcome"], "stopped");
    let (_, log) = read_log(&h, "catch");
    let s = log.summary();
    assert_eq!(s.outcome, Outcome::Stopped);
    assert!(!std::fs::read_to_string(&h.crumb_logs("catch")[0]).unwrap().contains(" DONE "), "a stopped log must not look finished");
    assert!(r["last_step"]["phase"].is_string());
    assert_eq!(h.load.events().last().unwrap(), "stop");
}

#[test]
fn whea_during_a_catch_run_fails_it_and_names_the_core_but_does_not_cut_it_short_by_default() {
    let h = harness_with(|c| c.tick = Duration::from_millis(10));
    let id = h.runner.run("catch", &json!({"rounds": 1, "cores": [1]}), Some("C9")).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    h.events.push(whea_event(1, None));
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Failed);
    let r = p.result.unwrap();
    assert_eq!(r["outcome"], "finished", "ran to the end");
    assert_eq!(r["reason"], "whea");
    assert_eq!(r["whea"][0]["core"], 1);
    assert!(r["summary"].as_str().unwrap().contains("1 WHEA event(s) on core(s) 1"), "{}", r["summary"]);
    let text = std::fs::read_to_string(&h.crumb_logs("catch")[0]).unwrap();
    assert!(text.contains(" WHEA Corrected machine check (WHEA 47) core 1 core=1 bank=0 status=0x9C204000000D0175"));
    assert!(text.contains(" DONE "));
}

#[test]
fn stop_on_whea_aborts_at_the_first_event() {
    let h = harness_with(|c| c.tick = Duration::from_millis(10));
    h.events.push(whea_event(1, None));
    let p = h.run_to_end("catch", json!({"rounds": 4, "stop_on_whea": true}));
    assert_eq!(p.state, RunState::Failed);
    let r = p.result.unwrap();
    assert_eq!((r["outcome"].as_str(), r["reason"].as_str()), (Some("aborted"), Some("whea")));
    let s = read_log(&h, "catch").1.summary();
    assert_eq!(s.outcome, Outcome::Aborted);
    assert!(s.steps < 5);
}

#[test]
fn temperature_limit_stops_a_test() {
    let h = harness();
    h.sensors.set("cpu.tctl", 96.5);
    let p = h.run_to_end("catch", json!({"rounds": 1, "cores": [0]}));
    assert_eq!(p.state, RunState::Failed);
    let r = p.result.unwrap();
    assert_eq!((r["outcome"].as_str(), r["reason"].as_str()), (Some("aborted"), Some("temp_stop")));
    assert_eq!(r["temp_c"], 96.5);
    let log = read_log(&h, "catch").1;
    assert_eq!(log.summary().outcome, Outcome::Aborted);
    // with the limit disabled the same readings pass
    let h = harness_with(|c| c.tctl_stop_c = None);
    h.sensors.set("cpu.tctl", 96.5);
    assert_eq!(h.run_to_end("catch", json!({"rounds": 1, "cores": [0]})).state, RunState::Passed);
}

#[test]
fn screen_mismatch_aborts_and_names_the_core() {
    let h = harness();
    h.load.set_mismatches(1);
    let p = h.run_to_end("screen", json!({"cores": [4, 5]}));
    assert_eq!(p.state, RunState::Failed);
    let r = p.result.unwrap();
    assert_eq!(r["reason"], "compute_mismatch");
    assert_eq!(r["core"], 4);
    let text = std::fs::read_to_string(&h.crumb_logs("screen")[0]).unwrap();
    assert!(text.contains(" START test=screen profile=C9 cores=4,5 rounds=1 sensors=True"));
    assert!(text.contains("ABORT compute_mismatch"));
}

#[test]
fn a_clean_screen_and_idle_run_pass() {
    let h = harness_with(|c| c.tick = Duration::from_millis(1));
    let p = h.run_to_end("screen", json!({"cores": [2], "seconds_per_core": 5}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let specs = h.load.specs.lock().unwrap().clone();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].kernel, cb_bench::load::Kernel::Check);
    drop(specs);
    // the idle test uses the four burst shapes then a rest
    let h = harness_with(|c| c.tick = Duration::from_millis(1));
    let p = h.run_to_end("idle", json!({"cores": [7]}));
    assert_eq!(p.state, RunState::Passed);
    let shapes: Vec<(u32, u32)> = h.load.specs.lock().unwrap().iter().map(|s| (s.on_ms, s.period_ms)).collect();
    assert_eq!(shapes, vec![(10, 250), (50, 500), (200, 1000), (1000, 3000)]);
}

#[test]
fn a_load_that_cannot_start_aborts_the_run() {
    let h = harness();
    h.load.fail_starts("could not pin thread to CPU 16");
    let p = h.run_to_end("catch", json!({"rounds": 1, "cores": [8]}));
    assert_eq!(p.state, RunState::Failed);
    let r = p.result.unwrap();
    assert_eq!(r["reason"], "load_failed");
    assert!(r["message"].as_str().unwrap().contains("could not pin"));
    assert_eq!(read_log(&h, "catch").1.summary().outcome, Outcome::Aborted);
}

#[test]
fn vmap_records_a_csv_and_an_analysis() {
    let h = harness_with(|c| c.tick = Duration::from_millis(1));
    let p = h.run_to_end("vmap", json!({}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    let r = p.result.unwrap();
    let csv = std::fs::read_to_string(r["csv"].as_str().unwrap()).unwrap();
    assert!(csv.starts_with("time,phase,cpu.tctl,cpu.vcore,"));
    assert!(csv.lines().any(|l| l.contains(",load-4T,")));
    let phases: Vec<&str> = r["analysis"]["phases"].as_array().unwrap().iter().map(|p| p["phase"].as_str().unwrap()).collect();
    assert_eq!(phases, vec!["idle", "burst1T-25", "burst4T-25", "burst8T-10", "load-1T", "load-4T", "load-32T", "idle-end"]);
    let md = std::fs::read_to_string(r["summary_md"].as_str().unwrap()).unwrap();
    assert!(md.contains("## Per phase"));
    // the all-core step asked for 32 unpinned threads, and the loads ran without pinning for the level steps
    let specs = h.load.specs.lock().unwrap();
    assert_eq!(specs.iter().map(|s| s.thread_count()).max(), Some(32));
    // the crumb log of a vmap run has no core field and still parses
    let log = read_log(&h, "vmap").1;
    assert!(log.lines.iter().any(|l| matches!(&l.entry, Entry::Step(s) if s.core.is_none() && s.phase == "load-4T")));
    assert_eq!(log.summary().outcome, Outcome::Finished);
}

#[test]
fn vmap_needs_sensors_and_respects_the_thread_cap() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    let runner = BenchRunner::new(
        cfg,
        Backends {
            sensors: Arc::new(NoSensors),
            events: Arc::new(cb_bench::fakes::FakeEvents::new()),
            spawner: Arc::new(cb_bench::spawn::StdSpawner),
            load: Arc::new(cb_bench::fakes::FakeLoad::new()),
            sink: Arc::new(cb_bench::fakes::NullSink),
        },
    );
    let e = runner.run("vmap", &json!({}), None).unwrap_err();
    assert!(matches!(e, BenchError::SensorsDown(_)));
    assert_eq!(e.code(), err::BRIDGE_DOWN);
    assert!(runner.active_run().is_none());

    // a cap of one thread refuses vmap (up to 32 threads) before anything starts, but allows the single-thread tests
    let h = harness_with(|c| c.max_load_threads = 1);
    let e = h.runner.run("vmap", &json!({}), None).unwrap_err();
    assert_eq!(e.code(), err::LIMIT_REFUSED);
    assert_eq!(e.to_rpc_error().data.unwrap()["limit"], "max_load_threads");
    assert_eq!(h.load.starts(), 0);
    let id = h.runner.run("catch", &json!({"rounds": 1, "cores": [0]}), None).expect("single-thread tests are allowed");
    h.runner.stop(&id).unwrap();
    h.finish(&id);
}

#[test]
fn bad_requests_get_the_right_errors() {
    let h = harness();
    assert_eq!(h.runner.run("catch", &json!({"rounds": 99}), None).unwrap_err().code(), -32602);
    assert_eq!(h.runner.run("catch", &json!({"cores": [16]}), None).unwrap_err().code(), -32602);
    assert_eq!(h.runner.run("no-such-test", &json!({}), None).unwrap_err().code(), err::NOT_FOUND);
    assert!(h.runner.active_run().is_none());
    assert_eq!(h.load.starts(), 0);
}

#[test]
fn progress_notifications_climb_and_end_once() {
    let h = harness_with(|c| c.tick = Duration::from_millis(2));
    let p = h.run_to_end("catch", json!({"rounds": 1, "cores": [0]}));
    assert_eq!(p.state, RunState::Passed);
    let all = h.sink.all();
    let pcts: Vec<f64> = all.iter().map(|x| x.pct).collect();
    assert!(pcts.windows(2).all(|w| w[1] >= w[0]), "pct never goes backwards: {pcts:?}");
    assert_eq!(all.iter().filter(|x| x.state == RunState::Running).count(), all.len() - 1);
    assert!(all.iter().any(|x| x.crumb.starts_with("round 1 core 0 full sec")), "crumb text: {:?}", all.iter().map(|x| &x.crumb).take(3).collect::<Vec<_>>());
    // the journal on disk says the same as the last notification
    let j = cb_bench::journal::Journal::new(h.runner.config().journal_dir()).read(&p.run_id).unwrap();
    assert_eq!(j.progress.state, RunState::Passed);
    assert_eq!(j.log.as_deref(), Some(h.crumb_logs("catch")[0].to_str().unwrap()));
    let _: Value = serde_json::to_value(all.last().unwrap()).unwrap();
}

/// The ONLY test in this binary that uses the real load driver: one pinned thread, about 0.4 s in total, through the
/// same `execute` loop as the full tests. Safe on the live bench PC (limit: 1 thread, 1 second).
#[test]
fn the_real_load_driver_runs_through_execute_for_under_a_second() {
    use cb_bench::builtin::{execute, Env};
    use cb_bench::load::{Kernel, LoadSpec, ThreadLoad};
    use cb_bench::plan::{Phase, Plan};
    use cb_bench::progress::Reporter;
    use cb_bench::util::StopFlag;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::detect().unwrap());
    cfg.tick = Duration::from_millis(10);
    cfg.max_load_threads = 1;
    let cpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).saturating_sub(1);
    let plan = Plan {
        test: "catch",
        rounds: Some(1),
        cores: vec![0],
        phases: vec![
            Phase { label: "full".into(), round: Some(1), core: Some(0), secs: 20, load: Some(LoadSpec::pinned(cpu, 100, 100, Kernel::Spin)), after: None },
            Phase { label: "burst".into(), round: Some(1), core: Some(0), secs: 15, load: Some(LoadSpec::pinned(cpu, 25, 100, Kernel::Check)), after: Some("round=1 complete".into()) },
        ],
        done_text: "DONE all rounds finished, no freeze",
        record_csv: false,
        stop_on_whea: false,
        probe: None,
        soak: None,
    };
    assert_eq!(plan.max_threads(), 1);
    let load = Arc::new(ThreadLoad::new(1));
    let cfg = Arc::new(cfg);
    let env = Env {
        cfg: cfg.clone(),
        sensors: Arc::new(cb_bench::fakes::FakeSensors::typical(2)),
        events: Arc::new(cb_bench::fakes::FakeEvents::new()),
        load: load.clone(),
        power: Arc::new(cb_bench::NullPower),
    };
    let journal = Arc::new(cb_bench::journal::Journal::new(cfg.journal_dir()));
    let rep = Reporter::start(Arc::new(cb_bench::fakes::NullSink), journal, Duration::from_millis(0), "run-real", "catch", Some("T"), json!({})).unwrap();
    let t = std::time::Instant::now();
    let fin = execute(&env, &rep, &StopFlag::new(), &plan, "T");
    assert!(t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
    assert_eq!(fin.state, RunState::Passed, "{:?}", fin.result);
    assert_eq!(fin.result["mismatches"], 0);
    assert!(fin.result["load_chunks_last_phase"].as_u64().unwrap() > 0, "the check kernel really ran: {}", fin.result);
    let log = CrumbLog::read(std::path::Path::new(fin.result["log"].as_str().unwrap())).unwrap();
    assert_eq!(log.summary().outcome, Outcome::Finished);
    assert_eq!(log.summary().steps, 35);
}

// ---------------------------------------------------------------------------------------------------------------------
// Safety: no sensors, no load test

use cb_bench::Sensors as _;

/// Sensors that answer, but with a snapshot that is old (a source that keeps handing back the last reading).
struct StaleSensors;
impl cb_bench::Sensors for StaleSensors {
    fn snapshot(&self) -> Option<cb_types::Snapshot> {
        let mut s = cb_bench::fakes::FakeSensors::typical(16).snapshot().unwrap();
        s.ts = (chrono::Local::now() - chrono::Duration::minutes(10)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        Some(s)
    }
}

fn lost_after_150ms(c: &mut BenchConfig) {
    c.tick = Duration::from_millis(20);
    c.sensors_lost_after = Duration::from_millis(150);
}

fn assert_sensors_lost(h: &Harness, p: &cb_types::RunProgress) {
    assert_eq!(p.state, RunState::Failed, "{p:?}");
    let r = p.result.as_ref().unwrap();
    assert_eq!((r["outcome"].as_str(), r["reason"].as_str()), (Some("aborted"), Some("sensors_lost")), "{r}");
    assert!(r["sensors_lost_secs"].as_f64().unwrap() >= 0.15, "{r}");
    assert!(p.crumb.contains("sensors_lost"), "{}", p.crumb);
    // the load is stopped, and the log says why (and does not look finished)
    assert_eq!(h.load.events().last().unwrap(), "stop");
    let text = std::fs::read_to_string(&h.crumb_logs("catch")[0]).unwrap();
    assert!(text.contains("ABORT sensors_lost"), "{text}");
    assert!(!text.contains(" DONE "), "{text}");
    assert_eq!(CrumbLog::read(&h.crumb_logs("catch")[0]).unwrap().summary().outcome, Outcome::Aborted);
}

#[test]
fn sensors_going_silent_mid_run_abort_it_and_stop_the_load() {
    let h = harness_with(lost_after_150ms);
    let id = h.runner.run("catch", &json!({"rounds": 1, "cores": [3]}), Some("C9")).unwrap(); // 38 steps of 20 ms
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(h.runner.status(&id).unwrap().state, RunState::Running, "it was running fine with sensors");
    let silent_at = std::time::Instant::now();
    h.sensors.set_silent(true);
    let p = h.finish(&id);
    // it did not wait for the plan to end (760 ms) and did not react before the allowance (150 ms)
    let took = silent_at.elapsed();
    assert!(took >= Duration::from_millis(100) && took < Duration::from_millis(600), "{took:?}");
    assert_sensors_lost(&h, &p);
    assert!(p.pct < 100.0);
}

#[test]
fn a_snapshot_without_tctl_counts_as_no_sensors() {
    let h = harness_with(lost_after_150ms);
    let id = h.runner.run("catch", &json!({"rounds": 1, "cores": [3]}), Some("C9")).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    h.sensors.remove("cpu.tctl"); // the snapshot still arrives, but the temperature is gone
    let p = h.finish(&id);
    assert_sensors_lost(&h, &p);
}

#[test]
fn an_old_snapshot_is_not_fresh_even_though_it_arrives() {
    let h = harness();
    // a second runner with a sensor source for one that hands back a ten-minute-old snapshot
    let dir = h.dir.path().join("stale");
    let mut cfg = BenchConfig::new(dir.join("data"), Topology::uniform(16, 2));
    lost_after_150ms(&mut cfg);
    cfg.progress_interval = Duration::from_millis(0);
    cfg.tool_paths = Default::default();
    let load = Arc::new(cb_bench::fakes::FakeLoad::new());
    let sink = Arc::new(cb_bench::fakes::CollectSink::new());
    let runner = BenchRunner::new(
        cfg,
        Backends { sensors: Arc::new(StaleSensors), events: h.events.clone(), spawner: Arc::new(cb_bench::spawn::StdSpawner), load: load.clone(), sink },
    );
    let id = runner.run("catch", &json!({"rounds": 1, "cores": [3]}), Some("C9")).unwrap();
    let p = runner.wait(&id, Duration::from_secs(10)).unwrap();
    assert_eq!(p.state, RunState::Failed, "{p:?}");
    assert_eq!(p.result.unwrap()["reason"], "sensors_lost");
    assert_eq!(load.events().last().unwrap(), "stop");
}

#[test]
fn a_run_that_never_had_sensors_is_cut_off_after_the_allowance_too() {
    let h = harness_with(lost_after_150ms);
    h.sensors.set_silent(true);
    let t = std::time::Instant::now();
    let p = h.run_to_end("catch", json!({"rounds": 1, "cores": [3]}));
    assert!(t.elapsed() < Duration::from_millis(600), "{:?}", t.elapsed());
    assert_sensors_lost(&h, &p);
}

#[test]
fn a_short_gap_in_the_sensors_is_ridden_out() {
    let h = harness_with(|c| {
        c.tick = Duration::from_millis(20);
        c.sensors_lost_after = Duration::from_millis(600);
    });
    let id = h.runner.run("catch", &json!({"rounds": 1, "cores": [3]}), Some("C9")).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    h.sensors.set_silent(true);
    std::thread::sleep(Duration::from_millis(150)); // a quarter of the allowance
    h.sensors.set_silent(false);
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Passed, "{p:?}");
}

#[test]
fn sensor_freshness_rules() {
    use cb_bench::builtin::sensor_is_fresh;
    let max = Duration::from_secs(5);
    let good = cb_bench::fakes::FakeSensors::typical(2).snapshot().unwrap();
    assert!(sensor_is_fresh(Some(&good), max));
    assert!(!sensor_is_fresh(None, max));
    let mut no_tctl = good.clone();
    no_tctl.readings.retain(|r| r.id != "cpu.tctl");
    assert!(!sensor_is_fresh(Some(&no_tctl), max));
    let at = |secs: i64| (chrono::Local::now() - chrono::Duration::seconds(secs)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    let mut s = good.clone();
    s.ts = at(3);
    assert!(sensor_is_fresh(Some(&s), max), "3 s old is inside 5 s (+1 s for the second resolution)");
    s.ts = at(7);
    assert!(!sensor_is_fresh(Some(&s), max));
    s.ts = at(-30);
    assert!(sensor_is_fresh(Some(&s), max), "a timestamp in the future (clock step) is not stale");
    s.ts = "not a time".into();
    assert!(sensor_is_fresh(Some(&s), max), "an unreadable timestamp is not held against the source");
}
