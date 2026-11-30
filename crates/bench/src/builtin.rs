//! Executor for built-in test plans.
//!
//! One loop for every test: for each second of each phase it writes a crumb (flushed to disk) BEFORE the work of that
//! step, starts the phase's load on the first second, checks stop / WHEA / temperature / compute errors, reports
//! progress and sleeps one tick. Load threads are stopped on every exit path, including a panic.

use crate::backends::{reading, Events, Sensors};
use crate::config::BenchConfig;
use crate::crumb::CrumbWriter;
use crate::load::LoadDriver;
use crate::plan::{Phase, Plan};
use crate::progress::Reporter;
use crate::util::{fmt_g5, StopFlag};
use crate::vmap::{self, CsvRecorder};
use cb_types::{Event, EventKind, RunState, Snapshot};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

pub struct Env {
    pub cfg: Arc<BenchConfig>,
    pub sensors: Arc<dyn Sensors>,
    pub events: Arc<dyn Events>,
    pub load: Arc<dyn LoadDriver>,
}

pub struct Finish {
    pub state: RunState,
    pub pct: Option<f64>,
    pub crumb: String,
    pub result: Value,
}

/// Stops the load when dropped (normal exit, early return or panic).
struct LoadGuard(Arc<dyn LoadDriver>);
impl Drop for LoadGuard {
    fn drop(&mut self) {
        self.0.stop();
    }
}

#[derive(Debug)]
enum Abort {
    Stopped,
    Overrun,
    Whea,
    TempStop(f64),
    Mismatch(u64),
    CrumbFailed(String),
    LoadFailed(String),
    /// No fresh sensor snapshot with `cpu.tctl` for this long.
    SensorsLost(std::time::Duration),
}

impl Abort {
    fn reason(&self) -> &'static str {
        match self {
            Abort::Stopped => "stopped",
            Abort::Overrun => "timeout",
            Abort::Whea => "whea",
            Abort::TempStop(_) => "temp_stop",
            Abort::Mismatch(_) => "compute_mismatch",
            Abort::CrumbFailed(_) => "crumb_write_failed",
            Abort::LoadFailed(_) => "load_failed",
            Abort::SensorsLost(_) => "sensors_lost",
        }
    }
    fn line(&self) -> Option<String> {
        match self {
            Abort::Stopped => Some("STOPPED by request".into()),
            Abort::Overrun => Some("ABORT timeout: the run took far longer than the plan".into()),
            Abort::Whea => Some("ABORT whea: stopping at the first WHEA event".into()),
            Abort::TempStop(t) => Some(format!("ABORT temp_stop: Tctl {} C reached the limit", fmt_g5(*t))),
            Abort::Mismatch(n) => Some(format!("ABORT compute_mismatch: {n} wrong result(s) on this core")),
            Abort::LoadFailed(e) => Some(format!("ABORT load_failed: {e}")),
            Abort::SensorsLost(d) => Some(format!("ABORT sensors_lost: no fresh sensor reading with Tctl for {} s, so the temperature limit could not be watched", fmt_g5(d.as_secs_f64()))),
            Abort::CrumbFailed(_) => None, // the log cannot be written
        }
    }
}

/// Can the temperature limit be watched with this snapshot? It must exist, carry `cpu.tctl`, and not be old. `max_age` is how
/// old its own timestamp may be (timestamps have one-second resolution, so a second of slack is added); a timestamp that does
/// not parse is not held against it (the source decides what "live" means; benchd's feed already drops stale snapshots).
pub fn sensor_is_fresh(snap: Option<&Snapshot>, max_age: std::time::Duration) -> bool {
    let Some(s) = snap else { return false };
    if reading(s, "cpu.tctl").is_none() {
        return false;
    }
    match crate::util::parse_ts(&s.ts) {
        Some(t) => {
            let age = chrono::Local::now().signed_duration_since(t);
            age.to_std().map(|a| a <= max_age + std::time::Duration::from_secs(1)).unwrap_or(true) // a negative age (clock step) is not stale
        }
        None => true,
    }
}

