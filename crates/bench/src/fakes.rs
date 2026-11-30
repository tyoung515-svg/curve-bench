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
    Reading { id: id.into(), label: id.into(), group: "fake".into(), unit: unit.into(), value, core }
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
