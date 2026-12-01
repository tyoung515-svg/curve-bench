//! Fake backends for tests, for benchd's dev mode, and for anyone wiring the runner without hardware.

use crate::backends::{ProgressSink, Sensors};
use crate::backends::Events;
use crate::load::{LoadDriver, LoadSpec, LoadStats};
use cb_types::{Event, Reading, RunProgress, Snapshot};
use std::io;
use std::sync::Mutex;

/// Sensors that are not there (bridge down).
pub struct NoSensors;
impl Sensors for NoSensors {
    fn snapshot(&self) -> Option<Snapshot> {
        None
    }
}

/// Settable sensors. `FakeSensors::typical(16)` gives a plausible idle 16-core Ryzen; `set` overrides one id.
pub struct FakeSensors {
    readings: Mutex<Vec<Reading>>,
    /// While true `snapshot()` answers `None` (the bridge went quiet).
    silent: std::sync::atomic::AtomicBool,
    /// Count of snapshot() calls, so tests can see the runner sampling.
    pub calls: std::sync::atomic::AtomicUsize,
}

fn r(id: &str, unit: &str, value: f64, core: Option<u32>) -> Reading {
    Reading { id: id.into(), label: id.into(), group: "fake".into(), unit: unit.into(), value, core, device: None, integrated: None, source: None }
}

impl FakeSensors {
    pub fn new(readings: Vec<Reading>) -> Self {
        FakeSensors { readings: Mutex::new(readings), silent: Default::default(), calls: Default::default() }
    }

    pub fn typical(cores: u32) -> Self {
        let mut v = vec![
            r("cpu.tctl", "C", 50.75, None),
            r("cpu.vcore", "V", 1.1021, None),
            r("cpu.vid", "V", 0.975, None),
            r("cpu.package_power", "W", 40.0, None),
        ];
        for c in 0..cores {
            v.push(r(&format!("cpu.core.{c}.eff_clock"), "MHz", 5444.6, Some(c)));
            v.push(r(&format!("cpu.core.{c}.clock"), "MHz", 5450.0, Some(c)));
        }
        Self::new(v)
    }

    /// Make the source go quiet (`true`: `snapshot()` is `None`) or come back (`false`).
    pub fn set_silent(&self, silent: bool) {
        self.silent.store(silent, std::sync::atomic::Ordering::SeqCst);
    }

    /// Drop a reading (a sensor that disappeared from the snapshot).
    pub fn remove(&self, id: &str) {
        self.readings.lock().unwrap().retain(|x| x.id != id);
    }

    pub fn set(&self, id: &str, value: f64) {
        let mut g = self.readings.lock().unwrap();
        if let Some(x) = g.iter_mut().find(|x| x.id == id) {
            x.value = value;
        } else {
            g.push(r(id, "?", value, None));
        }
    }
}

impl Sensors for FakeSensors {
    fn snapshot(&self) -> Option<Snapshot> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.silent.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        Some(Snapshot { ts: crate::util::now_ts(), readings: self.readings.lock().unwrap().clone() })
    }
}

/// An event log you can add to. `events_since` returns what was pushed, filtered by timestamp.
#[derive(Default)]
pub struct FakeEvents {
    events: Mutex<Vec<Event>>,
}

impl FakeEvents {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push(&self, e: Event) {
        self.events.lock().unwrap().push(e);
    }
}

impl Events for FakeEvents {
    fn events_since(&self, since: &str) -> Vec<Event> {
        self.events.lock().unwrap().iter().filter(|e| crate::util::ts_at_or_after(&e.ts, since)).cloned().collect()
    }
}

/// A WHEA corrected-error event stamped now (or `ts`), for tests.
pub fn whea_event(core: u32, ts: Option<String>) -> Event {
    Event {
        id: format!("whea-{core}-{}", crate::util::file_stamp()),
        ts: ts.unwrap_or_else(crate::util::now_ts),
        level: cb_types::Level::Warn,
        kind: cb_types::EventKind::WheaCorrected,
        title: format!("Corrected machine check (WHEA 47) core {core}"),
        core: Some(core),
        cpu: Some(core * 2),
        bank: Some(0),
        bank_name: Some("LS (load/store)".into()),
        status: Some("0x9C204000000D0175".into()),
        detail: String::new(),
        profile: None,
        source: "fake".into(),
    }
}