fn sensor_cols(plan_core: Option<u32>, snap: &Snapshot) -> String {
    let g = |id: &str| reading(snap, id).map(fmt_g5).unwrap_or_default();
    match plan_core {
        Some(c) => {
            let vid = reading(snap, &format!("cpu.core.{c}.vid")).or_else(|| reading(snap, "cpu.vid")).map(fmt_g5).unwrap_or_default();
            format!(" vid={} eff={} tctl={} vdd={}", vid, g(&format!("cpu.core.{c}.eff_clock")), g("cpu.tctl"), g("cpu.vcore"))
        }
        None => format!(" tctl={} vdd={}", g("cpu.tctl"), g("cpu.vcore")),
    }
}

fn step_line(phase: &Phase, sec: u32, snap: Option<&Snapshot>, errs: Option<u64>) -> String {
    let mut s = String::new();
    if let Some(r) = phase.round {
        s += &format!("round={r} ");
    }
    if let Some(c) = phase.core {
        s += &format!("core={c} ");
    }
    s += &format!("phase={} sec={}", phase.label, sec);
    if let Some(sn) = snap {
        s += &sensor_cols(phase.core, sn);
    }
    if let Some(e) = errs {
        s += &format!(" errs={e}");
    }
    s
}

fn crumb_text(phase: &Phase, sec: u32, snap: Option<&Snapshot>) -> String {
    let mut s = String::new();
    if let Some(r) = phase.round {
        s += &format!("round {r} ");
    }
    if let Some(c) = phase.core {
        s += &format!("core {c} ");
    }
    s += &format!("{} sec {}", phase.label, sec);
    if let Some(t) = snap.and_then(|sn| reading(sn, "cpu.tctl")) {
        s += &format!(" tctl {}", fmt_g5(t));
    }
    s
}

fn start_line(plan: &Plan, profile: &str, sensors: bool) -> String {
    let mut s = String::from("START ");
    if plan.test != "catch" {
        s += &format!("test={} ", plan.test);
    }
    s += &format!("profile={profile}");
    if !plan.cores.is_empty() {
        s += &format!(" cores={}", plan.cores.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(","));
    }
    if let Some(r) = plan.rounds {
        s += &format!(" rounds={r}");
    }
    s += &format!(" sensors={}", if sensors { "True" } else { "False" });
    s
}

