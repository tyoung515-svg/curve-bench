//! The running benchd: backends, sensor service, run gate, client sessions, and the background tasks that tie them together.

use crate::backends::*;
use crate::limits;
use crate::rpc::{notification_line, RpcFail};
use crate::runs::{ActiveRun, ApprovalStore, RunGate};
use crate::sensors::{SensorService, StatsStore, STATS_PERSIST_EVERY};
use crate::paths::DataDir;
use crate::status::{self, ReportGap, StatusBoard, StatusInputs};
use crate::util;
use cb_types::{BridgeStatusReport, Event, EventKind, Level, LedgerRow, RunProgress, RunState, Snapshot, StatusComponent, StatusResult, SystemInfo};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch, Notify};

/// How long shutdown waits for a run in progress to stop and be recorded.
pub const SHUTDOWN_RUN_WAIT: Duration = Duration::from_secs(8);

/// `data.probe` of a core-probe run's ledger row (passed, failed or stopped): the contract object (`secs_per_core`, `load`, `profile`, `cores`) taken out
/// of the run's result, which also carries the usual run keys. `None` for any other test, for a probe still running, and for a
/// result that is not shaped like a probe (so a stand-in runner's `{"fake": true}` adds nothing).
pub fn probe_of(p: &RunProgress) -> Option<serde_json::Value> {
    // A failed or stopped probe keeps the per-core lines it gathered (a WHEA mid-probe is when they matter most); only a probe
    // still running has none to keep. Readers that score a probe take passed runs only (`data.result == "pass"`).
    if p.test != "probe" || p.state == RunState::Running {
        return None;
    }
    let parsed: cb_types::ProbeResult = serde_json::from_value(p.result.clone()?).ok()?;
    serde_json::to_value(parsed).ok()
}

/// What [`run_context`] adds to a run row.
#[derive(Debug, Clone, PartialEq)]
pub struct RunContext {
    /// The profile NAME the run is tagged with: a tag that is a revision's row id (`C12-r2`) becomes the name it stands for (`C12`).
    pub profile: Option<String>,
    /// The memory boot (`M0`, `M1`...) in effect when the run started, from the memory timeline.
    pub mem_boot: Option<String>,
    /// `{status: "match" | "differs" | "unknown", profile_row, compared, diffs: [{core, profile, live}], reason?}`.
    pub co_check: serde_json::Value,
}

/// The run-row context: the profile name, the memory boot in effect at `at`, and the live CO (read at run start) against the CO of the
/// profile row that put the tagged name in effect. Pure, so it is tested without a ledger.
pub fn run_context(profiles: &[LedgerRow], tagged: Option<&str>, at: chrono::DateTime<chrono::Utc>, live: Option<&serde_json::Value>) -> RunContext {
    // a tag naming a row id whose profile name differs ("C12-r2" -> "C12")
    let profile = tagged.map(|t| {
        profiles
            .iter()
            .find(|r| r.id == t)
            .map(cb_ledger::profile_name)
            .unwrap_or_else(|| t.to_string())
    });
    let mem_tl: Vec<_> = {
        let mut v: Vec<_> = profiles.iter().filter_map(cb_ledger::memory_effective).collect();
        v.sort_by_key(|(t, _)| *t);
        v
    };
    let mem_boot = cb_ledger::in_effect_at(&mem_tl, at);

    let unknown = |reason: String, row: Option<&str>| json!({ "status": "unknown", "profile_row": row, "compared": 0, "diffs": [], "reason": reason });
    let co_check = match profile.as_deref() {
        None => unknown("the run has no profile tag".into(), None),
        Some(name) => {
            // the row that put this name in effect most recently by the run's start; else the newest row with the name
            let named: Vec<&LedgerRow> = profiles.iter().filter(|r| r.kind == "profile" && !cb_ledger::is_memory(r) && cb_ledger::profile_name(r) == name).collect();
            let row = named
                .iter()
                .filter_map(|r| cb_ledger::profile_effective(r).filter(|(t, _)| *t <= at).map(|(t, _)| (t, *r)))
                .max_by_key(|(t, _)| *t)
                .map(|(_, r)| r)
                .or_else(|| named.iter().max_by_key(|r| cb_ledger::parse_ts(&r.ts).ok()).copied());
            let live_co: Option<Vec<i64>> = live.and_then(|l| l.get("co")).and_then(|c| c.as_array()).and_then(|a| a.iter().map(|v| v.as_i64()).collect());
            match (row, live_co) {
                (None, _) => unknown(format!("no profile row named {name}"), None),
                (Some(r), None) => {
                    let why = live.and_then(|l| l.get("co_reason")).and_then(|v| v.as_str()).unwrap_or("no live CO was read at run start");
                    unknown(why.to_string(), Some(&r.id))
                }
                (Some(r), Some(live_co)) => match r.data.get("co").and_then(|c| c.as_array()) {
                    None => unknown(format!("profile row {} has no CO", r.id), Some(&r.id)),
                    Some(pco) => {
                        let mut diffs = vec![];
                        let mut compared = 0;
                        for (core, want) in pco.iter().enumerate() {
                            let (Some(want), Some(got)) = (want.as_i64(), live_co.get(core)) else { continue };
                            compared += 1;
                            if want != *got {
                                diffs.push(json!({ "core": core, "profile": want, "live": got }));
                            }
                        }
                        if compared == 0 {
                            unknown(format!("profile row {} has no per-core CO values to compare", r.id), Some(&r.id))
                        } else if pco.len() != live_co.len() {
                            json!({ "status": "differs", "profile_row": r.id, "compared": compared, "diffs": diffs,
                                    "reason": format!("the profile has {} CO values, the chip reported {}", pco.len(), live_co.len()) })
                        } else {
                            json!({ "status": if diffs.is_empty() { "match" } else { "differs" }, "profile_row": r.id, "compared": compared, "diffs": diffs })
                        }
                    }
                },
            }
        }
    };
    RunContext { profile, mem_boot, co_check }
}

