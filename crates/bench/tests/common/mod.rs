//! Shared harness for the integration tests. No test in this crate's integration suites uses the real load driver:
//! they run with `FakeLoad`, so no CPU load is generated at all.
#![allow(dead_code)]

use cb_bench::fakes::{CollectSink, FakeEvents, FakeLoad, FakeSensors};
use cb_bench::spawn::{pid_alive, StdSpawner};
use cb_bench::{Backends, BenchConfig, BenchRunner, Topology};
use cb_types::{Launch, Recipe, RunProgress, RunState};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const FAKETOOL: &str = env!("CARGO_BIN_EXE_cb-bench-faketool");

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub runner: BenchRunner,
    pub sink: Arc<CollectSink>,
    pub events: Arc<FakeEvents>,
    pub load: Arc<FakeLoad>,
    pub sensors: Arc<FakeSensors>,
    pub tool_dir: PathBuf,
}

pub fn harness() -> Harness {
    harness_with(|_| {})
}

pub fn harness_with(tweak: impl FnOnce(&mut BenchConfig)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(16, 2));
    cfg.tick = Duration::from_millis(5);
    cfg.poll = Duration::from_millis(20);
    cfg.events_poll = Duration::from_millis(20);
    cfg.timeout_unit = Duration::from_millis(400); // one "minute" = 0.4 s
    cfg.progress_interval = Duration::from_millis(0);
    cfg.tool_paths = Default::default();
    tweak(&mut cfg);
    let sink = Arc::new(CollectSink::new());
    let events = Arc::new(FakeEvents::new());
    let load = Arc::new(FakeLoad::new());
    let sensors = Arc::new(FakeSensors::typical(16));
    let runner = BenchRunner::new(
        cfg,
        Backends { sensors: sensors.clone(), events: events.clone(), spawner: Arc::new(StdSpawner), load: load.clone(), sink: sink.clone() },
    );
    let tool_dir = dir.path().join("tool");
    std::fs::create_dir_all(tool_dir.join("logs")).unwrap();
    Harness { dir, runner, sink, events, load, sensors, tool_dir }
}

impl Harness {
    /// A recipe that runs the fake tool in `mode`. `extra` args are appended.
    pub fn recipe(&self, id: &str, mode: &str, extra: &[&str]) -> Recipe {
        let mut args: Vec<String> = ["--log", "logs/run.log", "--mode", mode].iter().map(|s| s.to_string()).collect();
        args.extend(extra.iter().map(|s| s.to_string()));
        Recipe {
            id: id.into(),
            tool: "Fake tool".into(),
            launch: Launch { exe: FAKETOOL.into(), args, cwd: self.tool_dir.to_string_lossy().to_string(), env: BTreeMap::new() },
            done: json!({"log_glob": "logs/*.log", "pattern": "CoreCycler finished!"}),
            fail: json!({"patterns": ["ERROR", "FATAL"], "whea": true, "unclean_shutdown": true}),
            result: json!({"pattern": null}),
            timeout_min: 5, // 2 s with the harness time unit
            approved_by: None,
            approved_at: None,
        }
    }

    pub fn save(&self, r: Recipe) {
        self.runner.recipe_save(r, "user").unwrap();
    }

    /// Run to a terminal state (10 s limit).
    pub fn run_to_end(&self, test: &str, params: Value) -> RunProgress {
        let id = self.runner.run(test, &params, Some("C9")).unwrap();
        self.finish(&id)
    }

    pub fn finish(&self, id: &str) -> RunProgress {
        let p = self.runner.wait(id, Duration::from_secs(10)).expect("run is known");
        assert_ne!(p.state, RunState::Running, "run did not finish in time: {p:?}");
        p
    }

    pub fn crumb_logs(&self, test: &str) -> Vec<PathBuf> {
        let d = self.runner.config().runs_dir(test);
        let mut v: Vec<PathBuf> = std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().map(|x| x == "log").unwrap_or(false)).collect()).unwrap_or_default();
        v.sort();
        v
    }
}

pub fn assert_dead(pid: u64) {
    let pid = pid as u32;
    let t = Instant::now();
    while pid_alive(pid) {
        assert!(t.elapsed() < Duration::from_secs(5), "process {pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn ts_hours_ago(h: i64) -> String {
    (chrono::Local::now() - chrono::Duration::hours(h)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}
