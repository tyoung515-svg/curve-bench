//! Sensor polling, per-id statistics (min/avg/max/n since start or the last reset) and their persistence.
//!
//! Stats live in benchd, not in the app, so closing and reopening the app keeps them. They are written to
//! `<data dir>/stats.json` every 60 s (and at clean shutdown) and loaded again at start.
//! Readings the contract does not know (unknown id, wrong unit, non-finite value) are dropped here, never forwarded.

use crate::backends::{BridgeCmd, BridgeError, HwBridge};
use crate::disk::{self, DiskSource};
use crate::util;
use cb_types::{Reading, Snapshot, Stat, StatsResult};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the stats file is written.
pub const STATS_PERSIST_EVERY: Duration = Duration::from_secs(60);

// ---------- sensor id table (docs/CONTRACTS.md) ----------

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// DIMM slot like `A2`.
fn dimm_slot(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_uppercase()) && all_digits(c.as_str())
}

/// Fan key like `cpu`, `pump`, `sys1`.
fn fan_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 24 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The unit the contract assigns to a sensor id, or `None` when the id is not in the table.
pub fn expected_unit(id: &str) -> Option<&'static str> {
    let p: Vec<&str> = id.split('.').collect();
    match p.as_slice() {
        ["cpu", "tctl"] => Some("C"),
        ["cpu", "package", "temp"] => Some("C"),
        ["cpu", "core", n, "temp"] if all_digits(n) => Some("C"),
        ["cpu", ccd, "temp"] if ccd.starts_with("ccd") && all_digits(&ccd[3..]) => Some("C"),
        ["cpu", "package_power"] => Some("W"),
        ["cpu", "usage"] => Some("%"),
        ["cpu", "core", n, "usage"] if all_digits(n) => Some("%"),
        ["cpu", "core", n, "clock"] | ["cpu", "core", n, "eff_clock"] if all_digits(n) => Some("MHz"),
        ["cpu", "vcore" | "vid" | "vsoc" | "vmisc" | "vddio"] => Some("V"),
        ["cpu", "core", n, "vid"] if all_digits(n) => Some("V"),
        ["mem", "dimm", slot, "temp"] if dimm_slot(slot) => Some("C"),
        ["mem", "ram", "used" | "total"] => Some("bytes"),
        ["gpu", i, "temp" | "hotspot"] if all_digits(i) => Some("C"),
        ["gpu", i, "power"] if all_digits(i) => Some("W"),
        ["gpu", i, "usage"] if all_digits(i) => Some("%"),
        ["gpu", i, "vram", "used" | "total"] if all_digits(i) => Some("bytes"),
        ["board", "vrm" | "chipset" | "mb", "temp"] => Some("C"),
        ["fan", key, "rpm"] if fan_key(key) => Some("rpm"),
        ["fan", key, "duty"] if fan_key(key) => Some("%"),
        ["drive", i, "temp"] if all_digits(i) => Some("C"),
        // added in 0.2 (monitor detail views)
        ["cpu", "core", n, "power"] if all_digits(n) => Some("W"),
        // added in the 0.2 measurement fix: the less busy of the core's two threads
        ["cpu", "core", n, "usage_min"] if all_digits(n) => Some("%"),
        ["gpu", i, "core_clock" | "mem_clock"] if all_digits(i) => Some("MHz"),
        ["gpu", i, "vcore"] if all_digits(i) => Some("V"),
        ["gpu", i, "mem_temp"] if all_digits(i) => Some("C"),
        ["gpu", i, "fan", k, "rpm"] if all_digits(i) && all_digits(k) => Some("rpm"),
        ["drive", i, "read_total" | "write_total"] if all_digits(i) => Some("bytes"),
        ["disk", n, "read_rate" | "write_rate"] if all_digits(n) => Some("B/s"),
        ["disk", n, "busy"] if all_digits(n) => Some("%"),
        // added with the Memory tab (HWiNFO only): the memory clock, the controller and fabric clocks, the primary timings HWiNFO
        // shows, the DIMMs' PMIC rails and flags, DRAM bandwidth
        ["mem", "mclk" | "uclk" | "fclk"] => Some("MHz"),
        ["mem", "timing", "cl" | "trcd" | "trp" | "tras" | "trc" | "trfc" | "cr"] => Some("clk"),
        ["mem", "dimm", slot, "vdd" | "vddq" | "vpp"] if dimm_slot(slot) => Some("V"),
        ["mem", "dimm", slot, "power"] if dimm_slot(slot) => Some("W"),
        ["mem", "dimm", slot, "pmic_hot" | "pmic_ov" | "pmic_uv"] if dimm_slot(slot) => Some("flag"),
        ["mem", "bw", "read" | "write"] => Some("GB/s"),
        _ => None,
    }
}