/// `data.summary` of an overnight soak's ledger row: the contract object (`SoakSummary`) taken out of the run's result (`result.soak`), for
/// a soak that ended in any way (passed, stopped, failed). `None` for any other test and for a result that is not shaped like one.
pub fn soak_of(p: &RunProgress) -> Option<serde_json::Value> {
    if !limits::SOAK_TESTS.contains(&p.test.as_str()) || p.state == RunState::Running {
        return None;
    }
    let parsed: cb_types::SoakSummary = serde_json::from_value(p.result.as_ref()?.get("soak")?.clone()).ok()?;
    serde_json::to_value(parsed).ok()
}

// ====================================================================================================
// Config
// ====================================================================================================

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub data_dir: DataDir,
    /// Poll rate when nobody asks for faster (CONTRACTS default 1000 ms). Stats accumulate at this rate with no client connected.
    pub default_poll: Duration,
    pub stats_persist_every: Duration,
    /// How often the run deadline backstop looks at the active run.
    pub watchdog_tick: Duration,
    /// Write stats.json / recipe-approvals.json. Off only in unit tests that must not touch disk.
    pub persist: bool,
    /// Append finished runs to the ledger. Off when the runner is a stand-in (`--fake-bench` beside a real ledger): the
    /// ledger is append-only and a pretend run must never become a permanent row.
    pub record_runs: bool,
    /// Merge `disk.<n>.*` readings from the OS disk counters (Windows PDH) into the sensor snapshots. Off by default so tests and
    /// `--fake` (whose fixture already carries disk readings) never read this machine's counters.
    pub disk_counters: bool,
    /// Read the OS GPU memory counters for `gpu.memory` (Windows PDH, only while a client asks, at most every 5 s). Off by default for the same reason.
    pub gpu_counters: bool,
    /// How often the status lamps are re-checked (and pushed to `status.subscribe` clients when something changed).
    pub status_tick: Duration,
}

impl DaemonConfig {
    pub fn new(data_dir: DataDir) -> Self {
        DaemonConfig {
            data_dir,
            default_poll: Duration::from_millis(limits::DEFAULT_SENSOR_INTERVAL_MS),
            stats_persist_every: STATS_PERSIST_EVERY,
            watchdog_tick: Duration::from_secs(5),
            persist: true,
            record_runs: true,
            disk_counters: false,
            gpu_counters: false,
            status_tick: Duration::from_secs(2),
        }
    }
}

// ====================================================================================================
// Sessions and fan-out
// ====================================================================================================

struct SensorSub {
    interval: Duration,
    last_sent: Option<Instant>,
}

/// One connected client.
pub struct Session {
    pub id: u64,
    out: mpsc::Sender<String>,
    sensor_sub: Mutex<Option<SensorSub>>,
    events_sub: AtomicBool,
    status_sub: AtomicBool,
}