/// A Kernel-Power 41 event.
pub fn unclean_shutdown_event(ts: String) -> Event {
    Event {
        id: "kp41".into(),
        ts,
        level: cb_types::Level::Fail,
        kind: cb_types::EventKind::UncleanShutdown,
        title: "The system rebooted without cleanly shutting down first".into(),
        core: None,
        cpu: None,
        bank: None,
        bank_name: None,
        status: None,
        detail: String::new(),
        profile: None,
        source: "fake".into(),
    }
}

/// Progress sink that keeps everything it is sent.
#[derive(Default)]
pub struct CollectSink {
    pub items: Mutex<Vec<RunProgress>>,
}

impl CollectSink {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn all(&self) -> Vec<RunProgress> {
        self.items.lock().unwrap().clone()
    }
}

impl ProgressSink for CollectSink {
    fn emit(&self, p: &RunProgress) {
        self.items.lock().unwrap().push(p.clone());
    }
}

pub struct NullSink;
impl ProgressSink for NullSink {
    fn emit(&self, _p: &RunProgress) {}
}

/// Load driver that runs nothing and records what it was asked to do.
#[derive(Default)]
pub struct FakeLoad {
    pub log: Mutex<Vec<String>>,
    pub specs: Mutex<Vec<LoadSpec>>,
    stats: Mutex<LoadStats>,
    fail_start: Mutex<Option<String>>,
}

