//! `BenchRunner`: the object benchd holds. One method per RPC (`bench.tests`, `bench.run`, `bench.stop`,
//! `bench.recipe_save`), plus status, recovery and shipped-recipe installation.

use crate::backends::{Events, ProgressSink, Sensors, Spawner};
use crate::builtin::{self, Env, Finish};
use crate::config::BenchConfig;
use crate::error::{BenchError, Result};
use crate::journal::Journal;
use crate::load::LoadDriver;
use crate::plan::{self, BUILTIN_IDS};
use crate::power::{NullPower, Power};
use crate::progress::Reporter;
use crate::recipe::RecipeStore;
use crate::recipe_run::{self, RecipeEnv};
use crate::shipped::{self, ShippedStatus};
use crate::soak::{self, HeavyEnv, SoakKind};
use crate::util::StopFlag;
use cb_types::{EventKind, Recipe, RunProgress, RunState, TestDef};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Everything the runner needs from outside. See `fakes` for test doubles.
#[derive(Clone)]
pub struct Backends {
    pub sensors: Arc<dyn Sensors>,
    pub events: Arc<dyn Events>,
    pub spawner: Arc<dyn Spawner>,
    pub load: Arc<dyn LoadDriver>,
    pub sink: Arc<dyn ProgressSink>,
}

/// Result of `bench.tests`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestsResult {
    pub builtin: Vec<TestDef>,
    pub recipes: Vec<Recipe>,
}

struct Active {
    run_id: String,
    stop: StopFlag,
}

enum Job {
    Builtin(plan::Plan),
    Recipe(Recipe),
    /// `soak_heavy`: the plan (time and recipe id) and the recipe, verified, that every iteration launches.
    Heavy { plan: plan::Plan, recipe: Recipe },
}

pub struct BenchRunner {
    cfg: Arc<BenchConfig>,
    b: Backends,
    store: Arc<RecipeStore>,
    journal: Arc<Journal>,
    active: Arc<Mutex<Option<Active>>>,
    history: Arc<Mutex<VecDeque<RunProgress>>>,
    live: Arc<Mutex<Option<Arc<Reporter>>>>,
    counter: AtomicU64,
    /// Keep-awake and power-plan facts for the overnight soaks. `NullPower` until [`BenchRunner::with_power`].
    power: Arc<dyn Power>,
}

const HISTORY: usize = 32;

impl BenchRunner {
    pub fn new(cfg: BenchConfig, backends: Backends) -> Self {
        let store = Arc::new(RecipeStore::new(cfg.recipes_dir()));
        let journal = Arc::new(Journal::new(cfg.journal_dir()));
        BenchRunner {
            cfg: Arc::new(cfg),
            b: backends,
            store,
            journal,
            active: Arc::new(Mutex::new(None)),
            history: Arc::new(Mutex::new(VecDeque::new())),
            live: Arc::new(Mutex::new(None)),
            counter: AtomicU64::new(1),
            power: Arc::new(NullPower),
        }
    }

    /// Give the runner the power control of this machine (`power::system_power()` in production, a fake in tests).
    pub fn with_power(mut self, power: Arc<dyn Power>) -> Self {
        self.power = power;
        self
    }

    pub fn config(&self) -> &BenchConfig {
        &self.cfg
    }

    /// `bench.tests`: built-in tests and every stored recipe (approved or still waiting for approval).
    pub fn tests(&self) -> TestsResult {
        TestsResult { builtin: plan::builtin_defs(), recipes: self.store.list() }
    }

    /// `bench.recipe_save`. `approved_by` is `"user"` or `"mode:yolo"`. Returns the stored recipe.
    pub fn recipe_save(&self, recipe: Recipe, approved_by: &str) -> Result<Recipe> {
        self.store.save(recipe, approved_by)
    }

    /// Write the shipped recipes (unapproved) for the tools configured in `cfg.tool_paths`.
    pub fn install_shipped_recipes(&self) -> Result<Vec<ShippedStatus>> {
        shipped::install_shipped(&self.cfg, &self.store)
    }