impl Session {
    pub fn new(id: u64, out: mpsc::Sender<String>) -> Arc<Session> {
        Arc::new(Session { id, out, sensor_sub: Mutex::new(None), events_sub: AtomicBool::new(false), status_sub: AtomicBool::new(false) })
    }
    /// Queue a notification. A client that does not read is dropped from the queue rather than allowed to stall benchd.
    pub fn try_send(&self, line: String) -> bool {
        self.out.try_send(line).is_ok()
    }
    pub async fn send(&self, line: String) -> bool {
        self.out.send(line).await.is_ok()
    }
    pub fn subscribe_sensors(&self, interval: Duration) {
        *self.sensor_sub.lock().unwrap() = Some(SensorSub { interval, last_sent: None });
    }
    pub fn subscribe_events(&self) {
        self.events_sub.store(true, Ordering::SeqCst);
    }
    pub fn subscribe_status(&self) {
        self.status_sub.store(true, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub struct Hub {
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
    next_id: AtomicU64,
    /// Fired when a subscription changes the poll rate.
    pub interval_changed: Notify,
}

impl Hub {
    pub fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub fn add(&self, s: Arc<Session>) {
        self.sessions.lock().unwrap().insert(s.id, s);
    }
    pub fn remove(&self, id: u64) {
        self.sessions.lock().unwrap().remove(&id);
        self.interval_changed.notify_one();
    }
    pub fn count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }
    fn all(&self) -> Vec<Arc<Session>> {
        self.sessions.lock().unwrap().values().cloned().collect()
    }
    /// The fastest interval any client asked for.
    pub fn min_sensor_interval(&self) -> Option<Duration> {
        self.all().iter().filter_map(|s| s.sensor_sub.lock().unwrap().as_ref().map(|x| x.interval)).min()
    }
    /// Send `sensors.update` to every subscriber whose own interval has elapsed.
    pub fn broadcast_sensors(&self, snap: &Snapshot) {
        let line = notification_line("sensors.update", snap);
        for s in self.all() {
            let mut sub = s.sensor_sub.lock().unwrap();
            if let Some(sub) = sub.as_mut() {
                // 25 ms of slack so a client asking for 250 ms is not served every second tick by jitter.
                let due = sub.last_sent.is_none_or(|t| t.elapsed() + Duration::from_millis(25) >= sub.interval);
                if due {
                    sub.last_sent = Some(Instant::now());
                    s.try_send(line.clone());
                }
            }
        }
    }
    pub fn broadcast_event(&self, e: &Event) {
        let line = notification_line("events.new", e);
        for s in self.all() {
            if s.events_sub.load(Ordering::SeqCst) {
                s.try_send(line.clone());
            }
        }
    }
    /// `status.update` goes to the clients that called `status.subscribe`.
    pub fn broadcast_status(&self, r: &StatusResult) {
        let line = notification_line("status.update", r);
        for s in self.all() {
            if s.status_sub.load(Ordering::SeqCst) {
                s.try_send(line.clone());
            }
        }
    }
    /// `bench.progress` goes to every connected client (the app may have restarted since it started the run).
    pub fn broadcast_progress(&self, p: &RunProgress) {
        let line = notification_line("bench.progress", p);
        for s in self.all() {
            s.try_send(line.clone());
        }
    }
}

// ====================================================================================================
// Daemon
// ====================================================================================================

/// Run a blocking backend call on the blocking pool.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, RpcFail> {
    tokio::task::spawn_blocking(f).await.map_err(|e| RpcFail::internal(format!("backend task failed: {e}")))
}

pub struct Daemon {
    pub cfg: DaemonConfig,
    pub backends: Backends,
    pub sensors: Arc<SensorService>,
    /// Per-process GPU memory for `gpu.memory` (see [`crate::gpumem`]).
    pub gpu_mem: crate::gpumem::GpuMemService,
    pub gate: RunGate,
    pub approvals: ApprovalStore,
    pub hub: Hub,
    sysinfo: tokio::sync::Mutex<Option<SystemInfo>>,
    /// The raw answer of the last bridge `probe` (the SMU status strings behind the caps, used for `*_reason` text).
    pub last_probe: Mutex<Option<serde_json::Value>>,
    /// Events benchd raised itself (bridge down). Merged into `events.list`.
    local_events: Mutex<VecDeque<Event>>,
    /// The connection lamps: the last answer of `gather_status`, with `since`.
    pub status: StatusBoard,
    /// One status check at a time (the loop and `status.get {refresh}` would otherwise ask the bridge twice for one answer).
    status_lock: tokio::sync::Mutex<()>,
    /// When the status loop last tried to complete the cached `system.info` probe (it retries at most every 15 s).
    probe_tried: Mutex<Option<Instant>>,
    shutdown_tx: watch::Sender<bool>,
    /// Progress reports being handled right now (a terminal one writes its ledger row). Shutdown waits for it to reach 0.
    handling: AtomicUsize,
}

impl Daemon {
    pub fn new(cfg: DaemonConfig, backends: Backends) -> Arc<Daemon> {
        let stats = if cfg.persist { StatsStore::load(&cfg.data_dir.stats()) } else { StatsStore::new() };
        let approvals = if cfg.persist { ApprovalStore::load(cfg.data_dir.recipe_approvals()) } else { ApprovalStore::in_memory() };
        let mut sensors = SensorService::new(backends.bridge.clone(), stats);
        if cfg.disk_counters {
            match crate::disk::default_source() {
                Some(src) => sensors = sensors.with_disk_source(src),
                None => log_info!("disk counters: not available on this OS yet; no disk.* readings"),
            }
        }
        let gpu_mem = crate::gpumem::GpuMemService::new(if cfg.gpu_counters { crate::gpumem::GpuMemService::default_source() } else { None });
        let (shutdown_tx, _rx) = watch::channel(false);
        Arc::new(Daemon {
            sensors: Arc::new(sensors),
            gpu_mem,
            cfg,
            backends,
            gate: RunGate::new(),
            approvals,
            hub: Hub::default(),
            sysinfo: tokio::sync::Mutex::new(None),
            last_probe: Mutex::new(None),
            local_events: Mutex::new(VecDeque::new()),
            status: StatusBoard::new(),
            status_lock: tokio::sync::Mutex::new(()),
            probe_tried: Mutex::new(None),
            shutdown_tx,
            handling: AtomicUsize::new(0),
        })
    }

