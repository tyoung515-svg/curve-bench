//! The running benchd: backends, sensor service, run gate, client sessions, and the background tasks that tie them together.

use crate::backends::*;
use crate::limits;
use crate::rpc::{notification_line, RpcFail};
use crate::runs::{ActiveRun, ApprovalStore, RunGate};
use crate::sensors::{SensorService, StatsStore, STATS_PERSIST_EVERY};
use crate::paths::DataDir;
use crate::util;
use cb_types::{Event, EventKind, Level, LedgerRow, RunProgress, RunState, Snapshot, SystemInfo};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch, Notify};

/// How long shutdown waits for a run in progress to stop and be recorded.
pub const SHUTDOWN_RUN_WAIT: Duration = Duration::from_secs(8);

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
}

impl Session {
    pub fn new(id: u64, out: mpsc::Sender<String>) -> Arc<Session> {
        Arc::new(Session { id, out, sensor_sub: Mutex::new(None), events_sub: AtomicBool::new(false) })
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
    pub gate: RunGate,
    pub approvals: ApprovalStore,
    pub hub: Hub,
    sysinfo: tokio::sync::Mutex<Option<SystemInfo>>,
    /// The raw answer of the last bridge `probe` (the SMU status strings behind the caps, used for `*_reason` text).
    pub last_probe: Mutex<Option<serde_json::Value>>,
    /// Events benchd raised itself (bridge down). Merged into `events.list`.
    local_events: Mutex<VecDeque<Event>>,
    shutdown_tx: watch::Sender<bool>,
    /// Progress reports being handled right now (a terminal one writes its ledger row). Shutdown waits for it to reach 0.
    handling: AtomicUsize,
}

impl Daemon {
    pub fn new(cfg: DaemonConfig, backends: Backends) -> Arc<Daemon> {
        let stats = if cfg.persist { StatsStore::load(&cfg.data_dir.stats()) } else { StatsStore::new() };
        let approvals = if cfg.persist { ApprovalStore::load(cfg.data_dir.recipe_approvals()) } else { ApprovalStore::in_memory() };
        let (shutdown_tx, _rx) = watch::channel(false);
        Arc::new(Daemon {
            sensors: Arc::new(SensorService::new(backends.bridge.clone(), stats)),
            cfg,
            backends,
            gate: RunGate::new(),
            approvals,
            hub: Hub::default(),
            sysinfo: tokio::sync::Mutex::new(None),
            last_probe: Mutex::new(None),
            local_events: Mutex::new(VecDeque::new()),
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

    // ---------- system.info ----------

    /// SystemInfo with caps probed from the bridge (a capability is true only when the SMU status was OK). The probe result is
    /// cached; `bridge` is always live. A failed probe is not cached, so the next call tries again.
    pub async fn system_info(&self) -> SystemInfo {
        let mut cache = self.sysinfo.lock().await;
        if cache.is_none() {
            let (info, complete) = crate::sysinfo::build(self).await;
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
        let row = LedgerRow {
            id: format!("run-{}", p.run_id),
            kind: "run".into(),
            ts: p.ended.clone().unwrap_or_else(util::now_ts),
            profile: done.profile.clone(),
            data: json!({
                "bench": bench_name, "test": p.test, "result": result, "run_id": p.run_id, "started": p.started, "ended": p.ended,
                "note": p.crumb, "detail": p.result,
            }),
        };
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
        let row = LedgerRow {
            id: format!("run-{}", p.run_id),
            kind: "run".into(),
            ts: p.started.clone(),
            profile: r.profile,
            data: json!({
                "bench": bench_name, "test": p.test, "result": "fail", "run_id": p.run_id, "started": p.started, "ended": null,
                "recovered_at": p.ended, "interrupted": true, "reason": reason, "note": p.crumb, "detail": p.result,
            }),
        };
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
