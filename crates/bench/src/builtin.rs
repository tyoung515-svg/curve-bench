//! Executor for built-in test plans.
//!
//! One loop for every test: for each second of each phase it writes a crumb (flushed to disk) BEFORE the work of that
//! step, starts the phase's load on the first second, checks stop / WHEA / temperature / compute errors, reports
//! progress and sleeps one tick. Load threads are stopped on every exit path, including a panic.
//!
//! An overnight soak (`plan.soak`) uses the same loop: `plan.phases` is one cycle, [`PhaseFeed`] hands it out again and again, and
//! the loop also checks the soak's clock every second. A soak additionally holds a keep-awake request (released on every way out,
//! because it lives in a guard), thins the crumbs of the plain idle gap to one per 10 s, reports `result.live`, and ends with a
//! `SoakSummary`.

use crate::backends::{reading, Events, Sensors};
use crate::config::BenchConfig;
use crate::crumb::CrumbWriter;
use crate::load::LoadDriver;
use crate::plan::{Phase, Plan};
use crate::power::{CapRestore, CpuCap, Power};
use crate::probe::ProbeCollector;
use crate::progress::Reporter;
use crate::soak::{SoakTrack, IDLE_BEAT_SECS, IDLE_LABEL, MAX_WHEA_KEPT};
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
    /// Keep-awake and power-plan facts (soaks only; the other tests never ask).
    pub power: Arc<dyn Power>,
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

/// The CCD and DIMM temperatures as crumb columns, ` ccd0=62.3 ccd1=58.1 dimm.A2=38.5 dimm.B2=39`: `cpu.ccd<k>.temp` as `ccd<k>`,
/// `mem.dimm.<slot>.temp` as `dimm.<slot>`, in id order, only the sensors that exist (nothing at all on a machine without them). They
/// ride on the soak's heartbeat lines so that a frozen soak's summary still has its CCD and DIMM peaks.
pub(crate) fn temp_cols(snap: &Snapshot) -> String {
    let mut ccd: Vec<(u32, f64)> = Vec::new();
    let mut dimm: Vec<(&str, f64)> = Vec::new();
    for r in snap.readings.iter().filter(|r| r.value.is_finite()) {
        if let Some(k) = r.id.strip_prefix("cpu.ccd").and_then(|x| x.strip_suffix(".temp")).and_then(|k| k.parse::<u32>().ok()) {
            ccd.push((k, r.value));
        } else if let Some(slot) = r.id.strip_prefix("mem.dimm.").and_then(|x| x.strip_suffix(".temp")).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())) {
            dimm.push((slot, r.value));
        }
    }
    ccd.sort_by_key(|(k, _)| *k);
    dimm.sort_by(|a, b| a.0.cmp(b.0));
    let mut s = String::new();
    for (k, v) in ccd {
        s += &format!(" ccd{k}={}", fmt_g5(v));
    }
    for (slot, v) in dimm {
        s += &format!(" dimm.{slot}={}", fmt_g5(v));
    }
    s
}

fn step_line(phase: &Phase, cycle: Option<u32>, sec: u32, snap: Option<&Snapshot>, errs: Option<u64>) -> String {
    let mut s = String::new();
    if let Some(r) = phase.round {
        s += &format!("round={r} ");
    }
    if let Some(c) = phase.core {
        s += &format!("core={c} ");
    }
    s += &format!("phase={}", phase.label);
    if let Some(n) = cycle {
        s += &format!(" cycle={n}");
    }
    s += &format!(" sec={sec}");
    if let Some(sn) = snap {
        s += &sensor_cols(phase.core, sn);
        // a soak's coreless lines are its idle heartbeat (every 10 s): they carry the CCD and DIMM temperatures too
        if cycle.is_some() && phase.core.is_none() {
            s += &temp_cols(sn);
        }
    }
    if let Some(e) = errs {
        s += &format!(" errs={e}");
    }
    s
}

/// What is running, as the progress shows it: `round 1 core 9 burst sec 3`, `idle sec 840`.
fn phase_detail(phase: &Phase, sec: u32) -> String {
    let mut s = String::new();
    if let Some(r) = phase.round {
        s += &format!("round {r} ");
    }
    if let Some(c) = phase.core {
        s += &format!("core {c} ");
    }
    s += &format!("{} sec {}", phase.label, sec);
    s
}

