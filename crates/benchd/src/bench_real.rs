//! The real [`BenchRunner`]: `cb-bench` behind benchd's trait.
//!
//! ```text
//! benchd daemon ---- BenchRunner (this file) ---- cb_bench::BenchRunner
//!   sensor poller  ->  SensorBridge  (latest snapshot, never a stale one)  -> cb_bench::Sensors
//!   event source   ->  EventBridge   (WHEA / unclean shutdown since t)     -> cb_bench::Events
//!   hub + ledger   <-  ProgressBridge (every RunProgress)                  <- cb_bench::ProgressSink
//!   spawner: UserSessionSpawner in the service (LocalSystem), StdSpawner in `run --console`
//! ```
//!
//! Who writes what, so nothing is written twice:
//! * `bench.progress` notifications: the runner's `RunProgress` goes through [`ProgressBridge`] to benchd's progress sink
//!   (`Daemon::handle_progress`), which broadcasts it.
//! * The ledger `run` row: written by `Daemon::handle_progress` when the run ends (id `run-<run_id>`; the ledger refuses a
//!   second row with that id). This file never touches the ledger. Runs a crash left unfinished are the one exception that
//!   cannot come through progress: [`BenchRunner::recover_interrupted`] returns them and `Daemon` writes their rows.
//! * Recipes: benchd checks approval and its own SHA-256, then hands the verified recipe to `start`. It is launched with
//!   `cb_bench::BenchRunner::run_recipe`, which launches THAT object (after checking it against the runner's own approval
//!   record), so the file on disk is not read again between the check and the launch.

use crate::backends::*;
use crate::paths::DataDir;
use cb_bench::{BenchConfig, BenchError, LoadDriver, Spawner, ThreadLoad, Topology};
use cb_types::{Event, EventKind, Recipe, RunProgress, RunState, Snapshot};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The runner treats sensors as absent when the newest snapshot is older than this (or two poll periods, if longer). The runner
/// then gives a built-in run `BenchConfig::sensors_lost_after` (5 s) more before it aborts with `sensors_lost`.
pub const MIN_SENSOR_MAX_AGE: Duration = Duration::from_secs(2);

// ====================================================================================================
// Adapters
// ====================================================================================================

/// `cb_bench::Sensors` over benchd's sensor poller. Empty until [`BenchRunner::set_sensor_source`] is called.
#[derive(Default)]
pub struct SensorBridge {
    feed: Mutex<Option<SensorFeed>>,
}

impl SensorBridge {
    pub fn set(&self, feed: SensorFeed) {
        *self.feed.lock().unwrap() = Some(feed);
    }
}

impl cb_bench::Sensors for SensorBridge {
    fn snapshot(&self) -> Option<Snapshot> {
        let feed = self.feed.lock().unwrap().clone()?;
        feed()
    }
}

/// Failures of the event source while a run was watching it. The runner's `Events` trait cannot say "I could not read the
/// log", and an empty answer there means "no WHEA". So the adapter counts failures and [`ProgressBridge`] puts them on the
/// run's terminal progress, instead of letting a pass claim "no WHEA" it could not know.
#[derive(Default)]
pub struct EventHealth {
    failures: AtomicU64,
    last: Mutex<Option<String>>,
}

impl EventHealth {
    fn failed(&self, why: String) {
        if self.failures.fetch_add(1, Ordering::SeqCst) == 0 {
            log_warn!("bench: the event log could not be read ({why}); a run in progress is told so on its result");
        }
        *self.last.lock().unwrap() = Some(why);
    }
    fn count(&self) -> u64 {
        self.failures.load(Ordering::SeqCst)
    }
    fn last(&self) -> Option<String> {
        self.last.lock().unwrap().clone()
    }
}

/// `cb_bench::Events` over benchd's event source.
pub struct EventBridge {
    src: Arc<dyn EventSource>,
    health: Arc<EventHealth>,
}

impl EventBridge {
    pub fn new(src: Arc<dyn EventSource>, health: Arc<EventHealth>) -> Self {
        EventBridge { src, health }
    }
}

impl cb_bench::Events for EventBridge {
    fn events_since(&self, since: &str) -> Vec<Event> {
        match self.src.list(&EventQuery { since: Some(since.to_string()), boot: None }) {
            Ok(v) => v.into_iter().filter(|e| matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal | EventKind::UncleanShutdown)).collect(),
            Err(e) => {
                self.health.failed(e.message);
                Vec::new()
            }
        }
    }
}

/// `cb_bench::ProgressSink` forwarding to benchd's sink. Progress before the sink is registered is dropped (no run can
/// exist before the daemon has started).
pub struct ProgressBridge {
    sink: Mutex<Option<ProgressSink>>,
    health: Arc<EventHealth>,
    /// The run being watched and how many event-log failures had happened when it began.
    watch: Mutex<Option<(String, u64)>>,
}

impl ProgressBridge {
    pub fn new(health: Arc<EventHealth>) -> Self {
        ProgressBridge { sink: Mutex::new(None), health, watch: Mutex::new(None) }
    }
    pub fn set(&self, sink: ProgressSink) {
        *self.sink.lock().unwrap() = Some(sink);
    }
}