    pub fn shutdown_requested(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// A receiver that resolves when `shutdown()` is called.
    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Spawn the background tasks. Call once, inside the runtime.
    pub fn start(self: &Arc<Self>) {
        // Live events from the source, and the ones benchd raises itself, go to subscribed clients.
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
        {
            let tx = ev_tx.clone();
            self.backends.events.subscribe(Arc::new(move |e| {
                let _ = tx.send(e);
            }));
        }
        let d = self.clone();
        tokio::spawn(async move {
            while let Some(e) = ev_rx.recv().await {
                d.hub.broadcast_event(&e);
            }
        });

        // The runner reads sensors from the poller below, not from the bridge itself. A snapshot older than two poll periods
        // (at least 2 s) is "no sensors": a stuck poller must not look like live readings in a crumb, and a built-in run that
        // has no fresh Tctl for 5 s is aborted by the runner (`sensors_lost`).
        {
            let sensors = self.sensors.clone();
            let max_age = (self.cfg.default_poll * 2).max(crate::bench_real::MIN_SENSOR_MAX_AGE);
            self.backends.bench.set_sensor_source(Arc::new(move || sensors.latest_snapshot(max_age)));
        }

        // Run progress from the runner.
        let (pr_tx, mut pr_rx) = mpsc::unbounded_channel::<RunProgress>();
        self.backends.bench.set_progress_sink(Arc::new(move |p| {
            let _ = pr_tx.send(p);
        }));
        let d = self.clone();
        tokio::spawn(async move {
            while let Some(p) = pr_rx.recv().await {
                d.handle_progress(p).await;
            }
        });

        // Bridge notices (restart, down).
        if let Some(mut notices) = self.backends.bridge.take_notices() {
            let d = self.clone();
            tokio::spawn(async move {
                while let Some(n) = notices.recv().await {
                    d.handle_bridge_notice(n).await;
                }
            });
        }

        // Sensor poller.
        let d = self.clone();
        tokio::spawn(async move { d.poll_loop().await });

        // Stats persistence.
        if self.cfg.persist {
            let d = self.clone();
            tokio::spawn(async move {
                let mut rx = d.shutdown_signal();
                let mut tick = tokio::time::interval(d.cfg.stats_persist_every);
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = tick.tick() => {
                            if let Err(e) = d.sensors.stats.persist(&d.cfg.data_dir.stats(), false) {
                                log_warn!("could not write stats.json: {e}");
                            }
                        }
                        _ = rx.changed() => break,
                    }
                }
            });
        }

        // Run deadline backstop.
        let d = self.clone();
        tokio::spawn(async move { d.watchdog_loop().await });

        // The connection lamps.
        let d = self.clone();
        tokio::spawn(async move { d.status_loop().await });
    }

    /// Stop background work, write the stats, stop the bridge.
    pub async fn shutdown(&self) {
        self.stop_active_run().await;
        let _ = self.shutdown_tx.send(true);
        if self.cfg.persist {
            match self.sensors.stats.persist(&self.cfg.data_dir.stats(), true) {
                Ok(_) => log_info!("stats saved"),
                Err(e) => log_warn!("could not write stats.json at shutdown: {e}"),
            }
        }
        self.backends.bridge.shutdown().await;
    }

    /// A run in progress is stopped, not abandoned: the runner writes `stopped` and benchd writes its ledger row, instead of the next
    /// start finding a run still marked running and recording it as interrupted. Waits at most [`SHUTDOWN_RUN_WAIT`]; a run that
    /// does not stop in time is left for crash recovery (the process exit ends its load and kills its tool in any case).
    async fn stop_active_run(&self) {
        let Some(run_id) = self.gate.active().and_then(|a| a.run_id) else { return };
        log_info!("shutting down: stopping run {run_id}");
        let (bench, rid) = (self.backends.bench.clone(), run_id.clone());
        if let Ok(Err(e)) = blocking(move || bench.stop(&rid)).await {
            log_warn!("runner could not stop {run_id}: {e}");
        }
        let end = Instant::now() + SHUTDOWN_RUN_WAIT;
        while (self.gate.is_active(&run_id) || self.handling.load(Ordering::SeqCst) > 0) && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if self.gate.is_active(&run_id) {
            log_warn!("run {run_id} did not stop within {} s; the next start will record it as interrupted", SHUTDOWN_RUN_WAIT.as_secs());
        }
    }

    // ---------- sensors ----------