fn crumb_text(phase: &Phase, cycle: Option<u32>, sec: u32, snap: Option<&Snapshot>) -> String {
    let mut s = String::new();
    if let Some(n) = cycle {
        s += &format!("cycle {n} ");
    }
    s += &phase_detail(phase, sec);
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
    if let Some(sk) = &plan.soak {
        s += &format!(" hours={:.2} idle_min={}", sk.planned_hours(), sk.idle_min);
        if let Some(u) = &sk.until {
            s += &format!(" until={u}");
        }
    }
    s
}

/// Hands out the phases of a plan. A finite plan ends after its last phase; a soak's phases are one cycle, handed out again and
/// again (the plan never ends by itself: the soak's clock does). Memory is the size of one cycle, whatever the run's length.
struct PhaseFeed<'a> {
    phases: &'a [Phase],
    repeat: bool,
    next: usize,
    cycle: u32,
}

/// One phase and where it sits.
struct Fed {
    phase: Phase,
    /// 1-based cycle of a soak; `None` for a finite plan.
    cycle: Option<u32>,
    first_of_cycle: bool,
    last_of_cycle: bool,
}

impl<'a> PhaseFeed<'a> {
    fn new(plan: &'a Plan) -> Self {
        PhaseFeed { phases: &plan.phases, repeat: plan.soak.is_some(), next: 0, cycle: 0 }
    }
}