/// Run `plan` to its end, a stop, or an abort. Never panics on I/O errors: they become a failed run.
pub fn execute(env: &Env, reporter: &Arc<Reporter>, stop: &StopFlag, plan: &Plan, profile: &str) -> Finish {
    let cfg = &env.cfg;
    let fail_early = |reason: &str, msg: String| Finish {
        state: RunState::Failed,
        pct: None,
        crumb: msg.clone(),
        result: json!({"test": plan.test, "outcome": "not_started", "reason": reason, "message": msg}),
    };
    let mut log = match CrumbWriter::create(&cfg.runs_dir(plan.test), plan.test, profile) {
        Ok(l) => l,
        Err(e) => return fail_early("crumb_create_failed", format!("cannot create the crumb log: {e}")),
    };
    reporter.set_log(log.path());
    let log_path = log.path().to_string_lossy().to_string();
    let mut csv = if plan.record_csv {
        match CsvRecorder::create(&cfg.runs_dir(plan.test), profile) {
            Ok(c) => Some(c),
            Err(e) => return fail_early("csv_create_failed", format!("cannot create the data file: {e}")),
        }
    } else {
        None
    };

    let first = env.sensors.snapshot();
    let sensors_ok = first.is_some();
    if let Err(e) = log.line(&start_line(plan, profile, sensors_ok)) {
        return fail_early("crumb_write_failed", format!("cannot write the crumb log: {e}"));
    }

    let _guard = LoadGuard(env.load.clone());
    let started = reporter.started();
    let t_start = Instant::now();
    let total = plan.total_secs().max(1) as f64;
    // A run stops itself: if wall time runs far past the plan length (a stuck sensor call, a stalled disk), give up.
    let deadline = run_deadline(cfg.tick, plan.total_secs());
    let mut done_ticks: u64 = 0;
    let mut whea: Vec<Event> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut last_events: Option<Instant> = None;
    let mut tctl_max: Option<f64> = None;
    let mut abort: Option<Abort> = None;
    let mut last_phase: Option<(Phase, u32)> = None;
    let mut mismatch_core: Option<u32> = None;
    // Safety: the Tctl limit is only as good as the readings behind it. The clock starts now, so a run that never had sensors
    // is cut off too.
    let mut last_fresh = Instant::now();

    'plan: for phase in &plan.phases {
        for sec in 1..=phase.secs {
            if stop.is_set() {
                abort = Some(Abort::Stopped);
                break 'plan;
            }
            if t_start.elapsed() > deadline {
                abort = Some(Abort::Overrun);
                break 'plan;
            }
            let snap = env.sensors.snapshot();
            if sensor_is_fresh(snap.as_ref(), cfg.sensors_lost_after) {
                last_fresh = Instant::now();
            } else if last_fresh.elapsed() >= cfg.sensors_lost_after {
                // before this step's crumb and load: whatever is loading now is stopped by `load.stop()` right after the loop
                abort = Some(Abort::SensorsLost(last_fresh.elapsed()));
                break 'plan;
            }
            let errs = phase.load.as_ref().filter(|l| l.kernel == crate::load::Kernel::Check).map(|_| env.load.stats().mismatches);
            // crumb first: if the machine dies during this step, this line is the last thing on disk
            if let Err(e) = log.line(&step_line(phase, sec, snap.as_ref(), errs)) {
                abort = Some(Abort::CrumbFailed(e.to_string()));
                break 'plan;
            }
            last_phase = Some((phase.clone(), sec));
            if sec == 1 {
                if let Some(spec) = &phase.load {
                    if let Err(e) = env.load.start(spec) {
                        abort = Some(Abort::LoadFailed(e.to_string()));
                        break 'plan;
                    }
                }
            }
            if let (Some(rec), Some(sn)) = (csv.as_mut(), snap.as_ref()) {
                let _ = rec.record(&phase.label, sn);
            }
            // checks
            if let Some(t) = snap.as_ref().and_then(|s| reading(s, "cpu.tctl")) {
                tctl_max = Some(tctl_max.map_or(t, |m: f64| m.max(t)));
                if let Some(limit) = cfg.tctl_stop_c {
                    if t >= limit {
                        abort = Some(Abort::TempStop(t));
                        break 'plan;
                    }
                }
            }
            if last_events.map(|t| t.elapsed() >= cfg.events_poll).unwrap_or(true) {
                last_events = Some(Instant::now());
                for e in env.events.events_since(&started) {
                    if matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal) && seen.insert(e.id.clone()) {
                        let _ = log.line(&format!(
                            "WHEA {} core={} bank={} status={}",
                            e.title,
                            e.core.map(|c| c.to_string()).unwrap_or_default(),
                            e.bank.map(|c| c.to_string()).unwrap_or_default(),
                            e.status.clone().unwrap_or_default()
                        ));
                        whea.push(e);
                    }
                }
                if plan.stop_on_whea && !whea.is_empty() {
                    abort = Some(Abort::Whea);
                    break 'plan;
                }
            }
            let mism = env.load.stats().mismatches;
            if mism > 0 {
                mismatch_core = phase.core;
                abort = Some(Abort::Mismatch(mism));
                break 'plan;
            }
            reporter.update(done_ticks as f64 / total * 100.0, crumb_text(phase, sec, snap.as_ref()));
            if stop.sleep(cfg.tick) {
                abort = Some(Abort::Stopped);
                break 'plan;
            }
            done_ticks += 1;
        }
        env.load.stop();
        if let Some(m) = &phase.after {
            if let Err(e) = log.line(m) {
                abort = Some(Abort::CrumbFailed(e.to_string()));
                break 'plan;
            }
        }
    }
    let stats = env.load.stop();

    // a last look at the event log: errors logged in the final seconds still count
    if abort.is_none() || matches!(abort, Some(Abort::Stopped)) {
        for e in env.events.events_since(&started) {
            if matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal) && seen.insert(e.id.clone()) {
                whea.push(e);
            }
        }
    }

    let elapsed = t_start.elapsed().as_secs_f64();
    let last_step = last_phase.as_ref().map(|(p, s)| json!({"round": p.round, "core": p.core, "phase": p.label, "sec": s}));
    let mut result = json!({
        "test": plan.test, "log": log_path, "seconds": (elapsed * 10.0).round() / 10.0,
        "rounds": plan.rounds, "cores": plan.cores, "sensors": sensors_ok,
        "whea": whea, "tctl_max": tctl_max, "mismatches": stats.mismatches, "load_chunks_last_phase": stats.chunks, "last_step": last_step,
    });

    match abort {
        None => {
            if let Err(e) = log.line(plan.done_text) {
                return Finish { state: RunState::Failed, pct: None, crumb: "crumb write failed".into(), result: json!({"test": plan.test, "reason": "crumb_write_failed", "message": e.to_string(), "log": log_path}) };
            }
            let failed = !whea.is_empty();
            result["outcome"] = json!("finished");
            result["reason"] = json!(if failed { "whea" } else { "none" });
            result["summary"] = json!(summary_text(plan, &whea, false));
            if let Some(rec) = csv.as_ref() {
                attach_vmap(&mut result, rec.path());
            }
            Finish {
                state: if failed { RunState::Failed } else { RunState::Passed },
                pct: Some(100.0),
                crumb: if failed { format!("finished with {} WHEA event(s)", whea.len()) } else { "finished, no freeze".into() },
                result,
            }
        }
        Some(a) => {
            if let Some(l) = a.line() {
                let _ = log.line(&l);
            }
            let stopped = matches!(a, Abort::Stopped);
            result["outcome"] = json!(if stopped { "stopped" } else { "aborted" });
            result["reason"] = json!(a.reason());
            if let Abort::TempStop(t) = a {
                result["temp_c"] = json!(t);
            }
            if let Abort::CrumbFailed(ref m) | Abort::LoadFailed(ref m) = a {
                result["message"] = json!(m);
            }
            if matches!(a, Abort::Mismatch(_)) {
                result["core"] = json!(mismatch_core);
            }
            if let Abort::SensorsLost(d) = a {
                result["sensors_lost_secs"] = json!((d.as_secs_f64() * 10.0).round() / 10.0);
                result["message"] = json!("no fresh sensor snapshot with cpu.tctl: the temperature limit could not be watched");
            }
            result["summary"] = json!(summary_text(plan, &whea, true));
            if let Some(rec) = csv.as_ref() {
                attach_vmap(&mut result, rec.path());
            }
            let done_pct = (done_ticks as f64 / total * 100.0).min(99.9);
            Finish {
                state: if stopped { RunState::Stopped } else { RunState::Failed },
                pct: Some(done_pct),
                crumb: format!("{}: {}", result["outcome"].as_str().unwrap(), a.reason()),
                result,
            }
        }
    }
}