    async fn poll_loop(self: Arc<Self>) {
        let mut rx = self.shutdown_signal();
        let mut failing = false; // log a failure once, and the recovery, not every 5 seconds
        loop {
            let want = self.hub.min_sensor_interval().map_or(self.cfg.default_poll, |m| m.min(self.cfg.default_poll));
            match self.sensors.poll().await {
                Ok(snap) => {
                    if failing {
                        log_info!("sensor polling recovered");
                        failing = false;
                    }
                    self.hub.broadcast_sensors(&snap);
                }
                Err(BridgeError::NotAllowed(_)) | Err(BridgeError::Command { .. }) => {}
                Err(e) => {
                    if self.backends.bridge.status() == BridgeStatus::NotApplicable {
                        // No bridge on this platform: nothing to poll, check back rarely.
                        tokio::select! { _ = tokio::time::sleep(Duration::from_secs(30)) => {}, _ = rx.changed() => return }
                        continue;
                    }
                    if !failing {
                        log_warn!("sensor poll failed: {e}");
                        failing = true;
                    }
                    // Do not hammer a dead bridge.
                    tokio::select! { _ = tokio::time::sleep(Duration::from_secs(5)) => {}, _ = rx.changed() => return }
                    continue;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(want) => {}
                _ = self.hub.interval_changed.notified() => {}
                _ = rx.changed() => return,
            }
        }
    }

    // ---------- status lamps ----------

    async fn status_loop(self: Arc<Self>) {
        let mut rx = self.shutdown_signal();
        loop {
            self.refresh_status().await;
            tokio::select! {
                _ = tokio::time::sleep(self.cfg.status_tick) => {}
                _ = rx.changed() => return,
            }
        }
    }

    /// Check everything now, store the answer, and push it to `status.subscribe` clients when anything changed.
    pub async fn refresh_status(&self) -> Vec<StatusComponent> {
        let _one_at_a_time = self.status_lock.lock().await;
        let fresh = self.gather_status().await;
        let (list, changed) = self.status.update(fresh, &util::now_ts());
        if changed {
            self.hub.broadcast_status(&StatusResult { components: list.clone() });
        }
        list
    }

    /// The cached `system.info` when it is complete; `None` while it is not, or while another task is building it.
    fn cached_system_info(&self) -> Option<SystemInfo> {
        self.sysinfo.try_lock().ok().and_then(|g| g.clone())
    }

    /// Ask for what the lamps show. Reads only: the bridge's `status`, the supervisor's health, the cached probe, the event watch and the BIOS reader.
    async fn gather_status(&self) -> Vec<StatusComponent> {
        let bridge = self.backends.bridge.clone();
        let mut health = bridge.health();
        let report = if matches!(health.status, BridgeStatus::NotApplicable) || health.gave_up {
            Err(ReportGap::BridgeNotUp)
        } else {
            match bridge.call(BridgeCmd::Status, serde_json::json!({})).await {
                Ok(v) => serde_json::from_value::<BridgeStatusReport>(v).map_err(|e| ReportGap::Unreadable(e.to_string())),
                Err(BridgeError::Command { error, .. }) if error == "refused" => Err(ReportGap::TooOld),
                Err(BridgeError::Command { error, .. }) => Err(ReportGap::Unreadable(error)),
                Err(_) => Err(ReportGap::BridgeNotUp),
            }
        };
        health = bridge.health(); // the call may have waited out a restart

        // The capabilities come from the cached probe. If it is not complete yet (the bridge was slow or restarted), try to finish it, at most every 15 s.
        let mut info = self.cached_system_info();
        if info.is_none() && health.status == BridgeStatus::Up {
            let due = {
                let mut t = self.probe_tried.lock().unwrap();
                let due = t.is_none_or(|at| at.elapsed() >= Duration::from_secs(15));
                if due {
                    *t = Some(Instant::now());
                }
                due
            };
            if due {
                let _ = tokio::time::timeout(Duration::from_secs(8), self.system_info()).await;
                info = self.cached_system_info();
            }
        }
        let (caps, smu_version) = match info {
            Some(i) => (Some(i.caps), i.smu_version),
            None => (None, None),
        };
        let events = self.backends.events.health();
        let bios_reader = self.backends.bios.clone();
        let bios = blocking(move || bios_reader.health()).await.unwrap_or_default();
        status::compute(&StatusInputs { bridge: health, report, caps, smu_version, events, bios })
    }

    // ---------- system.info ----------

    /// SystemInfo with caps probed from the bridge (a capability is true only when the SMU status was OK). The probe result is
    /// cached; `bridge` is always live. A failed probe is not cached, so the next call tries again.
    pub async fn system_info(&self) -> SystemInfo {
        let mut cache = self.sysinfo.lock().await;
        if cache.is_none() {
            let (info, complete) = crate::sysinfo::build(self).await;
            // the core probe needs the CCD count; the bridge's hello is where it comes from, so tell the runner as soon as it is known
            if info.cpu.ccds > 0 {
                self.backends.bench.set_cpu_ccds(info.cpu.ccds);
            }
            if complete {
                *cache = Some(info.clone());
            }
            let mut out = info;
            out.bridge = self.backends.bridge.status().as_str().to_string();
            return out;
        }
        let mut out = cache.clone().expect("checked");
        out.bridge = self.backends.bridge.status().as_str().to_string();
        out
    }

    pub async fn invalidate_system_info(&self) {
        *self.sysinfo.lock().await = None;
    }

    // ---------- events ----------

    pub fn local_events_since(&self, since: Option<&str>, include: bool) -> Vec<Event> {
        if !include {
            return vec![];
        }
        let cutoff = since.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        self.local_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| match (&cutoff, chrono::DateTime::parse_from_rfc3339(&e.ts)) {
                (Some(c), Ok(t)) => t >= *c,
                _ => true,
            })
            .cloned()
            .collect()
    }