impl Iterator for PhaseFeed<'_> {
    type Item = Fed;
    fn next(&mut self) -> Option<Fed> {
        if self.phases.is_empty() {
            return None;
        }
        if self.next >= self.phases.len() {
            if !self.repeat {
                return None;
            }
            self.next = 0;
        }
        let first_of_cycle = self.next == 0;
        if first_of_cycle {
            self.cycle += 1;
        }
        let phase = self.phases[self.next].clone();
        self.next += 1;
        Some(Fed { phase, cycle: self.repeat.then_some(self.cycle), first_of_cycle, last_of_cycle: self.next == self.phases.len() })
    }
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

    // The `low` core probe: the power plan's maximum processor state is capped for the run. The crumb line with the original value is written
    // BEFORE the plan is touched, and the guard puts it back when it is dropped: declared before the load guard, so on every way out (an
    // early return, an abort, a panic) the load stops first and the cap comes off after it.
    let mut cap: Option<CpuCap> = None;
    if let Some(pct) = plan.probe.as_ref().and_then(|p| p.load.cap_pct()) {
        let mut note = |line: &str| log.line(line).map_err(|e| e.to_string());
        match CpuCap::apply(&env.power, pct, &mut note) {
            Ok(c) => cap = Some(c),
            Err(e) => return fail_early("power_cap_failed", format!("the low-load probe needs the power plan's maximum processor state capped, and it could not be: {e}")),
        }
    }
    let _guard = LoadGuard(env.load.clone());
    // An overnight soak: its clock, its keep-awake request (let go when `track` is dropped, on any way out) and its tallies.
    let mut track = plan.soak.as_ref().map(|spec| SoakTrack::begin(spec, &*env.power));
    if let Some(t) = &track {
        if !t.holds_awake() {
            let _ = log.line(&format!("NOTE keep-awake: {}", t.keep_awake_state()));
        }
    }
    let started = reporter.started();
    let t_start = Instant::now();
    let total = plan.total_secs().max(1) as f64;
    // A run stops itself: if wall time runs far past the plan length (a stuck sensor call, a stalled disk), give up.
    // A soak's length is its clock: ten minutes beyond it.
    let deadline = match &plan.soak {
        Some(sk) => sk.run_for + std::time::Duration::from_secs(600),
        None => run_deadline(cfg.tick, plan.total_secs()),
    };
    let mut done_ticks: u64 = 0;
    let mut whea: Vec<Event> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut last_events: Option<Instant> = None;
    let mut tctl_max: Option<f64> = None;
    let mut abort: Option<Abort> = None;
    let mut last_phase: Option<(Phase, Option<u32>, u32)> = None;
    let mut mismatch_core: Option<u32> = None;
    // the core probe averages the loaded core's sensors over the counted steps of each load phase
    let mut probe = plan.probe.clone().map(|spec| ProbeCollector::new(spec, &plan.cores));
    if let (Some(pc), Some(c)) = (probe.as_mut(), cap.as_ref()) {
        pc.set_effective_cap(c.effective_pct());
    }
    // Safety: the Tctl limit is only as good as the readings behind it. The clock starts now, so a run that never had sensors
    // is cut off too.
    let mut last_fresh = Instant::now();

    'plan: for fed in PhaseFeed::new(plan) {
        let Fed { phase, cycle, first_of_cycle, last_of_cycle } = fed;
        if let (Some(t), Some(n)) = (track.as_mut(), cycle) {
            // cycle and phase markers, so the log reads like the PowerShell soak's: "PHASE cycle=3 idle start 40 min"
            let mut notes = Vec::new();
            if first_of_cycle {
                t.cycle = n;
                notes.push(format!("PHASE cycle={n} {} start", plan.soak.as_ref().map_or("", |s| s.kind.active_name())));
            }
            if phase.label == IDLE_LABEL {
                notes.push(format!("PHASE cycle={n} idle start {} min", plan.soak.as_ref().map_or(0, |s| s.idle_min)));
            }
            for note in notes {
                if let Err(e) = log.line(&note) {
                    abort = Some(Abort::CrumbFailed(e.to_string()));
                    break 'plan;
                }
            }
        }
        // the plain idle gap of a soak writes a crumb every IDLE_BEAT_SECS, not every second
        let beat = if track.is_some() && phase.load.is_none() && phase.label == IDLE_LABEL { IDLE_BEAT_SECS } else { 1 };
        for sec in 1..=phase.secs {
            if stop.is_set() {
                abort = Some(Abort::Stopped);
                break 'plan;
            }
            if track.as_ref().is_some_and(|t| t.over()) {
                break 'plan; // the soak's time is up: not an abort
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
            if (sec - 1) % beat == 0 {
                if let Err(e) = log.line(&step_line(&phase, cycle, sec, snap.as_ref(), errs)) {
                    abort = Some(Abort::CrumbFailed(e.to_string()));
                    break 'plan;
                }
            }
            last_phase = Some((phase.clone(), cycle, sec));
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
            if let (Some(pc), Some(sn), Some(core)) = (probe.as_mut(), snap.as_ref(), phase.core) {
                if pc.spec().counts(&phase.label, sec) {
                    pc.add(core, sn);
                }
            }
            if let (Some(t), Some(sn)) = (track.as_mut(), snap.as_ref()) {
                t.observe(sn);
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
                        let _ = log.line(&crate::soak::whea_line(&e));
                        if let Some(t) = track.as_mut() {
                            t.whea.add(&e);
                        }
                        if track.is_none() || whea.len() < MAX_WHEA_KEPT {
                            whea.push(e);
                        }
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
            match track.as_ref() {
                Some(t) => {
                    let name = if phase.label == IDLE_LABEL { "idle" } else { plan.soak.as_ref().map_or("", |s| s.kind.active_name()) };
                    reporter.update_live(t.pct(), crumb_text(&phase, cycle, sec, snap.as_ref()), t.live(name, &phase_detail(&phase, sec)));
                }
                None => reporter.update(done_ticks as f64 / total * 100.0, crumb_text(&phase, cycle, sec, snap.as_ref())),
            }
            if stop.sleep(cfg.tick) {
                abort = Some(Abort::Stopped);
                break 'plan;
            }
            done_ticks += 1;
        }
        env.load.stop();
        if let Some(m) = &phase.after {
            let text = match cycle {
                Some(n) => format!("cycle={n} {m}"),
                None => m.clone(),
            };
            if let Err(e) = log.line(&text) {
                abort = Some(Abort::CrumbFailed(e.to_string()));
                break 'plan;
            }
        }
        if let (Some(t), Some(n), true) = (track.as_mut(), cycle, last_of_cycle) {
            t.cycles_done += 1;
            if let Err(e) = log.line(&format!("PHASE cycle={n} done")) {
                abort = Some(Abort::CrumbFailed(e.to_string()));
                break 'plan;
            }
        }
    }
    let stats = env.load.stop();
    // the load is off: the plan's processor state goes back now (the guard would do it too, but this one writes the crumb line and reports)
    let cap_report = cap.as_mut().map(|c| {
        let asked = plan.probe.as_ref().and_then(|p| p.load.cap_pct());
        let outcome = c.restore(&mut |line: &str| log.line(line).map_err(|e| e.to_string()));
        (asked, c.original_pct(), c.effective_pct(), outcome)
    });

    // a last look at the event log: errors logged in the final seconds still count (a soak also counts unclean shutdowns here)
    let mut unclean = 0u32;
    if abort.is_none() || matches!(abort, Some(Abort::Stopped)) || track.is_some() {
        let looked = abort.is_none() || matches!(abort, Some(Abort::Stopped));
        for e in env.events.events_since(&started) {
            if e.kind == EventKind::UncleanShutdown {
                unclean += 1;
            } else if looked && matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal) && seen.insert(e.id.clone()) {
                if let Some(t) = track.as_mut() {
                    t.whea.add(&e);
                }
                if track.is_none() || whea.len() < MAX_WHEA_KEPT {
                    whea.push(e);
                }
            }
        }
    }

    let elapsed = t_start.elapsed().as_secs_f64();
    let last_step = last_phase.as_ref().map(|(p, c, s)| {
        let mut v = json!({"round": p.round, "core": p.core, "phase": p.label, "sec": s});
        if let Some(c) = c {
            v["cycle"] = json!(c);
        }
        v
    });
    let mut result = json!({
        "test": plan.test, "log": log_path, "seconds": (elapsed * 10.0).round() / 10.0,
        "rounds": plan.rounds, "cores": plan.cores, "core_order": plan.cores, "sensors": sensors_ok,
        "whea": whea, "tctl_max": tctl_max, "mismatches": stats.mismatches, "load_chunks_last_phase": stats.chunks, "last_step": last_step,
    });
    // the soak's summary is built before the run is reported over (and lets go of the keep-awake request)
    let outcome_word = match &abort {
        None => "finished",
        Some(Abort::Stopped) => "stopped",
        Some(_) => "aborted",
    };
    if let Some((asked, original, effective, outcome)) = &cap_report {
        let restore = match outcome {
            Ok(CapRestore::Restored) => "restored".to_string(),
            Ok(CapRestore::Unchanged) => "unchanged".to_string(),
            Ok(CapRestore::Left { now_pct }) => format!("left at {now_pct} % (changed by someone else while the cap was on)"),
            Err(e) => format!("FAILED: {e}"),
        };
        result["power_cap"] = json!({"asked_pct": asked, "original_pct": original, "effective_pct": effective, "restore": restore});
    }
    let soak_pct = track.as_ref().map(|t| t.pct());
    let soak_summary = track.as_mut().map(|t| t.finish(outcome_word, unclean, &*env.power, Vec::new()));
    if let Some(sm) = &soak_summary {
        result["soak"] = json!(sm);
    }

    let mut fin = match abort {
        None => {
            if let Err(e) = log.line(plan.done_text) {
                return Finish { state: RunState::Failed, pct: None, crumb: "crumb write failed".into(), result: json!({"test": plan.test, "reason": "crumb_write_failed", "message": e.to_string(), "log": log_path}) };
            }
            let failed = !whea.is_empty();
            result["outcome"] = json!("finished");
            result["reason"] = json!(if failed { "whea" } else { "none" });
            result["summary"] = json!(soak_summary.as_ref().map(|s| s.text.clone()).unwrap_or_else(|| summary_text(plan, &whea, false)));
            if let Some(rec) = csv.as_ref() {
                attach_vmap(&mut result, rec.path());
            }
            // a probe carries its per-core numbers whether it passed or a WHEA failed it (contract: RunProgress.result, and data.probe
            // on the ledger row); `core_order` keeps the order the cores ran in, `cores` becomes the per-core lines
            if let Some(pc) = probe.as_ref() {
                attach_probe(&mut result, pc, profile);
            }
            Finish {
                state: if failed { RunState::Failed } else { RunState::Passed },
                pct: Some(100.0),
                crumb: match (&soak_summary, failed) {
                    (Some(s), _) => s.text.clone(),
                    (None, true) => format!("finished with {} WHEA event(s)", whea.len()),
                    (None, false) => "finished, no freeze".into(),
                },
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
            result["summary"] = json!(soak_summary.as_ref().map(|s| s.text.clone()).unwrap_or_else(|| summary_text(plan, &whea, true)));
            if let Some(rec) = csv.as_ref() {
                attach_vmap(&mut result, rec.path());
            }
            // a probe cut short keeps the lines of the cores it reached (cores it never reached have samples 0 and no values)
            if let Some(pc) = probe.as_ref() {
                attach_probe(&mut result, pc, profile);
            }
            let done_pct = match soak_pct {
                Some(p) => p,
                None => (done_ticks as f64 / total * 100.0).min(99.9),
            };
            Finish {
                state: if stopped { RunState::Stopped } else { RunState::Failed },
                pct: Some(done_pct),
                crumb: match &soak_summary {
                    Some(s) => format!("{}: {} ({})", result["outcome"].as_str().unwrap(), a.reason(), s.text),
                    None => format!("{}: {}", result["outcome"].as_str().unwrap(), a.reason()),
                },
                result,
            }
        }
    };
    // A cap that could not be taken off is not a detail: the user's power plan is still limited. The run fails loudly, the crumb says so, and the
    // next start tries again (see `BenchRunner::recover_interrupted`).
    if let Some((_, original, _, Err(e))) = &cap_report {
        fin.state = RunState::Failed;
        fin.crumb = format!("power plan still capped: {e}");
        fin.result["reason"] = json!("power_cap_restore_failed");
        fin.result["message"] = json!(format!("The power plan's maximum processor state could not be put back to {original} %: {e}. It will be tried again at the next start of the helper; until then the PC is limited."));
    }
    fin
}