fn summary_text(plan: &Plan, whea: &[Event], cut_short: bool) -> String {
    let mut s = match (plan.rounds, plan.cores.len()) {
        (Some(r), n) if n > 0 => format!("{r} round(s) over {n} core(s)"),
        _ => format!("{} steps", plan.phases.iter().filter(|p| p.label != "gap").count()),
    };
    if cut_short {
        s += ", cut short";
    }
    if whea.is_empty() {
        s += ", no WHEA";
    } else {
        let mut cores: Vec<String> = whea.iter().filter_map(|e| e.core).map(|c| c.to_string()).collect();
        cores.sort();
        cores.dedup();
        s += &format!(", {} WHEA event(s){}", whea.len(), if cores.is_empty() { String::new() } else { format!(" on core(s) {}", cores.join(",")) });
    }
    s
}

fn attach_vmap(result: &mut Value, csv_path: &std::path::Path) {
    result["csv"] = json!(csv_path.to_string_lossy());
    if let Ok(text) = std::fs::read_to_string(csv_path) {
        let a = vmap::analyze(&text, 2);
        let md_path = csv_path.with_extension("md");
        if std::fs::write(&md_path, vmap::to_markdown(&a)).is_ok() {
            result["summary_md"] = json!(md_path.to_string_lossy());
        }
        result["analysis"] = a;
    }
}

/// Wall-clock allowance for a plan: 1.5x its length at the configured tick, plus a minute.
pub fn run_deadline(tick: std::time::Duration, total_secs: u64) -> std::time::Duration {
    tick.mul_f64(total_secs.max(1) as f64 * 1.5) + std::time::Duration::from_secs(60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn deadline_leaves_room_but_is_finite() {
        // the default catch (4 rounds, 16 cores, 38 s each) at the 950 ms tick: 2432 s of plan, about 58 min allowed
        let d = run_deadline(Duration::from_millis(950), 4 * 16 * 38);
        assert!(d > Duration::from_secs(2432 * 95 / 100), "{d:?}");
        assert!(d < Duration::from_secs(3600 + 600), "{d:?}");
        assert_eq!(run_deadline(Duration::from_millis(5), 0), Duration::from_secs(60) + Duration::from_micros(7500));
    }
}