impl FakeLoad {
    pub fn new() -> Self {
        Self::default()
    }
    /// Make the next `start` calls fail (as if a thread could not be pinned).
    pub fn fail_starts(&self, why: &str) {
        *self.fail_start.lock().unwrap() = Some(why.to_string());
    }
    /// Pretend the check kernel found `n` mismatches so far.
    pub fn set_mismatches(&self, n: u64) {
        self.stats.lock().unwrap().mismatches = n;
    }
    pub fn starts(&self) -> usize {
        self.specs.lock().unwrap().len()
    }
    pub fn events(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl LoadDriver for FakeLoad {
    fn start(&self, spec: &LoadSpec) -> io::Result<()> {
        if let Some(w) = self.fail_start.lock().unwrap().clone() {
            return Err(io::Error::other(w));
        }
        self.log.lock().unwrap().push(format!("start {:?}", spec.cpus));
        self.specs.lock().unwrap().push(spec.clone());
        Ok(())
    }
    fn stats(&self) -> LoadStats {
        *self.stats.lock().unwrap()
    }
    fn stop(&self) -> LoadStats {
        self.log.lock().unwrap().push("stop".into());
        *self.stats.lock().unwrap()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Power (overnight soaks)

/// Power control that remembers what it was asked: `acquire` / `release` in order, so a test can see that the keep-awake request
/// was made once and let go on every way out of a run.
pub struct FakePower {
    log: std::sync::Arc<Mutex<Vec<String>>>,
    fail: Mutex<Option<String>>,
    plan: Mutex<Option<crate::power::PlanSleep>>,
    idle: Mutex<Option<u64>>,
    /// The fake machine's power plans: (GUID text, AC maximum processor state %). The first one is the active plan. `None` = no such control.
    cpu: Mutex<Option<Vec<(String, u32)>>>,
    cpu_write_fail: Mutex<Option<String>>,
    cpu_write_fail_after: Mutex<Option<usize>>,
    cpu_read_fail: Mutex<Option<String>>,
}

/// The GUID of the fake machine's active plan.
pub const FAKE_PLAN: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";

impl Default for FakePower {
    fn default() -> Self {
        FakePower {
            log: Default::default(),
            fail: Mutex::new(None),
            plan: Mutex::new(None),
            idle: Mutex::new(None),
            cpu: Mutex::new(Some(vec![(FAKE_PLAN.to_string(), 100)])),
            cpu_write_fail: Mutex::new(None),
            cpu_write_fail_after: Mutex::new(None),
            cpu_read_fail: Mutex::new(None),
        }
    }
}

struct FakeGuard(std::sync::Arc<Mutex<Vec<String>>>);
impl crate::power::AwakeGuard for FakeGuard {}
impl Drop for FakeGuard {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("release".into());
    }
}

impl FakePower {
    pub fn new() -> Self {
        Self::default()
    }
    /// The next (and every later) `keep_awake` fails with `why`.
    pub fn fail_with(&self, why: &str) {
        *self.fail.lock().unwrap() = Some(why.to_string());
    }
    /// Plan "Balanced" with this AC sleep timeout in minutes (0 = never).
    pub fn set_plan(&self, ac_sleep_min: u32) {
        *self.plan.lock().unwrap() = Some(crate::power::PlanSleep { plan: Some("Balanced".into()), ac_sleep_secs: ac_sleep_min * 60 });
    }
    pub fn set_idle_secs(&self, secs: Option<u64>) {
        *self.idle.lock().unwrap() = secs;
    }
    /// The active plan's AC maximum processor state is now `pct` (the user set it, or it was so from the start).
    pub fn set_cpu_pct(&self, pct: u32) {
        if let Some(v) = self.cpu.lock().unwrap().as_mut() {
            v[0].1 = pct;
        }
    }
    /// The active plan's AC maximum processor state.
    pub fn cpu_pct(&self) -> Option<u32> {
        self.cpu.lock().unwrap().as_ref().map(|v| v[0].1)
    }
    /// A machine with a second plan that is not active.
    pub fn add_other_plan(&self, guid: &str, pct: u32) {
        if let Some(v) = self.cpu.lock().unwrap().as_mut() {
            v.push((guid.to_string(), pct));
        }
    }
    pub fn plan_pct(&self, guid: &str) -> Option<u32> {
        self.cpu.lock().unwrap().as_ref().and_then(|v| v.iter().find(|(g, _)| g == guid).map(|(_, p)| *p))
    }
    /// A machine with no processor-state control at all.
    pub fn no_cpu_control(&self) {
        *self.cpu.lock().unwrap() = None;
    }
    /// Every write of the maximum processor state fails with `why`.
    pub fn fail_cpu_writes(&self, why: &str) {
        *self.cpu_write_fail.lock().unwrap() = Some(why.to_string());
    }
    /// The first `n` writes work, every later one fails (so the cap goes on and cannot come off).
    pub fn fail_cpu_writes_after(&self, n: usize) {
        *self.cpu_write_fail_after.lock().unwrap() = Some(n);
    }
    pub fn fail_cpu_reads(&self, why: &str) {
        *self.cpu_read_fail.lock().unwrap() = Some(why.to_string());
    }
    /// `cap set <plan> <pct>` entries, in order (the writes the fake received, failed ones included).
    pub fn cap_writes(&self) -> Vec<String> {
        self.log().into_iter().filter(|l| l.starts_with("cap set")).collect()
    }
    /// `acquire: <reason>` and `release` entries, in order.
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    pub fn acquired(&self) -> usize {
        self.log().iter().filter(|l| l.starts_with("acquire")).count()
    }
    pub fn released(&self) -> usize {
        self.log().iter().filter(|l| *l == "release").count()
    }
    /// A request is held right now.
    pub fn held(&self) -> bool {
        self.acquired() > self.released()
    }
}

impl crate::power::Power for FakePower {
    fn keep_awake(&self, reason: &str) -> Result<Box<dyn crate::power::AwakeGuard>, String> {
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        self.log.lock().unwrap().push(format!("acquire: {reason}"));
        Ok(Box::new(FakeGuard(self.log.clone())))
    }
    fn ac_sleep(&self) -> Option<crate::power::PlanSleep> {
        self.plan.lock().unwrap().clone()
    }
    fn user_idle_secs(&self) -> Option<u64> {
        *self.idle.lock().unwrap()
    }
    fn max_cpu_state(&self, plan: Option<&str>) -> Result<crate::power::MaxCpuState, String> {
        if let Some(e) = self.cpu_read_fail.lock().unwrap().clone() {
            return Err(e);
        }
        let g = self.cpu.lock().unwrap();
        let v = g.as_ref().ok_or_else(|| "no processor-state control on this machine".to_string())?;
        let (guid, pct) = match plan {
            None => v[0].clone(),
            Some(p) => v.iter().find(|(g, _)| g == p).cloned().ok_or_else(|| format!("no power plan {p}"))?,
        };
        Ok(crate::power::MaxCpuState { plan: guid, ac_pct: pct })
    }
    fn set_max_cpu_state(&self, plan: &str, ac_pct: u32) -> Result<(), String> {
        let mut log = self.log.lock().unwrap();
        let nth = log.iter().filter(|l| l.starts_with("cap set")).count();
        log.push(format!("cap set {plan} {ac_pct}"));
        if let Some(e) = self.cpu_write_fail.lock().unwrap().clone() {
            return Err(e);
        }
        if self.cpu_write_fail_after.lock().unwrap().is_some_and(|n| nth >= n) {
            return Err("the write was refused".into());
        }
        let mut g = self.cpu.lock().unwrap();
        let v = g.as_mut().ok_or_else(|| "no processor-state control on this machine".to_string())?;
        match v.iter_mut().find(|(g, _)| g == plan) {
            Some(e) => {
                e.1 = ac_pct;
                Ok(())
            }
            None => Err(format!("no power plan {plan}")),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// A tool that is not a process

/// How a scripted tool run ends.
#[derive(Clone, Debug)]
pub enum ScriptEnd {
    /// Writes `CoreCycler finished!` and exits 0.
    Finish,
    /// Writes this line (a fail pattern such as `ERROR: ...`) and keeps running until the engine kills it.
    Error(String),
    /// Writes nothing more and never exits by itself.
    Hang,
}

#[derive(Clone, Debug)]
pub struct ScriptedRun {
    /// How long after the launch the end line appears.
    pub after: std::time::Duration,
    pub end: ScriptEnd,
}

/// A `Spawner` for recipe tests that starts no process at all: each launch gets the next `ScriptedRun` (the last one repeats) and
/// writes its lines to `<cwd>/logs/scripted-<n>.log` as the engine polls it. No external tool, not even a fake one, is run.
pub struct ScriptedSpawner {
    runs: Mutex<std::collections::VecDeque<ScriptedRun>>,
    last: Mutex<Option<ScriptedRun>>,
    launches: std::sync::atomic::AtomicUsize,
    pub killed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl ScriptedSpawner {
    pub fn new(runs: Vec<ScriptedRun>) -> Self {
        ScriptedSpawner { runs: Mutex::new(runs.into()), last: Mutex::new(None), launches: Default::default(), killed: Default::default() }
    }
    pub fn launches(&self) -> usize {
        self.launches.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct ScriptedChild {
    id: u32,
    started: std::time::Instant,
    run: ScriptedRun,
    log: std::path::PathBuf,
    wrote_start: bool,
    wrote_end: bool,
    killed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn append_line(path: &std::path::Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

impl crate::backends::ChildProcess for ScriptedChild {
    fn id(&self) -> u32 {
        self.id
    }
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        if !self.wrote_start {
            self.wrote_start = true;
            append_line(&self.log, "11:59:00 - starting (scripted)");
        }
        if !self.wrote_end && self.started.elapsed() >= self.run.after {
            self.wrote_end = true;
            match &self.run.end {
                ScriptEnd::Finish => append_line(&self.log, "12:17:35 - CoreCycler finished!"),
                ScriptEnd::Error(l) => append_line(&self.log, l),
                ScriptEnd::Hang => {}
            }
        }
        Ok(match (&self.run.end, self.wrote_end) {
            (ScriptEnd::Finish, true) => Some(0),
            _ => None,
        })
    }
    fn kill_tree(&mut self) -> io::Result<()> {
        self.killed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

impl crate::backends::Spawner for ScriptedSpawner {
    fn spawn(&self, launch: &cb_types::Launch) -> io::Result<Box<dyn crate::backends::ChildProcess>> {
        let n = self.launches.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let run = {
            let mut q = self.runs.lock().unwrap();
            let mut last = self.last.lock().unwrap();
            match q.pop_front() {
                Some(r) => {
                    *last = Some(r.clone());
                    r
                }
                None => last.clone().ok_or_else(|| io::Error::other("no scripted run left"))?,
            }
        };
        let dir = std::path::Path::new(&launch.cwd).join("logs");
        std::fs::create_dir_all(&dir)?;
        Ok(Box::new(ScriptedChild {
            id: 40_000 + n as u32,
            started: std::time::Instant::now(),
            run,
            log: dir.join(format!("scripted-{n}.log")),
            wrote_start: false,
            wrote_end: false,
            killed: self.killed.clone(),
        }))
    }
}