/// Why a reading would be dropped, or `None` when it is fine.
pub fn reading_problem(r: &Reading) -> Option<String> {
    if !r.value.is_finite() {
        return Some(format!("{}: value is not a finite number", r.id));
    }
    match expected_unit(&r.id) {
        None => Some(format!("{}: id is not in the contract sensor table", r.id)),
        Some(u) if u != r.unit => Some(format!("{}: unit {:?}, the table says {:?}", r.id, r.unit, u)),
        Some(_) => None,
    }
}

// ---------- statistics ----------

struct StatsInner {
    since: String,
    stats: BTreeMap<String, Stat>,
    dirty: bool,
}

/// Running min/avg/max/n per sensor id.
pub struct StatsStore {
    inner: Mutex<StatsInner>,
}

impl StatsStore {
    pub fn new() -> Self {
        StatsStore { inner: Mutex::new(StatsInner { since: util::now_ts(), stats: BTreeMap::new(), dirty: true }) }
    }

    /// Load `path`; a missing or unreadable file gives a fresh store (a corrupt stats file must never stop the service).
    pub fn load(path: &Path) -> Self {
        let s = StatsStore::new();
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<StatsResult>(&text) {
                Ok(mut r) => {
                    r.stats.retain(|k, v| expected_unit(k).is_some() && v.min.is_finite() && v.avg.is_finite() && v.max.is_finite() && v.n > 0);
                    let mut g = s.inner.lock().unwrap();
                    g.since = r.since;
                    g.stats = r.stats;
                    g.dirty = false;
                }
                Err(e) => log_warn!("stats file {} is unreadable ({e}); starting fresh", path.display()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log_warn!("cannot read stats file {} ({e}); starting fresh", path.display()),
        }
        s
    }

    pub fn record(&self, snap: &Snapshot) {
        let mut g = self.inner.lock().unwrap();
        for r in &snap.readings {
            if !r.value.is_finite() {
                continue;
            }
            let st = g.stats.entry(r.id.clone()).or_insert(Stat { min: r.value, avg: r.value, max: r.value, n: 0 });
            st.n += 1;
            st.min = st.min.min(r.value);
            st.max = st.max.max(r.value);
            st.avg += (r.value - st.avg) / st.n as f64; // running mean: no sum to overflow or lose precision
        }
        g.dirty = true;
    }

    pub fn result(&self) -> StatsResult {
        let g = self.inner.lock().unwrap();
        StatsResult { since: g.since.clone(), stats: g.stats.clone() }
    }

    /// Clear everything and return the new `since`.
    pub fn reset(&self) -> String {
        let mut g = self.inner.lock().unwrap();
        g.since = util::now_ts();
        g.stats.clear();
        g.dirty = true;
        g.since.clone()
    }

    /// Write the file if anything changed since the last write (or `force`).
    pub fn persist(&self, path: &Path, force: bool) -> std::io::Result<bool> {
        let (text, was_dirty) = {
            let g = self.inner.lock().unwrap();
            if !g.dirty && !force {
                return Ok(false);
            }
            (serde_json::to_vec_pretty(&StatsResult { since: g.since.clone(), stats: g.stats.clone() }).expect("stats serialize"), g.dirty)
        };
        util::atomic_write(path, &text)?;
        if was_dirty {
            self.inner.lock().unwrap().dirty = false;
        }
        Ok(true)
    }
}

impl Default for StatsStore {
    fn default() -> Self {
        Self::new()
    }
}

// ---------- polling ----------

pub struct SensorService {
    bridge: Arc<dyn HwBridge>,
    pub stats: StatsStore,
    latest: Mutex<Option<(Instant, Snapshot)>>,
    poll_lock: tokio::sync::Mutex<()>,
    dropped: AtomicU64,
    reported: Mutex<HashSet<String>>,
    /// Where `disk.<n>.*` come from (the Windows PhysicalDisk counters). `None`: no disk readings.
    disk: Option<Arc<dyn DiskSource>>,
    disk_warned: AtomicBool,
}

/// How long one poll waits for the disk counters before it goes on without them. The bridge readings (and the Tctl the bench
/// runner's safety rule watches) must never wait on a slow performance counter.
pub const DISK_SAMPLE_TIMEOUT: Duration = Duration::from_millis(600);

impl SensorService {
    pub fn new(bridge: Arc<dyn HwBridge>, stats: StatsStore) -> Self {
        SensorService {
            bridge,
            stats,
            latest: Mutex::new(None),
            poll_lock: tokio::sync::Mutex::new(()),
            dropped: AtomicU64::new(0),
            reported: Mutex::new(HashSet::new()),
            disk: None,
            disk_warned: AtomicBool::new(false),
        }
    }