    /// `bench.run`: validate, check the single-run limit, start. Returns the run id at once; progress follows through
    /// the sink. `test` is a built-in id or an approved recipe id (read from the recipes folder and verified).
    pub fn run(&self, test: &str, params: &Value, profile: Option<&str>) -> Result<String> {
        let job = if BUILTIN_IDS.contains(&test) {
            let plan = plan::build_plan(test, params, &self.cfg)?;
            if test == "vmap" && self.b.sensors.snapshot().is_none() {
                return Err(BenchError::SensorsDown("the voltage / clock map needs sensor readings".into()));
            }
            if test == "probe" && self.b.sensors.snapshot().is_none() {
                return Err(BenchError::SensorsDown("the core probe needs sensor readings".into()));
            }
            // the `low` probe caps the power plan's maximum processor state: refuse it up front where that cannot be read (nothing is changed here)
            if let Some(pct) = plan.probe.as_ref().and_then(|p| p.load.cap_pct()) {
                self.power.max_cpu_state(None).map_err(|e| BenchError::invalid(format!("load \"low\" ({pct} %) needs the power plan's maximum processor state: {e}")))?;
            }
            if SoakKind::from_test(test).is_some() && self.b.sensors.snapshot().is_none() {
                return Err(BenchError::SensorsDown("an overnight soak needs sensor readings (it watches the temperature all night)".into()));
            }
            if test == "soak_heavy" {
                // the recipe it names must exist, be approved and be unchanged since approval: the same check as any recipe launch
                let id = plan.soak.as_ref().and_then(|s| s.recipe.clone()).unwrap_or_default();
                let recipe = self.store.verify_for_run(&id)?;
                Job::Heavy { plan, recipe }
            } else {
                Job::Builtin(plan)
            }
        } else {
            match params {
                Value::Null => {}
                Value::Object(m) if m.is_empty() => {}
                _ => return Err(BenchError::invalid("recipes take no params")),
            }
            Job::Recipe(self.store.verify_for_run(test)?)
        };
        self.start_job(test, params, profile, job)
    }

    /// `bench.run` for an external recipe the caller has already verified and holds in hand (benchd checks the
    /// approval and its own hash, then hands the recipe over). The recipe is checked once more against the approval
    /// record on disk (`RecipeStore::verify_object`) and THIS object is what gets launched: the file is not read
    /// again, so nothing can change between the check and the launch.
    pub fn run_recipe(&self, recipe: Recipe, profile: Option<&str>) -> Result<String> {
        self.store.verify_object(&recipe)?;
        let id = recipe.id.clone();
        self.start_job(&id, &Value::Null, profile, Job::Recipe(recipe))
    }

    /// `bench.run` of `soak_heavy` with the recipe benchd has already verified and holds in hand: it is checked against the runner's
    /// approval record (`RecipeStore::verify_object`), and THIS object is what every iteration launches.
    pub fn run_soak_heavy(&self, recipe: Recipe, params: &Value, profile: Option<&str>) -> Result<String> {
        let plan = plan::build_plan("soak_heavy", params, &self.cfg)?;
        if plan.soak.as_ref().and_then(|s| s.recipe.as_deref()) != Some(recipe.id.as_str()) {
            return Err(BenchError::invalid(format!("recipe {} was handed over, but the params name another one", recipe.id)));
        }
        if self.b.sensors.snapshot().is_none() {
            return Err(BenchError::SensorsDown("an overnight soak needs sensor readings (it watches the temperature all night)".into()));
        }
        self.store.verify_object(&recipe)?;
        self.start_job("soak_heavy", params, profile, Job::Heavy { plan, recipe })
    }