fn summary_text(plan: &Plan, whea: &[Event], cut_short: bool) -> String {
    let mut s = match (plan.rounds, plan.cores.len()) {
        _ if plan.probe.is_some() => format!("{} core(s) probed, {} s each", plan.cores.len(), plan.probe.as_ref().map_or(0, |p| p.secs_per_core)),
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

/// Put the probe's `secs_per_core`, `load`, `profile` and `cores` (per-core objects) into the run result. `cores` replaces the plan's
/// plain list of core numbers that every other test reports under that key.
fn attach_probe(result: &mut Value, pc: &ProbeCollector, profile: &str) {
    if let Ok(Value::Object(m)) = serde_json::to_value(pc.result(profile)) {
        for (k, v) in m {
            result[k.as_str()] = v;
        }
    }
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

    fn phase(label: &str, secs: u32) -> Phase {
        Phase { label: label.into(), round: None, core: None, secs, load: None, after: None }
    }

    fn plan_of(phases: Vec<Phase>, soak: bool) -> Plan {
        use crate::soak::{SoakKind, SoakSpec};
        Plan {
            test: if soak { "soak_light" } else { "catch" },
            rounds: None,
            cores: vec![],
            phases,
            done_text: "DONE",
            record_csv: false,
            stop_on_whea: false,
            probe: None,
            soak: soak.then(|| SoakSpec { kind: SoakKind::Light, run_for: Duration::from_secs(1), ends_at: String::new(), until: None, idle_min: 5, recipe: None }),
        }
    }

    #[test]
    fn a_finite_plan_is_handed_out_once_and_a_soak_cycle_again_and_again() {
        let finite = plan_of(vec![phase("a", 1), phase("b", 1)], false);
        let got: Vec<(String, Option<u32>)> = PhaseFeed::new(&finite).map(|f| (f.phase.label, f.cycle)).collect();
        assert_eq!(got, vec![("a".to_string(), None), ("b".to_string(), None)]);

        let soak = plan_of(vec![phase("a", 1), phase("b", 1), phase("idle", 1)], true);
        let fed: Vec<Fed> = PhaseFeed::new(&soak).take(8).collect();
        let shape: Vec<(String, u32, bool, bool)> = fed.iter().map(|f| (f.phase.label.clone(), f.cycle.unwrap(), f.first_of_cycle, f.last_of_cycle)).collect();
        assert_eq!(
            shape,
            vec![
                ("a".to_string(), 1, true, false),
                ("b".to_string(), 1, false, false),
                ("idle".to_string(), 1, false, true),
                ("a".to_string(), 2, true, false),
                ("b".to_string(), 2, false, false),
                ("idle".to_string(), 2, false, true),
                ("a".to_string(), 3, true, false),
                ("b".to_string(), 3, false, false),
            ]
        );
        // a plan without phases (the heavy soak has none of its own) hands out nothing and never loops forever
        assert_eq!(PhaseFeed::new(&plan_of(vec![], true)).count(), 0);
    }

    #[test]
    fn a_soak_walks_its_one_cycle_for_ever_without_the_plan_growing() {
        // 16 h of one-second steps is 57,600; hand out a hundred thousand phases and check nothing accumulates but the cycle counter
        let soak = plan_of(vec![phase("a", 1), phase("idle", 3600)], true);
        let mut feed = PhaseFeed::new(&soak);
        let mut last = None;
        for _ in 0..100_000 {
            last = feed.next();
        }
        let last = last.unwrap();
        assert_eq!(last.cycle, Some(50_000));
        assert_eq!(soak.phases.len(), 2, "the plan itself never grows");
    }

    fn snap_of(vals: &[(&str, f64)]) -> Snapshot {
        Snapshot { ts: "t".into(), readings: vals.iter().map(|(id, v)| cb_types::Reading::new(*id, *id, "g", "C", *v)).collect() }
    }

    #[test]
    fn temperature_columns_are_ccds_then_dimms_in_order_and_only_what_exists() {
        let s = snap_of(&[
            ("cpu.tctl", 50.0),
            ("mem.dimm.B2.temp", 40.0),
            ("cpu.ccd10.temp", 59.5),
            ("cpu.ccd1.temp", 61.0),
            ("cpu.ccd0.temp", 66.24),
            ("mem.dimm.A2.temp", 41.5),
            ("cpu.vcore", 1.1),
        ]);
        assert_eq!(temp_cols(&s), " ccd0=66.24 ccd1=61 ccd10=59.5 dimm.A2=41.5 dimm.B2=40", "numeric CCD order, slots by name");
        assert_eq!(temp_cols(&snap_of(&[("cpu.tctl", 50.0)])), "", "no sensors, no columns");
        // a value that is not a number, an id that is not a CCD or DIMM temperature: left out, never written as 0
        let odd = snap_of(&[("cpu.ccd0.temp", f64::NAN), ("cpu.ccdx.temp", 50.0), ("cpu.ccd.temp", 50.0), ("mem.dimm..temp", 40.0), ("mem.dimm.A1.temp", f64::INFINITY), ("cpu.ccd2.temp", 70.0)]);
        assert_eq!(temp_cols(&odd), " ccd2=70");
    }

    #[test]
    fn only_a_soaks_coreless_line_carries_the_temperatures() {
        let s = snap_of(&[("cpu.tctl", 50.0), ("cpu.vcore", 1.0), ("cpu.ccd0.temp", 60.0), ("mem.dimm.A2.temp", 40.0)]);
        let idle = Phase { label: "idle".into(), round: None, core: None, secs: 30, load: None, after: None };
        let load = Phase { label: "full".into(), round: Some(1), core: Some(8), secs: 8, load: None, after: None };
        // the soak's idle heartbeat: yes
        assert_eq!(step_line(&idle, Some(2), 11, Some(&s), None), "phase=idle cycle=2 sec=11 tctl=50 vdd=1 ccd0=60 dimm.A2=40");
        // a soak's per-second load line: Tctl and Vcore as before
        assert!(!step_line(&load, Some(2), 3, Some(&s), None).contains("ccd0"));
        // the plain idle test (no cycle) keeps its line as it was
        assert_eq!(step_line(&idle, None, 5, Some(&s), None), "phase=idle sec=5 tctl=50 vdd=1");
        // no snapshot, no columns
        assert_eq!(step_line(&idle, Some(2), 11, None, None), "phase=idle cycle=2 sec=11");
    }

    #[test]
    fn deadline_leaves_room_but_is_finite() {
        // the default catch (4 rounds, 16 cores, 38 s each) at the 950 ms tick: 2432 s of plan, about 58 min allowed
        let d = run_deadline(Duration::from_millis(950), 4 * 16 * 38);
        assert!(d > Duration::from_secs(2432 * 95 / 100), "{d:?}");
        assert!(d < Duration::from_secs(3600 + 600), "{d:?}");
        assert_eq!(run_deadline(Duration::from_millis(5), 0), Duration::from_secs(60) + Duration::from_micros(7500));
    }
}