    /// Merge `disk.<n>.*` readings from `src` into every snapshot (see [`crate::disk`]).
    pub fn with_disk_source(mut self, src: Arc<dyn DiskSource>) -> Self {
        self.disk = Some(src);
        self
    }

    /// The disk readings for this poll: nothing when there is no source, the source has nothing, it is slow, or it panicked.
    async fn disk_readings(&self) -> Vec<Reading> {
        let Some(src) = self.disk.clone() else { return Vec::new() };
        let task = tokio::task::spawn_blocking(move || src.sample());
        let samples = match tokio::time::timeout(DISK_SAMPLE_TIMEOUT, task).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                if !self.disk_warned.swap(true, Ordering::Relaxed) {
                    log_warn!("disk counters: the sampler failed ({e}); no disk readings this time (logged once)");
                }
                return Vec::new();
            }
            Err(_) => {
                if !self.disk_warned.swap(true, Ordering::Relaxed) {
                    log_warn!("disk counters: no answer within {} ms; no disk readings this time (logged once)", DISK_SAMPLE_TIMEOUT.as_millis());
                }
                return Vec::new();
            }
        };
        disk::readings_from_samples(&samples)
    }

    /// Readings dropped so far for failing the contract table (diagnostics).
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Ask the bridge now, validate, record into the stats and remember as the latest snapshot.
    pub async fn poll(&self) -> Result<Snapshot, BridgeError> {
        let _one_at_a_time = self.poll_lock.lock().await;
        self.poll_held().await
    }

    /// `poll` with `poll_lock` already held by the caller.
    async fn poll_held(&self) -> Result<Snapshot, BridgeError> {
        let raw = self.bridge.call(BridgeCmd::Sensors, serde_json::json!({})).await?;
        let list = raw.get("readings").and_then(|r| r.as_array()).ok_or_else(|| BridgeError::Protocol("sensors answer has no readings array".into()))?;
        let mut readings = Vec::with_capacity(list.len());
        for item in list {
            match serde_json::from_value::<Reading>(item.clone()) {
                Ok(r) => match reading_problem(&r) {
                    None => readings.push(r),
                    Some(why) => self.drop_reading(&r.id, &why),
                },
                Err(e) => self.drop_reading("<unparsable>", &format!("reading does not match the contract shape: {e}")),
            }
        }
        // benchd's own disk readings; they replace a `disk.*` id the bridge might also have sent
        let extra = self.disk_readings().await;
        if !extra.is_empty() {
            readings.retain(|r| !extra.iter().any(|e| e.id == r.id));
            for r in extra {
                match reading_problem(&r) {
                    None => readings.push(r),
                    Some(why) => self.drop_reading(&r.id, &why),
                }
            }
        }
        let snap = Snapshot { ts: util::now_ts(), readings };
        self.stats.record(&snap);
        *self.latest.lock().unwrap() = Some((Instant::now(), snap.clone()));
        Ok(snap)
    }

    fn drop_reading(&self, id: &str, why: &str) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        if self.reported.lock().unwrap().insert(id.to_string()) {
            log_warn!("dropping sensor reading ({why}); logged once per id");
        }
    }

    /// The latest snapshot if it is younger than `max_age`; `None` otherwise. Never polls and never blocks, so a plain
    /// thread (the bench runner's) can call it. A snapshot older than `max_age` is not returned: the poller is stuck or the
    /// bridge is down, and a stale reading must not be taken for a live one.
    pub fn latest_snapshot(&self, max_age: Duration) -> Option<Snapshot> {
        match self.latest.lock().unwrap().as_ref() {
            Some((at, s)) if at.elapsed() <= max_age => Some(s.clone()),
            _ => None,
        }
    }

    /// The latest snapshot if it is younger than `max_age`, else a fresh poll.
    pub async fn snapshot(&self, max_age: Duration) -> Result<Snapshot, BridgeError> {
        if let Some(s) = self.latest_snapshot(max_age) {
            return Ok(s);
        }
        let _one_at_a_time = self.poll_lock.lock().await;
        // A poll that finished while this call waited for the lock (the poll loop's) is fresh. Polling again right after it
        // would give the bridge a gap of a few ms, too short for its counter-based readings (package power, effective clocks,
        // usage), so the snapshot would come back without them.
        if let Some(s) = self.latest_snapshot(max_age) {
            return Ok(s);
        }
        self.poll_held().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reading(id: &str, unit: &str, v: f64) -> Reading {
        Reading { id: id.into(), label: id.into(), group: "g".into(), unit: unit.into(), value: v, core: None, device: None, integrated: None, source: None }
    }

    #[test]
    fn id_table_accepts_the_contract_ids() {
        let ok = [
            ("cpu.tctl", "C"), ("cpu.ccd0.temp", "C"), ("cpu.ccd12.temp", "C"), ("cpu.package_power", "W"), ("cpu.usage", "%"),
            ("cpu.core.3.usage", "%"), ("cpu.core.3.usage_min", "%"), ("cpu.core.15.clock", "MHz"), ("cpu.core.3.eff_clock", "MHz"), ("cpu.vcore", "V"), ("cpu.vid", "V"),
            ("cpu.core.0.vid", "V"), ("cpu.core.15.vid", "V"), ("board.mb.temp", "C"),
            ("cpu.vsoc", "V"), ("cpu.vmisc", "V"), ("cpu.vddio", "V"), ("mem.dimm.A2.temp", "C"), ("mem.ram.used", "bytes"),
            ("mem.ram.total", "bytes"), ("gpu.0.temp", "C"), ("gpu.0.hotspot", "C"), ("gpu.1.power", "W"), ("gpu.0.usage", "%"),
            ("gpu.0.vram.used", "bytes"), ("gpu.0.vram.total", "bytes"), ("board.vrm.temp", "C"), ("board.chipset.temp", "C"),
            ("fan.cpu.rpm", "rpm"), ("fan.pump.duty", "%"), ("fan.sys1.rpm", "rpm"), ("drive.0.temp", "C"),
            // added in 0.2
            ("cpu.core.0.power", "W"), ("cpu.core.3.temp", "C"), ("cpu.package.temp", "C"), ("cpu.core.15.power", "W"), ("gpu.0.core_clock", "MHz"), ("gpu.1.mem_clock", "MHz"),
            ("gpu.0.vcore", "V"), ("gpu.0.mem_temp", "C"), ("gpu.0.fan.1.rpm", "rpm"), ("gpu.0.fan.12.rpm", "rpm"),
            ("drive.0.read_total", "bytes"), ("drive.2.write_total", "bytes"),
            ("disk.0.read_rate", "B/s"), ("disk.3.write_rate", "B/s"), ("disk.0.busy", "%"),
            // Memory tab
            ("mem.mclk", "MHz"), ("mem.uclk", "MHz"), ("mem.fclk", "MHz"), ("mem.timing.cl", "clk"), ("mem.timing.trfc", "clk"),
            ("mem.timing.cr", "clk"), ("mem.dimm.A2.vdd", "V"), ("mem.dimm.B2.vddq", "V"), ("mem.dimm.A2.vpp", "V"),
            ("mem.dimm.B2.power", "W"), ("mem.dimm.A2.pmic_hot", "flag"), ("mem.dimm.B2.pmic_ov", "flag"), ("mem.dimm.B2.pmic_uv", "flag"),
            ("mem.bw.read", "GB/s"), ("mem.bw.write", "GB/s"),
        ];
        for (id, unit) in ok {
            assert_eq!(expected_unit(id), Some(unit), "{id}");
        }
    }

    #[test]
    fn id_table_rejects_everything_else() {
        for id in [
            "", "cpu", "cpu.temp", "cpu.core.x.clock", "cpu.core..clock", "cpu.core.x.temp", "cpu.core.3.temp.x", "cpu.package", "cpu.package.power", "cpu.ccd.temp", "cpu.ccdx.temp", "mem.dimm.a2.temp",
            "mem.dimm.A.temp", "gpu.x.temp", "fan..rpm", "fan.CPU.rpm", "drive.temp", "board.vrm", "cpu.vcore.extra", "cpu.core.3.clock.x",
            "cpu.core.x.vid", "cpu.core..vid", "cpu.core.3.vid.x", "board.mb", "board.mb.rpm",
            // 0.2 ids with a bad number, a missing part or a wrong tail
            "cpu.core.x.power", "cpu.core.3.power.x", "cpu.core.x.usage_min", "cpu.core.3.usage_min.x", "cpu.core.3.usagemin", "gpu.0.fan.rpm", "gpu.0.fan.x.rpm", "gpu.0.fan.1.duty", "gpu.x.core_clock",
            "gpu.0.clock", "drive.0.read_rate", "drive.x.read_total", "disk.read_rate", "disk.x.busy", "disk.0.temp", "disk.0.read_total",
            "disk.0.busy.x", "disk._Total.busy",
            // Memory tab ids with a bad slot or an unknown tail
            "mem.timing.trefi", "mem.timing", "mem.dimm.a2.vdd", "mem.dimm.A.vddq", "mem.dimm.A2.vin", "mem.bw.copy", "mem.clock", "mem.dimm.A2.pmic",
        ] {
            assert_eq!(expected_unit(id), None, "{id:?}");
        }
    }

    #[test]
    fn readings_with_wrong_unit_or_nan_are_problems() {
        assert!(reading_problem(&reading("cpu.tctl", "C", 50.0)).is_none());
        assert!(reading_problem(&reading("cpu.tctl", "W", 50.0)).is_some());
        assert!(reading_problem(&reading("cpu.tctl", "C", f64::NAN)).is_some());
        assert!(reading_problem(&reading("cpu.tctl", "C", f64::INFINITY)).is_some());
        assert!(reading_problem(&reading("mystery", "C", 1.0)).is_some());
    }

    fn snap(vals: &[(&str, f64)]) -> Snapshot {
        Snapshot { ts: "t".into(), readings: vals.iter().map(|(id, v)| reading(id, "C", *v)).collect() }
    }

    #[test]
    fn stats_min_avg_max_n() {
        let s = StatsStore::new();
        for v in [40.0, 60.0, 50.0, 30.0] {
            s.record(&snap(&[("cpu.tctl", v)]));
        }
        let r = s.result();
        let st = r.stats["cpu.tctl"];
        assert_eq!((st.min, st.max, st.n), (30.0, 60.0, 4));
        assert!((st.avg - 45.0).abs() < 1e-9, "{}", st.avg);
    }

    #[test]
    fn stats_ignore_non_finite_values() {
        let s = StatsStore::new();
        s.record(&snap(&[("cpu.tctl", 50.0), ("cpu.ccd0.temp", f64::NAN)]));
        let r = s.result();
        assert!(r.stats.contains_key("cpu.tctl"));
        assert!(!r.stats.contains_key("cpu.ccd0.temp"));
    }

    #[test]
    fn reset_clears_and_moves_since() {
        let s = StatsStore::new();
        s.record(&snap(&[("cpu.tctl", 50.0)]));
        let before = s.result().since;
        std::thread::sleep(Duration::from_millis(1100));
        let after = s.reset();
        assert!(s.result().stats.is_empty());
        assert_ne!(before, after);
        assert_eq!(s.result().since, after);
    }

    #[test]
    fn persistence_roundtrip_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("stats.json");
        let a = StatsStore::new();
        for v in [10.0, 20.0, 30.0] {
            a.record(&snap(&[("cpu.tctl", v), ("cpu.ccd0.temp", v + 1.0)]));
        }
        assert!(a.persist(&path, false).unwrap());
        assert!(!a.persist(&path, false).unwrap(), "clean store writes nothing");
        let b = StatsStore::load(&path);
        let (ra, rb) = (a.result(), b.result());
        assert_eq!(ra.since, rb.since);
        assert_eq!(ra.stats["cpu.tctl"].n, rb.stats["cpu.tctl"].n);
        assert_eq!(ra.stats["cpu.tctl"].max, rb.stats["cpu.tctl"].max);
        // and it keeps accumulating on top of the loaded values
        b.record(&snap(&[("cpu.tctl", 40.0)]));
        let st = b.result().stats["cpu.tctl"];
        assert_eq!(st.n, 4);
        assert_eq!(st.max, 40.0);
        assert!((st.avg - 25.0).abs() < 1e-9);
    }

    #[test]
    fn corrupt_or_hostile_stats_file_does_not_stop_the_service() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("stats.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(StatsStore::load(&path).result().stats.is_empty());
        // unknown ids and n=0 entries are filtered on load
        std::fs::write(
            &path,
            json!({"since": "2026-01-01T00:00:00+00:00", "stats": {
                "cpu.tctl": {"min": 1.0, "avg": 2.0, "max": 3.0, "n": 5},
                "bogus.id": {"min": 1.0, "avg": 2.0, "max": 3.0, "n": 5},
                "cpu.vcore": {"min": 1.0, "avg": 2.0, "max": 3.0, "n": 0}
            }}).to_string(),
        )
        .unwrap();
        let r = StatsStore::load(&path).result();
        assert_eq!(r.stats.len(), 1);
        assert_eq!(r.since, "2026-01-01T00:00:00+00:00");
        assert!(StatsStore::load(&d.path().join("missing.json")).result().stats.is_empty());
    }

    #[tokio::test]
    async fn service_polls_validates_and_records() {
        let svc = SensorService::new(Arc::new(crate::fakes::FakeBridge::new()), StatsStore::new());
        let s = svc.poll().await.unwrap();
        assert!(s.readings.iter().any(|r| r.id == "cpu.tctl"));
        assert_eq!(svc.dropped(), 0, "the fixture only has contract ids");
        assert!(svc.stats.result().stats.contains_key("cpu.tctl"));
        // a fresh-enough snapshot comes from the cache and records nothing new
        let n1 = svc.stats.result().stats["cpu.tctl"].n;
        let _ = svc.snapshot(Duration::from_secs(5)).await.unwrap();
        assert_eq!(svc.stats.result().stats["cpu.tctl"].n, n1);
        // a stale one polls again
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = svc.snapshot(Duration::from_millis(1)).await.unwrap();
        assert_eq!(svc.stats.result().stats["cpu.tctl"].n, n1 + 1);
    }

    #[tokio::test]
    async fn a_snapshot_that_waited_for_a_running_poll_returns_that_poll_and_does_not_poll_again() {
        // Two polls back to back leave the bridge a gap of a few ms: too short for package power, effective clocks and
        // usage, so the second snapshot came back without them (seen live on Windows, about 1 snapshot in 3).
        let svc = SensorService::new(Arc::new(crate::fakes::FakeBridge::new()), StatsStore::new());
        let held = svc.poll_lock.lock().await; // the poll loop is mid-poll
        let waiting = svc.snapshot(Duration::from_secs(5));
        let poll_loop = async {
            let s = svc.poll_held().await.unwrap();
            drop(held);
            s
        };
        let (snap, polled) = tokio::join!(waiting, poll_loop);
        assert_eq!(snap.unwrap().ts, polled.ts);
        assert_eq!(svc.stats.result().stats["cpu.tctl"].n, 1, "the bridge was asked once");
    }

    #[tokio::test]
    async fn latest_snapshot_is_the_cached_one_and_never_a_stale_one() {
        let svc = SensorService::new(Arc::new(crate::fakes::FakeBridge::new()), StatsStore::new());
        // before the first poll there is nothing, and asking does not poll
        assert!(svc.latest_snapshot(Duration::from_secs(60)).is_none());
        assert!(svc.stats.result().stats.is_empty());
        let polled = svc.poll().await.unwrap();
        let got = svc.latest_snapshot(Duration::from_secs(60)).expect("fresh");
        assert_eq!(got.ts, polled.ts);
        assert_eq!(got.readings.len(), polled.readings.len());
        // older than max_age: not returned (a stuck poller must not look alive)
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(svc.latest_snapshot(Duration::from_millis(5)).is_none());
        // and reading it did not add to the stats
        assert_eq!(svc.stats.result().stats["cpu.tctl"].n, 1);
    }

    #[tokio::test]
    async fn service_reports_bridge_down() {
        let fb = Arc::new(crate::fakes::FakeBridge::new());
        fb.set_down(true);
        let svc = SensorService::new(fb, StatsStore::new());
        assert_eq!(svc.poll().await.unwrap_err(), BridgeError::Down);
    }

    // ---- disk counters merged into the snapshot ----

    use crate::disk::fakes::FakeDisks;
    use crate::disk::DiskSample;

    fn dsample(instance: &str, read: Option<f64>, write: Option<f64>, idle: Option<f64>) -> DiskSample {
        DiskSample { instance: instance.into(), read_bps: read, write_bps: write, idle_pct: idle, device: Some("Test Disk 1TB".into()) }
    }

    /// A bridge that only knows Tctl, so a test can tell which `disk.*` readings are benchd's own.
    struct OnlyTctl;
    #[async_trait::async_trait]
    impl HwBridge for OnlyTctl {
        async fn call(&self, _cmd: BridgeCmd, _args: serde_json::Value) -> Result<serde_json::Value, BridgeError> {
            Ok(json!({"readings": [{"id": "cpu.tctl", "label": "CPU Tctl", "group": "cpu", "unit": "C", "value": 51.5}]}))
        }
        fn status(&self) -> crate::backends::BridgeStatus {
            crate::backends::BridgeStatus::Up
        }
    }

    #[tokio::test]
    async fn disk_readings_join_the_bridge_readings_in_one_snapshot_and_the_stats() {
        let disks = Arc::new(FakeDisks::new(vec![
            dsample("0 C:", Some(2_000_000.0), Some(500_000.0), Some(90.0)),
            dsample("1 D: E:", Some(0.0), Some(0.0), Some(100.0)),
            dsample("_Total", Some(1.0), Some(1.0), Some(1.0)),
        ]));
        let svc = SensorService::new(Arc::new(OnlyTctl), StatsStore::new()).with_disk_source(disks.clone());
        let snap = svc.poll().await.unwrap();
        let ids: Vec<&str> = snap.readings.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["cpu.tctl", "disk.0.read_rate", "disk.0.write_rate", "disk.0.busy", "disk.1.read_rate", "disk.1.write_rate", "disk.1.busy"]);
        let busy = snap.readings.iter().find(|r| r.id == "disk.0.busy").unwrap();
        assert_eq!((busy.value, busy.unit.as_str(), busy.label.as_str(), busy.group.as_str(), busy.device.as_deref()), (10.0, "%", "0 C:", "drives", Some("Test Disk 1TB")));
        assert_eq!(svc.dropped(), 0);
        // the same snapshot is what `latest_snapshot` (the bench runner) and the stats see
        assert_eq!(svc.latest_snapshot(Duration::from_secs(5)).unwrap().readings.len(), snap.readings.len());
        let st = svc.stats.result().stats;
        assert_eq!(st["disk.0.read_rate"].n, 1);
        assert_eq!(st["disk.0.read_rate"].max, 2_000_000.0);
        assert!(!st.keys().any(|k| k.contains("Total")));
        // second poll: the stats keep accumulating
        svc.poll().await.unwrap();
        assert_eq!(svc.stats.result().stats["disk.0.busy"].n, 2);
        assert_eq!(disks.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn disk_counters_win_over_a_bridge_disk_reading_with_the_same_id() {
        // the fixture bridge also sends disk.0.read_rate (1048576); benchd's counter replaces it, it is never doubled
        let disks = Arc::new(FakeDisks::new(vec![dsample("0 C:", Some(123.0), None, None)]));
        let svc = SensorService::new(Arc::new(crate::fakes::FakeBridge::new()), StatsStore::new()).with_disk_source(disks);
        let snap = svc.poll().await.unwrap();
        let ours: Vec<&Reading> = snap.readings.iter().filter(|r| r.id == "disk.0.read_rate").collect();
        assert_eq!(ours.len(), 1);
        assert_eq!(ours[0].value, 123.0);
        // the bridge's other disk ids are untouched
        assert!(snap.readings.iter().any(|r| r.id == "disk.0.write_rate"));
        assert_eq!(svc.dropped(), 0, "the fixture only has contract ids, the new ones included");
    }

    #[tokio::test]
    async fn no_disk_samples_means_no_disk_readings_and_nothing_else_changes() {
        // PDH unavailable (or only just primed): the source answers with nothing
        let svc = SensorService::new(Arc::new(OnlyTctl), StatsStore::new()).with_disk_source(Arc::new(FakeDisks::new(vec![])));
        let snap = svc.poll().await.unwrap();
        assert_eq!(snap.readings.len(), 1);
        assert!(!svc.stats.result().stats.keys().any(|k| k.starts_with("disk.")));
        // a counter that has no value has no reading, the ones that do are kept
        let svc = SensorService::new(Arc::new(OnlyTctl), StatsStore::new()).with_disk_source(Arc::new(FakeDisks::new(vec![dsample("2", None, Some(9.0), None)])));
        let ids: Vec<String> = svc.poll().await.unwrap().readings.into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["cpu.tctl", "disk.2.write_rate"]);
        // and with no source at all (Linux today) nothing is added
        let svc = SensorService::new(Arc::new(OnlyTctl), StatsStore::new());
        assert_eq!(svc.poll().await.unwrap().readings.len(), 1);
    }

    #[tokio::test]
    async fn a_slow_disk_source_does_not_hold_up_the_bridge_readings() {
        struct Slow;
        impl DiskSource for Slow {
            fn sample(&self) -> Vec<DiskSample> {
                std::thread::sleep(Duration::from_millis(2500));
                vec![dsample("0 C:", Some(1.0), Some(1.0), Some(50.0))]
            }
        }
        let svc = SensorService::new(Arc::new(OnlyTctl), StatsStore::new()).with_disk_source(Arc::new(Slow));
        let t = Instant::now();
        let snap = svc.poll().await.unwrap();
        assert!(t.elapsed() < Duration::from_millis(2000), "the poll waited {:?} for a slow counter", t.elapsed());
        assert_eq!(snap.readings.len(), 1, "Tctl is there, the late disk readings are not");
        assert_eq!(snap.readings[0].id, "cpu.tctl");
    }

    #[tokio::test]
    async fn a_panicking_disk_source_costs_only_the_disk_readings() {
        struct Boom;
        impl DiskSource for Boom {
            fn sample(&self) -> Vec<DiskSample> {
                panic!("counter exploded");
            }
        }
        let svc = SensorService::new(Arc::new(OnlyTctl), StatsStore::new()).with_disk_source(Arc::new(Boom));
        assert_eq!(svc.poll().await.unwrap().readings.len(), 1);
        assert_eq!(svc.poll().await.unwrap().readings.len(), 1);
    }
}