    fn start_job(&self, test: &str, params: &Value, profile: Option<&str>, job: Job) -> Result<String> {
        self.journal.prune(500);
        let run_id = format!("run-{}-{}", crate::util::file_stamp(), self.counter.fetch_add(1, Ordering::SeqCst));
        let stop = StopFlag::new();
        let reporter;
        {
            let mut slot = self.active.lock().unwrap();
            if let Some(a) = slot.as_ref() {
                return Err(BenchError::Busy { run_id: a.run_id.clone() });
            }
            reporter = Reporter::start(self.b.sink.clone(), self.journal.clone(), self.cfg.progress_interval, &run_id, test, profile, params.clone())?;
            *slot = Some(Active { run_id: run_id.clone(), stop: stop.clone() });
        }
        *self.live.lock().unwrap() = Some(reporter.clone());
        reporter.emit_current(); // first `running` notification, outside the slot lock

        let profile_s = profile.unwrap_or("X").to_string();
        let (cfg, b) = (self.cfg.clone(), self.b.clone());
        let (active, history, live) = (self.active.clone(), self.history.clone(), self.live.clone());
        let (power, store) = (self.power.clone(), self.store.clone());
        let rep = reporter.clone();
        let rid = run_id.clone();
        let spawn = std::thread::Builder::new().name(format!("cb-bench-{run_id}")).spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                Job::Builtin(plan) => {
                    let env = Env { cfg: cfg.clone(), sensors: b.sensors.clone(), events: b.events.clone(), load: b.load.clone(), power: power.clone() };
                    builtin::execute(&env, &rep, &stop, &plan, &profile_s)
                }
                Job::Heavy { plan, recipe } => {
                    let env = HeavyEnv { cfg: cfg.clone(), sensors: b.sensors.clone(), events: b.events.clone(), spawner: b.spawner.clone(), power: power.clone() };
                    // every iteration is a launch: the recipe must still be the one that was approved
                    let verify = move |r: &Recipe| store.verify_object(r);
                    soak::execute_heavy(&env, &rep, &stop, &plan, &recipe, &verify, &profile_s)
                }
                Job::Recipe(recipe) => {
                    let env = RecipeEnv { cfg: cfg.clone(), spawner: b.spawner.clone(), events: b.events.clone() };
                    recipe_run::execute(&env, &rep, &stop, &recipe)
                }
            }));
            let fin = outcome.unwrap_or_else(|_| Finish {
                state: RunState::Failed,
                pct: None,
                crumb: "internal error".into(),
                result: json!({"reason": "internal_panic", "message": "the run thread panicked"}),
            });
            // free the slot BEFORE the terminal notification, so a client that reacts to it can start the next run
            let done = rep.finish_record(fin.state, fin.pct, Some(fin.crumb), fin.result);
            *active.lock().unwrap() = None;
            rep.emit_current(); // publishes the terminal state: status() and wait() see it only from here on
            {
                let mut h = history.lock().unwrap();
                h.push_back(done);
                while h.len() > HISTORY {
                    h.pop_front();
                }
            }
            *live.lock().unwrap() = None;
            let _ = rid;
        });
        if let Err(e) = spawn {
            *self.active.lock().unwrap() = None;
            *self.live.lock().unwrap() = None;
            reporter.finish(RunState::Failed, None, Some("could not start the run thread".into()), json!({"reason": "thread_spawn_failed", "message": e.to_string()}));
            return Err(BenchError::Io(e.to_string()));
        }
        Ok(run_id)
    }

    /// `bench.stop`. Asks the run to stop and returns at once; the terminal `stopped` progress follows.
    /// Stopping a run that already finished is not an error.
    pub fn stop(&self, run_id: &str) -> Result<()> {
        if let Some(a) = self.active.lock().unwrap().as_ref() {
            if a.run_id == run_id {
                a.stop.request();
                return Ok(());
            }
        }
        if self.status(run_id).is_some() {
            return Ok(());
        }
        Err(BenchError::NotFound(format!("run {run_id}")))
    }

    /// Latest progress of a run this process started (running or recently finished), else from the journal.
    pub fn status(&self, run_id: &str) -> Option<RunProgress> {
        if let Some(r) = self.live.lock().unwrap().as_ref() {
            let p = r.current();
            if p.run_id == run_id {
                return Some(p);
            }
        }
        if let Some(p) = self.history.lock().unwrap().iter().find(|p| p.run_id == run_id) {
            return Some(p.clone());
        }
        self.journal.read(run_id).map(|e| e.progress)
    }

    /// Id of the run in progress, if any.
    pub fn active_run(&self) -> Option<String> {
        self.active.lock().unwrap().as_ref().map(|a| a.run_id.clone())
    }

    /// Block until the run reaches a terminal state or `timeout` passes. For tests and CLIs.
    pub fn wait(&self, run_id: &str, timeout: Duration) -> Option<RunProgress> {
        let t = Instant::now();
        loop {
            match self.status(run_id) {
                Some(p) if p.state != RunState::Running => return Some(p),
                None => return None,
                _ => {}
            }
            if t.elapsed() >= timeout {
                return self.status(run_id);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Call once at benchd start. Any journal entry still `running` belongs to a run that never finished (crash, freeze,
    /// power loss, benchd killed). Mark each one failed, name the last crumb, and say whether the event log shows an
    /// unclean shutdown after it started. Returns the runs it closed so benchd can add ledger rows and events.
    ///
    /// For an overnight soak the crumb log says more than the last step: how many cycles had run, which core the WHEA lines named,
    /// the peak Tctl, and (`last_crumb_at`) when the machine stopped writing. The first Kernel-Power 41 logged after the run began,
    /// and not before the last crumb, is the freeze's own (it is written at the next boot, so its time is the reboot, not the crash).
    pub fn recover_interrupted(&self) -> Vec<RunProgress> {
        let active = self.active_run();
        // a `low` probe the process died in leaves the power plan capped: put the original value back first (crumb line `POWERCAP set ...`)
        let caps = self.recover_power_cap();
        let mut out = Vec::new();
        for je in self.journal.running() {
            if Some(&je.progress.run_id) == active.as_ref() {
                continue;
            }
            let mut entry = je.clone();
            let log = je.log.as_deref().and_then(|p| crate::crumb::CrumbLog::read(std::path::Path::new(p)).ok());
            let last_step = log.as_ref().map(|l| l.summary());
            let started_at = crate::util::parse_ts(&je.progress.started);
            // when the last crumb was written: the run's start plus the time between the log's first and last line
            let last_crumb_at = match (&started_at, &last_step) {
                (Some(t0), Some(s)) if s.lines > 0 => Some((*t0 + chrono::Duration::milliseconds((s.elapsed_secs * 1000.0) as i64)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false)),
                _ => None,
            };
            let unclean_all: Vec<_> = self.b.events.events_since(&je.progress.started).into_iter().filter(|e| e.kind == EventKind::UncleanShutdown).collect();
            let crumb_t = last_crumb_at.as_deref().and_then(crate::util::parse_ts);
            // the first one at or after the last crumb (a minute of slack for clocks and second-resolution stamps), else the first at all
            let unclean = unclean_all
                .iter()
                .filter(|e| match (crate::util::parse_ts(&e.ts), crumb_t) {
                    (Some(t), Some(c)) => t >= c - chrono::Duration::seconds(60),
                    _ => true,
                })
                .min_by_key(|e| crate::util::parse_ts(&e.ts))
                .or_else(|| unclean_all.first())
                .cloned();
            let reason = if unclean.is_some() { "unclean_shutdown" } else { "interrupted" };
            let last = last_step.as_ref().and_then(|s| s.last_step.clone());
            entry.progress.state = RunState::Failed;
            entry.progress.ended = Some(crate::util::now_ts());
            if let Some(l) = &last {
                entry.progress.crumb = format!(
                    "interrupted at {}{}{}{} sec {}",
                    l.cycle.map(|c| format!("cycle {c} ")).unwrap_or_default(),
                    l.round.map(|r| format!("round {r} ")).unwrap_or_default(),
                    l.core.map(|c| format!("core {c} ")).unwrap_or_default(),
                    l.phase,
                    l.sec
                );
            } else {
                entry.progress.crumb = "interrupted (the run never finished)".into();
            }
            let mut result = json!({
                "test": entry.progress.test,
                "outcome": "interrupted",
                "reason": reason,
                "unclean_shutdown": unclean,
                "log": je.log,
                "last_step": last.as_ref().map(|l| {
                    let mut v = json!({"round": l.round, "core": l.core, "phase": l.phase, "sec": l.sec});
                    if let Some(c) = l.cycle {
                        v["cycle"] = json!(c);
                    }
                    v
                }),
                "last_crumb_time": last_step.as_ref().and_then(|s| s.last_time.clone()),
                "last_crumb_at": last_crumb_at,
                "unclean_shutdown_at": unclean.as_ref().map(|e| e.ts.clone()),
                "tool_pid": je.tool_pid,
            });
            // an overnight soak: the same summary a finished one has, as far as the crumb log knows it
            if let (Some(l), Some(s)) = (log.as_ref(), last_step.as_ref()) {
                if let Some(sm) = soak::interrupted_summary(&entry.progress.test, &l.soak_digest(), s.elapsed_secs, unclean_all.len() as u32) {
                    entry.progress.crumb = format!("{}: {}", entry.progress.crumb, sm.text);
                    result["soak"] = json!(sm);
                }
            }
            if let Some((_, what)) = je.log.as_deref().and_then(|l| caps.iter().find(|(p, _)| p.as_path() == std::path::Path::new(l))) {
                result["power_cap"] = json!({ "recovered": what });
                entry.progress.crumb = format!("{} (power plan: {what})", entry.progress.crumb);
            }
            entry.progress.result = Some(result);
            let _ = self.journal.write(&entry);
            out.push(entry.progress);
        }
        out
    }

    /// Put back a power-plan cap a dead process left on: the newest probe crumb logs (the last two weeks) are read for a `POWERCAP set` line with
    /// nothing after it that undid it. The value is only changed while it is still the one the cap set. The outcome is appended to the log as a
    /// crumb line (so a log is never acted on twice, unless the attempt failed). Returns each log it found one in, with a sentence on what
    /// happened. Skipped while a run is active (its cap is its own).
    pub fn recover_power_cap(&self) -> Vec<(std::path::PathBuf, String)> {
        use std::io::Write;
        let mut out = Vec::new();
        if self.active_run().is_some() {
            return out;
        }
        let Ok(rd) = std::fs::read_dir(self.cfg.runs_dir("probe")) else { return out };
        let now = std::time::SystemTime::now();
        let mut logs: Vec<(std::time::SystemTime, std::path::PathBuf)> = rd
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
            .filter_map(|e| {
                let m = e.metadata().ok()?.modified().ok()?;
                (now.duration_since(m).unwrap_or_default() < Duration::from_secs(14 * 24 * 3600)).then(|| (m, e.path()))
            })
            .collect();
        logs.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, path) in logs.into_iter().take(10) {
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Some(pending) = crate::power::pending_cap_in_log(&String::from_utf8_lossy(&bytes)) else { continue };
            let (res, line) = crate::power::recover_cap(&*self.power, &pending);
            if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&path) {
                let _ = write!(f, "{} {}{}", crate::util::crumb_clock(), line, "\r\n");
                let _ = f.sync_all();
            }
            let what = match res {
                Ok(crate::power::CapRestore::Restored) => format!("the maximum processor state is back at {} %", pending.original),
                Ok(crate::power::CapRestore::Left { now_pct }) => format!("left at {now_pct} % (not the cap's value any more)"),
                Ok(crate::power::CapRestore::Unchanged) => "nothing to put back".to_string(),
                Err(e) => format!("NOT put back: {e}"),
            };
            out.push((path, what));
        }
        out
    }
}