    /// An event benchd raises itself: remembered for `events.list`, pushed to subscribers, appended to the ledger.
    pub async fn raise_event(&self, mut e: Event) {
        if e.profile.is_none() {
            // Same tag the event source gives events from the log: the profile in effect now (null when the ledger has none).
            let ledger = self.backends.ledger.clone();
            e.profile = blocking(move || ledger.latest_profile()).await.ok().and_then(|r| r.ok()).flatten();
        }
        {
            let mut q = self.local_events.lock().unwrap();
            if q.len() >= 1000 {
                q.pop_front();
            }
            q.push_back(e.clone());
        }
        self.hub.broadcast_event(&e);
        let row = LedgerRow { id: e.id.clone(), kind: "event".into(), ts: e.ts.clone(), profile: e.profile.clone(), data: serde_json::to_value(&e).unwrap_or_default() };
        let ledger = self.backends.ledger.clone();
        match blocking(move || ledger.append(row)).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => log_warn!("could not append {} to the ledger: {err}", e.id),
            Err(err) => log_warn!("ledger append task failed: {}", err.message),
        }
    }

    async fn handle_bridge_notice(&self, n: BridgeNotice) {
        let (level, title, detail) = match &n {
            BridgeNotice::Restarted => (Level::Warn, "cb-bridge exited and was restarted".to_string(), "Sensor and tune reads continue; capabilities were probed again.".to_string()),
            BridgeNotice::Down(why) => (
                Level::Fail,
                "cb-bridge is down".to_string(),
                format!("The bridge failed again after its one restart ({why}). Sensors and tune reads are unavailable until benchd restarts."),
            ),
        };
        if matches!(n, BridgeNotice::Restarted) {
            self.invalidate_system_info().await;
        }
        self.raise_event(Event {
            id: util::new_id("ev-bridge"),
            ts: util::now_ts(),
            level,
            kind: EventKind::BridgeDown,
            title,
            core: None,
            cpu: None,
            bank: None,
            bank_name: None,
            status: None,
            detail,
            profile: None,
            source: "benchd/bridge".into(),
        })
        .await;
    }

    // ---------- bench runs ----------

    /// A progress report from the runner (or synthesized by the watchdog): free the gate, record the run, tell the clients.
    pub async fn handle_progress(&self, p: RunProgress) {
        self.handling.fetch_add(1, Ordering::SeqCst);
        let finished = self.gate.on_progress(&p);
        self.hub.broadcast_progress(&p);
        if let Some(done) = finished {
            self.record_run(&done, &p).await;
        }
        self.handling.fetch_sub(1, Ordering::SeqCst);
    }

    /// The name the old ledgers use for a run: the test's display name ("Catch test"); the test id stays next to it.
    async fn run_display_name(&self, test: &str) -> String {
        let (bench, id) = (self.backends.bench.clone(), test.to_string());
        match blocking(move || bench.tests()).await {
            Ok(Ok(list)) => list
                .builtin
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.name.clone())
                .or_else(|| list.recipes.iter().find(|r| r.id == id).map(|r| r.tool.clone()))
                .unwrap_or(id),
            _ => id,
        }
    }

    async fn append_run_row(&self, row: LedgerRow, run_id: &str, result: &str) {
        let ledger = self.backends.ledger.clone();
        match blocking(move || ledger.append(row)).await {
            Ok(Ok(id)) => log_info!("run {run_id} ({result}) recorded in the ledger as {id}"),
            Ok(Err(e)) => log_error!("could not record run {run_id} in the ledger: {e}"),
            Err(e) => log_error!("ledger task failed for run {run_id}: {}", e.message),
        }
    }

    /// Every finished run goes into the ledger with the profile it ran on. This is the only place a run that ends while
    /// benchd is up is written: the row id is `run-<run_id>`, so even a second call could not add a second row.
    async fn record_run(&self, done: &ActiveRun, p: &RunProgress) {
        if !self.cfg.record_runs {
            log_info!("run {} finished ({:?}); not written to the ledger because the runner is a stand-in", p.run_id, p.state);
            return;
        }
        let result = match p.state {
            RunState::Passed => "pass",
            RunState::Failed => "fail",
            RunState::Stopped => "stopped",
            RunState::Running => return,
        };
        let bench_name = self.run_display_name(&p.test).await;
        let mut data = json!({
            "bench": bench_name, "test": p.test, "result": result, "run_id": p.run_id, "started": p.started, "ended": p.ended,
            "note": p.crumb, "detail": p.result,
        });
        if let Some(probe) = probe_of(p) {
            data["probe"] = probe;
        }
        if let Some(summary) = soak_of(p) {
            data["summary"] = summary;
        }
        // The profile rows tell the name a tag stands for, the CO the profile asked for, and the memory boot in effect.
        let ledger = self.backends.ledger.clone();
        let profiles = blocking(move || ledger.query(&LedgerQuery { kind: Some("profile".into()), limit: None }))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        let at = chrono::DateTime::parse_from_rfc3339(&p.started).map(|t| t.with_timezone(&chrono::Utc)).unwrap_or_else(|_| chrono::Utc::now());
        let ctx = run_context(&profiles, done.profile.as_deref(), at, done.live_tune.as_ref());
        if let Some(live) = &done.live_tune {
            data["live_tune"] = live.clone();
        }
        data["co_check"] = ctx.co_check;
        data["mem_boot"] = ctx.mem_boot.map(serde_json::Value::from).unwrap_or(serde_json::Value::Null);
        if ctx.profile != done.profile {
            data["profile_tag_given"] = done.profile.clone().map(serde_json::Value::from).unwrap_or(serde_json::Value::Null);
        }
        let row = LedgerRow { id: format!("run-{}", p.run_id), kind: "run".into(), ts: p.ended.clone().unwrap_or_else(util::now_ts), profile: ctx.profile, data };
        self.append_run_row(row, &p.run_id, result).await;
    }

    /// Start-up, before the endpoint is served: ask the runner for runs a crash cut short (the machine froze, lost power or
    /// benchd was killed while a test ran) and write each to the ledger as a failed run. The runner has already closed them
    /// with the last crumb and the reason. Safe to call twice: the runner returns a run once, and the ledger refuses a
    /// second row with the same id.
    pub async fn recover_interrupted_runs(&self) {
        let bench = self.backends.bench.clone();
        let runs = match blocking(move || bench.recover_interrupted()).await {
            Ok(r) => r,
            Err(e) => {
                log_error!("could not check for interrupted runs: {}", e.message);
                return;
            }
        };
        for r in runs {
            self.record_recovered(r).await;
        }
    }

    async fn record_recovered(&self, r: RecoveredRun) {
        let p = r.progress;
        let reason = p.result.as_ref().and_then(|x| x.get("reason")).and_then(|x| x.as_str()).unwrap_or("interrupted").to_string();
        log_warn!("run {} ({}) was cut short ({reason}): {}", p.run_id, p.test, p.crumb);
        // Not guarded by `record_runs`: that switch keeps a stand-in runner's pretend runs out of the ledger, and a run the
        // journal found was started by a real runner in an earlier session. (A stand-in runner returns none.)
        let bench_name = self.run_display_name(&p.test).await;
        // The run did not end when benchd noticed: it ended when the machine (or benchd) died, and the runner only knows the
        // last crumb's clock time, not its date. So `ts` is when the run began and `ended` stays null; the moment it was
        // found is `recovered_at`.
        // What the freeze left: the last crumb says what was running (`note`), `last_crumb_at` is when the machine stopped writing, and
        // `unclean_shutdown_at` the Kernel-Power 41 that went with it. A soak adds its summary, as far as the crumb log knows it.
        let from_result = |k: &str| p.result.as_ref().and_then(|x| x.get(k)).cloned().unwrap_or(serde_json::Value::Null);
        let mut data = json!({
            "bench": bench_name, "test": p.test, "result": "fail", "run_id": p.run_id, "started": p.started, "ended": null,
            "recovered_at": p.ended, "interrupted": true, "reason": reason, "note": p.crumb, "detail": p.result,
            "last_crumb_at": from_result("last_crumb_at"), "unclean_shutdown_at": from_result("unclean_shutdown_at"),
        });
        let mut as_failed = p.clone();
        as_failed.state = RunState::Failed;
        if let Some(summary) = soak_of(&as_failed) {
            data["summary"] = summary;
        }
        let row = LedgerRow { id: format!("run-{}", p.run_id), kind: "run".into(), ts: p.started.clone(), profile: r.profile, data };
        self.append_run_row(row, &p.run_id, "fail, interrupted").await;
    }

    async fn watchdog_loop(self: Arc<Self>) {
        let mut rx = self.shutdown_signal();
        let mut tick = tokio::time::interval(self.cfg.watchdog_tick);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = rx.changed() => return,
            }
            self.enforce_deadline().await;
        }
    }

    /// If the active run is past its deadline, stop it and free the slot. Public so tests can drive it.
    pub async fn enforce_deadline(&self) {
        self.enforce_deadline_at(Instant::now()).await;
    }

    /// `enforce_deadline` with an explicit clock reading (tests move time forward without sleeping).
    pub async fn enforce_deadline_at(&self, now: Instant) {
        let Some(over) = self.gate.expired(now) else { return };
        let Some(run_id) = over.run_id.clone() else { return };
        log_warn!("run {run_id} passed its deadline; stopping it");
        let bench = self.backends.bench.clone();
        let rid = run_id.clone();
        if let Ok(Err(e)) = blocking(move || bench.stop(&rid)).await {
            log_warn!("runner could not stop {run_id}: {e}");
        }
        // The runner normally reports `stopped` on its own and the gate is already free by now. If not, free it ourselves.
        if let Some(done) = self.gate.force_release(&run_id) {
            let last = done.last.clone();
            let p = RunProgress {
                run_id: run_id.clone(),
                test: done.test.clone(),
                state: RunState::Stopped,
                pct: last.as_ref().map_or(0.0, |l| l.pct),
                crumb: "stopped by benchd: the run passed its time limit".into(),
                started: last.as_ref().map_or_else(util::now_ts, |l| l.started.clone()),
                ended: Some(util::now_ts()),
                result: None,
            };
            self.hub.broadcast_progress(&p);
            self.record_run(&done, &p).await;
        }
    }
}