impl cb_bench::ProgressSink for ProgressBridge {
    fn emit(&self, p: &RunProgress) {
        let mut out = p.clone();
        {
            let mut w = self.watch.lock().unwrap();
            if p.state == RunState::Running {
                if w.as_ref().is_none_or(|(id, _)| *id != p.run_id) {
                    *w = Some((p.run_id.clone(), self.health.count()));
                }
            } else if let Some((id, base)) = w.take() {
                if id == p.run_id && self.health.count() > base {
                    let why = self.health.last().unwrap_or_default();
                    let mut r = match out.result.take() {
                        Some(Value::Object(m)) => Value::Object(m),
                        Some(other) => json!({ "runner_result": other }),
                        None => json!({}),
                    };
                    r["events_unavailable"] = json!(format!("the Windows event log could not be read during this run, so WHEA and unclean-shutdown checks were not made ({why})"));
                    out.result = Some(r);
                }
            }
        }
        let sink = self.sink.lock().unwrap().clone();
        if let Some(s) = sink {
            s(out);
        }
    }
}

// ====================================================================================================
// The runner
// ====================================================================================================

/// What differs between a real run, a test and `--bench-*` development flags.
pub struct BenchSetup {
    pub data_dir: DataDir,
    pub topology: Topology,
    /// Where the external tools live (`CB_CORECYCLER_DIR`, `CB_CINEBENCH_R23_EXE` unless overridden).
    pub tools: Option<cb_bench::ToolPaths>,
    /// Seconds between crumbs; `None` = the runner's default (950 ms). Shortening it makes a test shorter, never heavier.
    pub tick: Option<Duration>,
    /// Hard cap on simultaneous load threads; `None` = the logical CPU count.
    pub max_load_threads: Option<usize>,
}

impl BenchSetup {
    pub fn new(data_dir: DataDir, topology: Topology) -> Self {
        BenchSetup { data_dir, topology, tools: None, tick: None, max_load_threads: None }
    }

    pub fn config(&self) -> BenchConfig {
        let mut cfg = BenchConfig::new(self.data_dir.root.clone(), self.topology.clone());
        if let Some(t) = &self.tools {
            cfg.tool_paths = t.clone();
        }
        if let Some(t) = self.tick {
            cfg.tick = t;
        }
        if let Some(n) = self.max_load_threads {
            cfg.max_load_threads = n.max(1);
        }
        cfg
    }
}

/// The spawner for external tools: in the service (LocalSystem, session 0) the logged-in user's desktop session, not elevated;
/// on Linux, when benchd is root (the systemd unit), the active desktop user, never root; in `run --console` as a normal user a
/// plain child of this process (so it has benchd's own rights: dev use).
pub fn spawner_for(as_service: bool) -> Arc<dyn Spawner> {
    #[cfg(windows)]
    if as_service {
        return Arc::new(cb_bench::winsession::UserSessionSpawner);
    }
    #[cfg(target_os = "linux")]
    if cb_bench::usersession::running_as_root() {
        log_info!("bench: running as root; external tools are started as the active desktop user (loginctl), never as root");
        return Arc::new(cb_bench::usersession::UserSessionSpawner);
    }
    let _ = as_service;
    Arc::new(cb_bench::spawn::StdSpawner)
}

pub struct CbBench {
    runner: cb_bench::BenchRunner,
    sensors: Arc<SensorBridge>,
    progress: Arc<ProgressBridge>,
    journal: cb_bench::journal::Journal,
}

impl CbBench {
    /// Build the runner and install the shipped recipes (unapproved: nothing runs until the owner approves it). No power control:
    /// an overnight soak then runs without a keep-awake request and says so (stand-in and test runners use this).
    pub fn new(cfg: BenchConfig, events: Arc<dyn EventSource>, spawner: Arc<dyn Spawner>, load: Arc<dyn LoadDriver>) -> CbBench {
        CbBench::new_with_power(cfg, events, spawner, load, Arc::new(cb_bench::NullPower))
    }

    /// [`CbBench::new`] with the power control the overnight soaks use (keep-awake, power-plan facts).
    pub fn new_with_power(cfg: BenchConfig, events: Arc<dyn EventSource>, spawner: Arc<dyn Spawner>, load: Arc<dyn LoadDriver>, power: Arc<dyn cb_bench::Power>) -> CbBench {
        let sensors = Arc::new(SensorBridge::default());
        let health = Arc::new(EventHealth::default());
        let progress = Arc::new(ProgressBridge::new(health.clone()));
        let journal = cb_bench::journal::Journal::new(cfg.journal_dir());
        let backends = cb_bench::Backends {
            sensors: sensors.clone(),
            events: Arc::new(EventBridge::new(events, health)),
            spawner,
            load,
            sink: progress.clone(),
        };
        let runner = cb_bench::BenchRunner::new(cfg, backends).with_power(power);
        match runner.install_shipped_recipes() {
            Ok(list) => {
                for s in list {
                    log_info!("bench: shipped recipe {}: {}", s.id, s.status);
                }
            }
            Err(e) => log_warn!("bench: could not install the shipped recipes: {e}"),
        }
        CbBench { runner, sensors, progress, journal }
    }