#[cfg(test)]
mod run_row_tests {
    use super::*;

    fn prof(id: &str, ts: &str, profile: Option<&str>, data: serde_json::Value) -> LedgerRow {
        LedgerRow { id: id.into(), kind: "profile".into(), ts: ts.into(), profile: profile.map(String::from), data }
    }

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        cb_ledger::parse_ts(s).unwrap()
    }

    fn co(v: &[i64]) -> serde_json::Value {
        json!(v)
    }

    fn rows() -> Vec<LedgerRow> {
        let c12 = [-26, -24, -27, -27, -27, -27, -27, -27, -22, -23, -23, -22, -25, -25, -23, -23];
        let c12e = [-26, -24, -28, -28, -27, -27, -27, -27, -22, -23, -23, -23, -25, -25, -23, -23];
        vec![
            prof("M0", "2026-11-30T13:00:00+07:00", None, json!({"domain": "memory", "public": {"when_ts": "2026-11-30T13:42:00+07:00"}})),
            prof("C12", "2026-12-01T16:00:00+07:00", None, json!({"status": "draft", "co": co(&c12)})),
            prof("C12-entered", "2026-12-01T17:00:00+07:00", Some("C12"), json!({"status": "testing", "co": co(&c12e)})),
            prof("C12-r2", "2026-12-01T18:30:00+07:00", Some("C12"), json!({"status": "draft", "co": co(&c12e)})),
        ]
    }

    #[test]
    fn a_revision_row_id_tag_becomes_the_profile_name_and_the_memory_boot_is_recorded() {
        let ctx = run_context(&rows(), Some("C12-r2"), at("2026-12-01T18:45:00+07:00"), None);
        assert_eq!(ctx.profile.as_deref(), Some("C12"));
        assert_eq!(ctx.mem_boot.as_deref(), Some("M0"));
        assert_eq!(ctx.co_check["status"], "unknown");
        assert_eq!(ctx.co_check["profile_row"], "C12-entered", "the row that put C12 in effect, not the draft revision");
        // a plain name stays as it is
        assert_eq!(run_context(&rows(), Some("C14"), at("2026-12-01T20:00:00+07:00"), None).profile.as_deref(), Some("C14"));
    }

    #[test]
    fn live_co_is_compared_with_the_profile_in_effect() {
        let same = json!({"co": [-26, -24, -28, -28, -27, -27, -27, -27, -22, -23, -23, -23, -25, -25, -23, -23]});
        let ctx = run_context(&rows(), Some("C12"), at("2026-12-01T18:45:00+07:00"), Some(&same));
        assert_eq!(ctx.co_check["status"], "match");
        assert_eq!(ctx.co_check["compared"], 16);
        // Ryzen Master's Apply resent its own CO: cores 2 and 3 one step deeper
        let other = json!({"co": [-26, -24, -29, -29, -27, -27, -27, -27, -22, -23, -23, -23, -25, -25, -23, -23]});
        let ctx = run_context(&rows(), Some("C12"), at("2026-12-01T18:45:00+07:00"), Some(&other));
        assert_eq!(ctx.co_check["status"], "differs");
        assert_eq!(ctx.co_check["diffs"], json!([{"core": 2, "profile": -28, "live": -29}, {"core": 3, "profile": -28, "live": -29}]));
        // the live read failed: unknown, with the reason it gave
        let failed = json!({"co": null, "co_reason": "Unsupported: the SMU did not report per-core CO read as OK"});
        let ctx = run_context(&rows(), Some("C12"), at("2026-12-01T18:45:00+07:00"), Some(&failed));
        assert_eq!(ctx.co_check["status"], "unknown");
        assert!(ctx.co_check["reason"].as_str().unwrap().starts_with("Unsupported"));
        // no tag at all
        assert_eq!(run_context(&rows(), None, at("2026-12-01T18:45:00+07:00"), Some(&same)).co_check["status"], "unknown");
    }

    #[test]
    fn a_failed_probe_keeps_its_probe_numbers_a_running_one_has_none() {
        let result = json!({"secs_per_core": 8, "load": "1 thread, spin, pinned", "profile": "C12", "cores": [{"core": 1, "samples": 3, "eff_mhz": 5700.0}]});
        let mut p = RunProgress { run_id: "r".into(), test: "probe".into(), state: RunState::Failed, pct: 100.0, crumb: String::new(), started: "2026-12-01T18:00:19+07:00".into(), ended: None, result: Some(result) };
        assert_eq!(probe_of(&p).unwrap()["cores"][0]["core"], 1);
        p.state = RunState::Stopped;
        assert!(probe_of(&p).is_some());
        p.state = RunState::Running;
        assert!(probe_of(&p).is_none());
    }
}