    /// The real thing: the real load driver capped at the logical CPU count.
    pub fn for_this_machine(setup: &BenchSetup, events: Arc<dyn EventSource>, spawner: Arc<dyn Spawner>) -> CbBench {
        let cfg = setup.config();
        let load: Arc<dyn LoadDriver> = Arc::new(ThreadLoad::new(cfg.max_load_threads));
        log_info!(
            "bench: {} core(s), {} logical CPU(s), at most {} load thread(s); recipes in {}",
            cfg.topology.core_count(),
            cfg.topology.logical_count(),
            cfg.max_load_threads,
            cfg.recipes_dir().display()
        );
        CbBench::new_with_power(cfg, events, spawner, load, cb_bench::power::system_power())
    }

    pub fn runner(&self) -> &cb_bench::BenchRunner {
        &self.runner
    }
}

/// `BenchError` to benchd's error, keeping the contract code and the `limit` / `run_id` data.
pub fn map_err(e: BenchError) -> BackendError {
    let msg = e.to_string();
    match e {
        BenchError::Busy { run_id } => BackendError::new(BackendErrorKind::Busy, msg).with("run_id", Value::String(run_id)),
        BenchError::NotFound(_) => BackendError::not_found(msg),
        BenchError::LimitRefused { limit, .. } => BackendError::new(BackendErrorKind::Limit, msg).with("limit", Value::String(limit.to_string())),
        BenchError::Invalid(_) => BackendError::new(BackendErrorKind::Invalid, msg),
        BenchError::SensorsDown(_) => BackendError::new(BackendErrorKind::BridgeDown, msg),
        BenchError::Io(_) => BackendError::other(msg),
    }
}

impl BenchRunner for CbBench {
    fn tests(&self) -> Result<TestList, BackendError> {
        let t = self.runner.tests();
        Ok(TestList { builtin: t.builtin, recipes: t.recipes })
    }

    fn recipe(&self, id: &str) -> Result<Option<Recipe>, BackendError> {
        Ok(self.runner.tests().recipes.into_iter().find(|r| r.id == id))
    }

    fn save_recipe(&self, recipe: &Recipe) -> Result<(), BackendError> {
        // benchd has already checked the approver and stamped the recipe; the runner validates and stores it again.
        let by = recipe.approved_by.clone().ok_or_else(|| BackendError::new(BackendErrorKind::Invalid, "a recipe is stored only with an approver"))?;
        self.runner.recipe_save(recipe.clone(), &by).map(|_| ()).map_err(map_err)
    }

    fn start(&self, req: &StartRequest) -> Result<String, BackendError> {
        let profile = req.profile.as_deref();
        let builtin = cb_bench::plan::BUILTIN_IDS.contains(&req.test.as_str());
        match &req.recipe {
            // the heavy soak: a built-in test that launches the recipe benchd verified, again and again
            Some(r) if req.test == "soak_heavy" => self.runner.run_soak_heavy(r.clone(), &req.params, profile).map_err(map_err),
            Some(r) => {
                if builtin || r.id != req.test {
                    return Err(BackendError::new(BackendErrorKind::Invalid, format!("recipe {} was handed over for test {}", r.id, req.test)));
                }
                let no_params = match &req.params {
                    Value::Null => true,
                    Value::Object(m) => m.is_empty(),
                    _ => false,
                };
                if !no_params {
                    return Err(BackendError::new(BackendErrorKind::Invalid, "recipes take no params"));
                }
                self.runner.run_recipe(r.clone(), profile).map_err(map_err)
            }
            // `soak_heavy` without the recipe benchd verified has nothing verified to launch
            None if req.test == "soak_heavy" => Err(BackendError::new(BackendErrorKind::Invalid, "soak_heavy is started with the recipe benchd verified; none was handed over")),
            None if builtin => self.runner.run(&req.test, &req.params, profile).map_err(map_err),
            // benchd hands over the recipe it verified; without it there is nothing verified to launch.
            None => Err(BackendError::not_found(format!("no built-in test {} and no verified recipe was handed over", req.test))),
        }
    }

    fn stop(&self, run_id: &str) -> Result<(), BackendError> {
        self.runner.stop(run_id).map_err(map_err)
    }

    fn set_progress_sink(&self, sink: ProgressSink) {
        self.progress.set(sink);
    }

    fn set_sensor_source(&self, feed: SensorFeed) {
        self.sensors.set(feed);
    }

    fn set_cpu_ccds(&self, ccds: u32) {
        self.runner.config().set_ccds(ccds);
    }

    fn recover_interrupted(&self) -> Vec<RecoveredRun> {
        self.runner
            .recover_interrupted()
            .into_iter()
            .map(|progress| {
                let profile = self.journal.read(&progress.run_id).and_then(|e| e.profile);
                RecoveredRun { progress, profile }
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "bench_real_tests.rs"]
pub(crate) mod tests;
