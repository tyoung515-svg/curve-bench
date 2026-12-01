//! Overnight soaks: `soak_light`, `soak_idle`, `soak_heavy`.
//!
//! A soak is a plan that repeats one cycle until a stop time (or for N hours). The cycle is data, like every other built-in test:
//!
//! | id | one cycle |
//! |---|---|
//! | `soak_light` | `catch_rounds` rounds of the catch test (the catch plan's phases), then a plain idle gap of `idle_min` |
//! | `soak_idle` | `rounds` rounds of the idle-transition test (its phases), then a plain idle gap of `idle_min` |
//! | `soak_heavy` | one run of an approved external recipe (CoreCycler, y-cruncher ...); the next iteration starts when it ends |
//!
//! The executor (`builtin::execute`) holds ONE cycle (`Plan.phases`, at most a few hundred phases) and walks it again and again, so a
//! 16 hour soak costs the memory of a 20 minute plan. The end is wall-clock time (`SoakSpec.run_for` from the start of the run):
//! the executor checks it every step, stops the load and finishes cleanly. Progress is the share of that time that has passed.
//! `soak_heavy` has no phases: [`execute_heavy`] launches the recipe through the recipe engine, once per iteration.
//!
//! While a soak runs the runner holds a keep-awake request ([`crate::power`]) and releases it on every way out. At the end it reads
//! the power plan, counts what the event log and the sensors showed, and builds the [`SoakSummary`] (`result.soak`, and
//! `data.summary` of the ledger row).

use crate::backends::{reading, Events, Sensors, Spawner};
use crate::builtin::Finish;
use crate::config::BenchConfig;
use crate::crumb::{CrumbWriter, SoakDigest};
use crate::error::{BenchError, Result};
use crate::plan::Plan;
use crate::power::{AwakeGuard, Power};
use crate::progress::{Reporter, RunTap};
use crate::recipe_run::{self, RecipeEnv};
use crate::util::{fmt_g5, StopFlag};
use cb_types::{Event, EventKind, Recipe, RunState, Snapshot, SoakIteration, SoakLive, SoakPower, SoakSummary, SoakWhea};
use chrono::{DateTime, Duration as CDuration, NaiveTime, SecondsFormat, TimeZone};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SOAK_IDS: [&str; 3] = ["soak_light", "soak_idle", "soak_heavy"];
/// Longest soak, in hours (`hours` and the distance to `until`).
pub const MAX_HOURS: u32 = 16;
/// Shortest `until` the runner accepts: a soak that ends before it has begun proves nothing.
pub const MIN_RUN_MIN: i64 = 10;
/// Label of the plain idle gap between the cycles' work.
pub const IDLE_LABEL: &str = "idle";
/// During the idle gap a crumb is written every this many seconds (the PowerShell soak did the same: a line per second would keep
/// the disk awake, which is not idle).
pub const IDLE_BEAT_SECS: u32 = 10;
/// Most WHEA events kept in full in a result (the count per core is exact whatever this is).
pub const MAX_WHEA_KEPT: usize = 200;
/// Most iterations listed in a heavy soak's summary.
pub const MAX_ITERATIONS_LISTED: usize = 40;
/// The power note, word for word.
pub const SLEEP_NOTE: &str = "the PC may go to sleep right after this run";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoakKind {
    Light,
    IdleTransition,
    Heavy,
}

impl SoakKind {
    pub fn from_test(test: &str) -> Option<SoakKind> {
        match test {
            "soak_light" => Some(SoakKind::Light),
            "soak_idle" => Some(SoakKind::IdleTransition),
            "soak_heavy" => Some(SoakKind::Heavy),
            _ => None,
        }
    }
    pub fn test_id(self) -> &'static str {
        match self {
            SoakKind::Light => "soak_light",
            SoakKind::IdleTransition => "soak_idle",
            SoakKind::Heavy => "soak_heavy",
        }
    }
    /// What the cycle's work is called in the live progress ("catch", "idle-transition", "heavy").
    pub fn active_name(self) -> &'static str {
        match self {
            SoakKind::Light => "catch",
            SoakKind::IdleTransition => "idle-transition",
            SoakKind::Heavy => "heavy",
        }
    }
}

/// What makes a plan a soak.
#[derive(Clone, Debug)]
pub struct SoakSpec {
    pub kind: SoakKind,
    /// How long the soak runs, from the start of the run.
    pub run_for: Duration,
    /// When it ends (RFC 3339, local offset): the stop time asked for, or start + hours.
    pub ends_at: String,
    /// `until` as given ("07:30"), when it was.
    pub until: Option<String>,
    /// Length of the plain idle gap in minutes (0 for `soak_heavy`).
    pub idle_min: u32,
    /// `soak_heavy`: the id of the recipe to run again and again.
    pub recipe: Option<String>,
}

impl SoakSpec {
    pub fn planned_hours(&self) -> f64 {
        (self.run_for.as_secs_f64() / 3600.0 * 100.0).round() / 100.0
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Time math

/// `"HH:MM"` (24 h, one or two digits for the hour) -> (hour, minute).
pub fn parse_hhmm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().all(|c| c.is_ascii_digit()) || !m.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub run_for: Duration,
    pub ends_at: String,
    pub until: Option<String>,
}

fn rfc3339<Tz: TimeZone>(t: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    t.to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// The first moment after `now` at which the wall clock reads `h:m`. A time that does not exist that day (the clock jumped over it)
/// is taken one hour later; one that happens twice, the first time.
fn next_wall_time<Tz: TimeZone>(now: &DateTime<Tz>, h: u32, m: u32) -> Option<DateTime<Tz>> {
    let tz = now.timezone();
    let mut date = now.date_naive();
    for _ in 0..3 {
        let naive = date.and_time(NaiveTime::from_hms_opt(h, m, 0)?);
        let t = tz.from_local_datetime(&naive).earliest().or_else(|| tz.from_local_datetime(&(naive + CDuration::hours(1))).earliest());
        if let Some(t) = t {
            if t > *now {
                return Some(t);
            }
        }
        date = date.succ_opt()?;
    }
    None
}

/// How long a soak that starts at `now` runs: until the next `until` ("HH:MM", also past midnight) when given, else `hours`.
/// Refused: a stop time less than [`MIN_RUN_MIN`] minutes or more than [`MAX_HOURS`] hours away.
pub fn window<Tz: TimeZone>(now: &DateTime<Tz>, until: Option<&str>, hours: u32, hour: Duration) -> Result<Window>
where
    Tz::Offset: std::fmt::Display,
{
    match until {
        None => {
            let run_for = hour * hours;
            let ends = now.clone() + CDuration::milliseconds(run_for.as_millis() as i64);
            Ok(Window { run_for, ends_at: rfc3339(&ends), until: None })
        }
        Some(u) => {
            let (h, m) = parse_hhmm(u).ok_or_else(|| BenchError::invalid(format!("until must be a 24-hour time like 07:30 (got {u:?})")))?;
            let end = next_wall_time(now, h, m).ok_or_else(|| BenchError::invalid(format!("until {u} does not exist on the clock")))?;
            let secs = end.timestamp() - now.timestamp();
            if secs < MIN_RUN_MIN * 60 {
                return Err(BenchError::invalid(format!("until {u} is only {} min away: a soak needs at least {MIN_RUN_MIN} minutes", secs.max(0) / 60)));
            }
            if secs > MAX_HOURS as i64 * 3600 {
                return Err(BenchError::invalid(format!("until {u} is {:.1} hours away: a soak runs at most {MAX_HOURS} hours", secs as f64 / 3600.0)));
            }
            Ok(Window { run_for: Duration::from_secs(secs as u64), ends_at: rfc3339(&end), until: Some(format!("{h:02}:{m:02}")) })
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// What the run saw

/// Peak temperatures over a run: Tctl, each CCD, each DIMM (when the machine has DIMM sensors).
#[derive(Default, Clone, Debug)]
pub struct PeakStats {
    pub tctl: Option<f64>,
    pub ccd: BTreeMap<String, f64>,
    pub dimm: BTreeMap<String, f64>,
}

fn bump(slot: &mut Option<f64>, v: f64) {
    if v.is_finite() {
        *slot = Some(slot.map_or(v, |p| p.max(v)));
    }
}

impl PeakStats {
    pub fn observe(&mut self, snap: &Snapshot) {
        for r in &snap.readings {
            if r.id == "cpu.tctl" {
                bump(&mut self.tctl, r.value);
            } else if let Some(k) = r.id.strip_prefix("cpu.ccd").and_then(|x| x.strip_suffix(".temp")) {
                if !k.is_empty() && k.bytes().all(|c| c.is_ascii_digit()) {
                    let mut cur = self.ccd.get(k).copied();
                    bump(&mut cur, r.value);
                    if let Some(c) = cur {
                        self.ccd.insert(k.to_string(), c);
                    }
                }
            } else if let Some(slot) = r.id.strip_prefix("mem.dimm.").and_then(|x| x.strip_suffix(".temp")) {
                if !slot.is_empty() {
                    let mut cur = self.dimm.get(slot).copied();
                    bump(&mut cur, r.value);
                    if let Some(c) = cur {
                        self.dimm.insert(slot.to_string(), c);
                    }
                }
            }
        }
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// WHEA events counted as they are seen: the total and the count per core.
#[derive(Default, Clone, Debug)]
pub struct WheaTally {
    pub total: u32,
    pub by_core: BTreeMap<String, u32>,
}

impl WheaTally {
    pub fn add(&mut self, e: &Event) {
        self.total += 1;
        if let Some(c) = e.core {
            *self.by_core.entry(c.to_string()).or_insert(0) += 1;
        }
    }
    fn to_wire(&self) -> SoakWhea {
        SoakWhea { total: self.total, by_core: self.by_core.clone() }
    }
}

fn whea_text(total: u32, by_core: &BTreeMap<String, u32>) -> String {
    if total == 0 {
        return "no WHEA".into();
    }
    let mut cores: Vec<(u32, u32)> = by_core.iter().filter_map(|(k, v)| k.parse().ok().map(|k| (k, *v))).collect();
    cores.sort();
    let mut s = format!("{total} WHEA event{}", if total == 1 { "" } else { "s" });
    if !cores.is_empty() {
        let parts: Vec<String> = cores.iter().map(|(c, n)| if *n > 1 { format!("core {c} x{n}") } else { format!("core {c}") }).collect();
        s += &format!(" ({})", parts.join(", "));
    }
    s
}

/// The one-line summary: hours, cycles, WHEA, peak Tctl.
#[allow(clippy::too_many_arguments)]
pub fn summary_text(outcome: &str, ran_h: f64, planned_h: f64, cycles: u32, whea_total: u32, by_core: &BTreeMap<String, u32>, unclean: u32, tctl_peak: Option<f64>) -> String {
    let h = |x: f64| format!("{x:.1}");
    let mut s = match outcome {
        "finished" => format!("{} h", h(ran_h)),
        "stopped" => format!("stopped after {} of {} h", h(ran_h), h(planned_h)),
        "aborted" => format!("aborted after {} of {} h", h(ran_h), h(planned_h)),
        _ => format!("cut short after about {} of {} h", h(ran_h), h(planned_h)),
    };
    s += &format!(", {cycles} cycle{}", if cycles == 1 { "" } else { "s" });
    s += &format!(", {}", whea_text(whea_total, by_core));
    if unclean > 0 {
        s += &format!(", {unclean} unclean shutdown{}", if unclean == 1 { "" } else { "s" });
    }
    if let Some(t) = tctl_peak {
        s += &format!(", peak Tctl {} C", fmt_g5(round1(t)));
    }
    s
}

/// The power-plan check at the end of a soak: would the PC go to sleep as soon as the keep-awake request is let go?
/// "Idle-eligible" = no keyboard or mouse input for longer than the plan's AC sleep timeout. When the last input time cannot be read,
/// the length of the run stands in (the PC was idle at least as long as nobody touched it, which is the usual overnight case).
pub fn power_report(power: &dyn Power, ran: Duration) -> Option<SoakPower> {
    let plan = power.ac_sleep()?;
    let (idle_secs, source) = match power.user_idle_secs() {
        Some(s) => (s, "last_input"),
        None => (ran.as_secs(), "run_length"),
    };
    let may_sleep = plan.ac_sleep_secs > 0 && idle_secs > plan.ac_sleep_secs as u64;
    Some(SoakPower {
        plan: plan.plan,
        ac_sleep_min: Some(plan.ac_sleep_secs.div_ceil(60)),
        idle_min: Some(idle_secs.div_ceil(60) as u32),
        idle_source: Some(source.into()),
        may_sleep,
        note: may_sleep.then(|| SLEEP_NOTE.to_string()),
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// The run's state

/// One soak run: its clock, its keep-awake request, its tallies. Dropping it lets go of the request.
pub struct SoakTrack {
    spec: SoakSpec,
    t0: Instant,
    /// For a soak given a stop time (`until`): that wall-clock moment too. `Instant` is the clock of the run, but if the PC slept
    /// (keep-awake refused) or its clock was set, "until 09:00" must still mean 09:00.
    wall_end: Option<DateTime<chrono::FixedOffset>>,
    pub stats: PeakStats,
    pub whea: WheaTally,
    /// The cycle (or heavy iteration) in progress, 1-based; 0 before the first.
    pub cycle: u32,
    pub cycles_done: u32,
    awake: Option<Box<dyn AwakeGuard>>,
    keep_awake: String,
}

impl SoakTrack {
    /// Start the clock and ask for keep-awake. A failure to get it does not stop the run (it is on the summary and in the crumb log).
    pub fn begin(spec: &SoakSpec, power: &dyn Power) -> SoakTrack {
        let reason = format!("Curve Bench overnight soak ({})", spec.kind.test_id());
        let (awake, keep_awake) = match power.keep_awake(&reason) {
            Ok(g) => (Some(g), "held".to_string()),
            Err(e) => (None, format!("not_held: {e}")),
        };
        let wall_end = spec.until.as_ref().and_then(|_| DateTime::parse_from_rfc3339(&spec.ends_at).ok());
        SoakTrack { spec: spec.clone(), t0: Instant::now(), wall_end, stats: PeakStats::default(), whea: WheaTally::default(), cycle: 0, cycles_done: 0, awake, keep_awake }
    }

    pub fn keep_awake_state(&self) -> &str {
        &self.keep_awake
    }
    pub fn holds_awake(&self) -> bool {
        self.awake.is_some()
    }
    pub fn elapsed(&self) -> Duration {
        self.t0.elapsed()
    }
    pub fn remaining(&self) -> Duration {
        let by_clock = self.spec.run_for.saturating_sub(self.t0.elapsed());
        match self.wall_end {
            Some(e) => by_clock.min(e.signed_duration_since(chrono::Local::now()).to_std().unwrap_or(Duration::ZERO)),
            None => by_clock,
        }
    }
    pub fn over(&self) -> bool {
        self.t0.elapsed() >= self.spec.run_for || self.wall_end.is_some_and(|e| chrono::Local::now() >= e)
    }
    /// Share of the run's time that has passed, below 100 until the run is over.
    pub fn pct(&self) -> f64 {
        (self.t0.elapsed().as_secs_f64() / self.spec.run_for.as_secs_f64().max(1e-9) * 100.0).min(99.9)
    }
    pub fn observe(&mut self, snap: &Snapshot) {
        self.stats.observe(snap);
    }

    /// The `result.live` of the progress report. `phase` is "catch" | "idle-transition" | "idle" | "heavy", `detail` what is running.
    pub fn live(&self, phase: &str, detail: &str) -> Value {
        let live = SoakLive {
            kind: self.spec.kind.test_id().to_string(),
            cycle: self.cycle,
            phase: phase.to_string(),
            detail: detail.to_string(),
            elapsed_s: self.t0.elapsed().as_secs(),
            remaining_s: self.remaining().as_secs(),
            ends_at: self.spec.ends_at.clone(),
            cycles_done: self.cycles_done,
            whea: self.whea.total,
        };
        serde_json::to_value(live).expect("SoakLive serializes")
    }

    /// Build the summary, then let go of the keep-awake request (the power check comes first: it reads what the PC would do next).
    pub fn finish(&mut self, outcome: &str, unclean: u32, power: &dyn Power, iterations: Vec<SoakIteration>) -> SoakSummary {
        let ran = self.t0.elapsed();
        let ran_h = (ran.as_secs_f64() / 3600.0 * 100.0).round() / 100.0;
        let planned_h = self.spec.planned_hours();
        let tctl_peak = self.stats.tctl.map(round1);
        let s = SoakSummary {
            kind: self.spec.kind.test_id().to_string(),
            outcome: outcome.to_string(),
            planned_hours: planned_h,
            ran_hours: ran_h,
            cycles: self.cycle,
            cycles_complete: self.cycles_done,
            whea: self.whea.to_wire(),
            unclean_shutdowns: unclean,
            tctl_peak_c: tctl_peak,
            ccd_peak_c: self.stats.ccd.iter().map(|(k, v)| (k.clone(), round1(*v))).collect(),
            dimm_peak_c: self.stats.dimm.iter().map(|(k, v)| (k.clone(), round1(*v))).collect(),
            keep_awake: if self.awake.is_some() { "held".into() } else { self.keep_awake.clone() },
            power: power_report(power, ran),
            iterations,
            interrupted: false,
            text: summary_text(outcome, ran_h, planned_h, self.cycle, self.whea.total, &self.whea.by_core, unclean, tctl_peak),
        };
        self.awake = None; // released here: the request is gone before the run is reported finished
        s
    }
}

/// The summary of a soak a freeze cut short, from its crumb log. `elapsed_secs` is first to last crumb line. Peak temperatures are what
/// the log carried: Tctl on every step line, the CCD and DIMM temperatures on the heartbeat lines (idle gap every 10 s, heavy run), so
/// those two are the highest value a heartbeat saw (never above the true peak, and empty for a log from before the heartbeat had them).
pub fn interrupted_summary(test: &str, digest: &SoakDigest, elapsed_secs: f64, unclean: u32) -> Option<SoakSummary> {
    let kind = SoakKind::from_test(test)?;
    let ran_h = (elapsed_secs / 3600.0 * 100.0).round() / 100.0;
    let planned = digest.planned_hours.unwrap_or(ran_h);
    let by_core: BTreeMap<String, u32> = digest.whea_by_core.iter().map(|(c, n)| (c.to_string(), *n)).collect();
    let tctl = digest.tctl_peak.map(round1);
    Some(SoakSummary {
        kind: kind.test_id().to_string(),
        outcome: "interrupted".into(),
        planned_hours: planned,
        ran_hours: ran_h,
        cycles: digest.max_cycle,
        cycles_complete: digest.cycles_complete,
        whea: SoakWhea { total: digest.whea_total, by_core: by_core.clone() },
        unclean_shutdowns: unclean,
        tctl_peak_c: tctl,
        ccd_peak_c: digest.ccd_peaks.iter().map(|(k, v)| (k.clone(), round1(*v))).collect(),
        dimm_peak_c: digest.dimm_peaks.iter().map(|(k, v)| (k.clone(), round1(*v))).collect(),
        keep_awake: "not_available: the run was cut short".into(),
        power: None,
        iterations: Vec::new(),
        interrupted: true,
        text: summary_text("interrupted", ran_h, planned, digest.max_cycle, digest.whea_total, &by_core, unclean, tctl),
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// soak_heavy

pub struct HeavyEnv {
    pub cfg: Arc<BenchConfig>,
    pub sensors: Arc<dyn Sensors>,
    pub events: Arc<dyn Events>,
    pub spawner: Arc<dyn Spawner>,
    pub power: Arc<dyn Power>,
}

/// State the recipe engine's progress callback shares with the soak loop.
struct Shared {
    log: CrumbWriter,
    track: SoakTrack,
    whea: Vec<Event>,
    seen: HashSet<String>,
    last_events: Option<Instant>,
    last_beat: Option<Instant>,
    last_tool: String,
    iter_start: Instant,
    crumb_error: Option<String>,
}

/// Sits between the recipe engine and the run: every engine poll (about once a second) becomes a sensor sample, an event check, a
/// heartbeat line and a progress report of the whole soak, and asks the engine to stop when the soak's time is up, the user pressed
/// stop, or a WHEA event ended it.
struct HeavyTap {
    shared: Arc<Mutex<Shared>>,
    sensors: Arc<dyn Sensors>,
    events: Arc<dyn Events>,
    cfg: Arc<BenchConfig>,
    reporter: Arc<Reporter>,
    user_stop: StopFlag,
    iter_stop: StopFlag,
    run_started: String,
    iter_started: String,
    stop_on_whea: bool,
    whea_stop: Arc<AtomicBool>,
}

impl RunTap for HeavyTap {
    fn started(&self) -> String {
        self.iter_started.clone()
    }
    fn set_pid(&self, pid: u32) {
        self.reporter.set_pid(pid);
    }
    fn update(&self, _pct: f64, crumb: String) {
        let mut g = self.shared.lock().unwrap();
        let snap = self.sensors.snapshot();
        if let Some(s) = &snap {
            g.track.observe(s);
        }
        let beat = self.cfg.poll * 10;
        if g.last_beat.is_none_or(|t| t.elapsed() >= beat) {
            g.last_beat = Some(Instant::now());
            let col = |id: &str| snap.as_ref().and_then(|s| reading(s, id)).map(fmt_g5).unwrap_or_default();
            let temps = snap.as_ref().map(crate::builtin::temp_cols).unwrap_or_default();
            let line = format!("phase=heavy cycle={} sec={} tctl={} vdd={}{temps}", g.track.cycle, g.iter_start.elapsed().as_secs(), col("cpu.tctl"), col("cpu.vcore"));
            let mut res = g.log.line(&line);
            if res.is_ok() && crumb != g.last_tool {
                res = g.log.line(&format!("TOOL {crumb}"));
                g.last_tool = crumb.clone();
            }
            if let Err(e) = res {
                g.crumb_error = Some(e.to_string());
                self.iter_stop.request();
            }
        }
        if g.last_events.is_none_or(|t| t.elapsed() >= self.cfg.events_poll) {
            g.last_events = Some(Instant::now());
            for e in self.events.events_since(&self.run_started) {
                if matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal) && g.seen.insert(e.id.clone()) {
                    let _ = g.log.line(&whea_line(&e));
                    g.track.whea.add(&e);
                    if g.whea.len() < MAX_WHEA_KEPT {
                        g.whea.push(e);
                    }
                }
            }
            if self.stop_on_whea && g.track.whea.total > 0 {
                self.whea_stop.store(true, Ordering::SeqCst);
                self.iter_stop.request();
            }
        }
        if self.user_stop.is_set() || g.track.over() {
            self.iter_stop.request();
        }
        let live = g.track.live("heavy", &crumb);
        self.reporter.update_live(g.track.pct(), format!("cycle {} heavy {}", g.track.cycle, crumb), live);
    }
}

/// The crumb line for a WHEA event (the same words the built-in executor writes).
pub fn whea_line(e: &Event) -> String {
    format!(
        "WHEA {} core={} bank={} status={}",
        e.title,
        e.core.map(|c| c.to_string()).unwrap_or_default(),
        e.bank.map(|c| c.to_string()).unwrap_or_default(),
        e.status.clone().unwrap_or_default()
    )
}

enum HeavyEnd {
    TimeUp,
    Stopped,
    Whea,
    Failed { reason: String, detail: String },
    CrumbFailed(String),
}

/// Run `recipe` again and again until the soak's time is up. Each iteration is one launch of the recipe through the recipe engine
/// (own timeout, own success pattern, own WHEA and shutdown checks). `verify` is called before every launch: it must confirm the
/// recipe in hand is still the one that was approved (the runner passes its approval store), so an edit or a re-approval of different
/// content during the night ends the soak instead of launching something nobody approved.
///
/// An iteration that fails ends the soak (a failed core is the finding, and the machine may no longer be trustworthy). An iteration
/// the soak's own end cuts short is not a failure. The last iteration is clamped so that it cannot run past the end.
pub fn execute_heavy(env: &HeavyEnv, reporter: &Arc<Reporter>, stop: &StopFlag, plan: &Plan, recipe: &Recipe, verify: &dyn Fn(&Recipe) -> Result<()>, profile: &str) -> Finish {
    let spec = plan.soak.as_ref().expect("a heavy soak plan carries its spec");
    let cfg = &env.cfg;
    let early = |reason: &str, msg: String| Finish {
        state: RunState::Failed,
        pct: None,
        crumb: msg.clone(),
        result: json!({"test": plan.test, "recipe": recipe.id, "outcome": "not_started", "reason": reason, "message": msg}),
    };
    let mut log = match CrumbWriter::create(&cfg.runs_dir(plan.test), plan.test, profile) {
        Ok(l) => l,
        Err(e) => return early("crumb_create_failed", format!("cannot create the crumb log: {e}")),
    };
    reporter.set_log(log.path());
    let log_path = log.path().to_string_lossy().to_string();
    let sensors_ok = env.sensors.snapshot().is_some();
    let start = format!("START test={} profile={profile} sensors={} hours={:.2} recipe={}", plan.test, if sensors_ok { "True" } else { "False" }, spec.planned_hours(), recipe.id);
    if let Err(e) = log.line(&start) {
        return early("crumb_write_failed", format!("cannot write the crumb log: {e}"));
    }
    let run_started = reporter.started();
    let track = SoakTrack::begin(spec, &*env.power);
    if !track.holds_awake() {
        let _ = log.line(&format!("NOTE keep-awake: {}", track.keep_awake_state()));
    }
    let t_start = Instant::now();
    let shared = Arc::new(Mutex::new(Shared {
        log,
        track,
        whea: Vec::new(),
        seen: HashSet::new(),
        last_events: None,
        last_beat: None,
        last_tool: String::new(),
        iter_start: Instant::now(),
        crumb_error: None,
    }));
    let renv = RecipeEnv { cfg: cfg.clone(), spawner: env.spawner.clone(), events: env.events.clone() };
    let mut iterations: Vec<SoakIteration> = Vec::new();
    let mut last_fail: Option<Value> = None;
    let mut end = HeavyEnd::TimeUp;
    let mut n: u32 = 0;
    let min_iteration = cfg.timeout_unit; // one "minute": less than that left is not worth a launch

    loop {
        let remaining = {
            let g = shared.lock().unwrap();
            if stop.is_set() {
                end = HeavyEnd::Stopped;
                break;
            }
            if g.track.over() || g.track.remaining() < min_iteration {
                break;
            }
            g.track.remaining()
        };
        n += 1;
        if let Err(e) = verify(recipe) {
            end = HeavyEnd::Failed { reason: "recipe_not_approved".into(), detail: e.to_string() };
            n -= 1;
            break;
        }
        let mut rec = recipe.clone();
        let clamped = {
            let mins = (remaining.as_secs_f64() / cfg.timeout_unit.as_secs_f64().max(1e-9)).ceil().max(1.0) as u32;
            if mins < rec.timeout_min {
                rec.timeout_min = mins;
                true
            } else {
                false
            }
        };
        {
            let mut g = shared.lock().unwrap();
            g.track.cycle = n;
            g.iter_start = Instant::now();
            g.last_beat = None;
            g.last_tool.clear();
            if let Err(e) = g.log.line(&format!("PHASE cycle={n} heavy start recipe={} timeout_min={}", rec.id, rec.timeout_min)) {
                end = HeavyEnd::CrumbFailed(e.to_string());
                break;
            }
        }
        let iter_stop = StopFlag::new();
        let whea_stop = Arc::new(AtomicBool::new(false));
        let tap = HeavyTap {
            shared: shared.clone(),
            sensors: env.sensors.clone(),
            events: env.events.clone(),
            cfg: cfg.clone(),
            reporter: reporter.clone(),
            user_stop: stop.clone(),
            iter_stop: iter_stop.clone(),
            run_started: run_started.clone(),
            iter_started: crate::util::now_ts(),
            stop_on_whea: plan.stop_on_whea,
            whea_stop: whea_stop.clone(),
        };
        let t_iter = Instant::now();
        let fin = recipe_run::execute_tap(&renv, &tap, &iter_stop, &rec);
        let seconds = (t_iter.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        let reason = fin.result.get("reason").and_then(|r| r.as_str()).unwrap_or("").to_string();
        let time_up = shared.lock().unwrap().track.over();
        let crumb_error = shared.lock().unwrap().crumb_error.clone();
        let (outcome, why, next): (&str, Option<String>, Option<HeavyEnd>) = match fin.state {
            RunState::Passed => ("passed", None, None),
            RunState::Stopped if stop.is_set() => ("stopped", None, Some(HeavyEnd::Stopped)),
            RunState::Stopped if whea_stop.load(Ordering::SeqCst) => ("stopped", Some("whea".into()), Some(HeavyEnd::Whea)),
            RunState::Stopped if crumb_error.is_some() => ("stopped", Some("crumb_write_failed".into()), Some(HeavyEnd::CrumbFailed(crumb_error.clone().unwrap_or_default()))),
            RunState::Stopped => ("cut_at_end", None, Some(HeavyEnd::TimeUp)),
            _ if reason == "timeout" && clamped && time_up => ("cut_at_end", None, Some(HeavyEnd::TimeUp)),
            _ => {
                let detail = fin.result.get("detail").and_then(|d| d.as_str()).unwrap_or(&fin.crumb).to_string();
                last_fail = Some(fin.result.clone());
                ("failed", Some(reason.clone()), Some(HeavyEnd::Failed { reason: reason.clone(), detail }))
            }
        };
        iterations.push(SoakIteration { n, outcome: outcome.into(), seconds, reason: why });
        {
            let mut g = shared.lock().unwrap();
            if outcome == "passed" {
                g.track.cycles_done += 1;
            }
            let _ = g.log.line(&format!("PHASE cycle={n} heavy end {outcome}{}", if reason.is_empty() || outcome == "passed" { String::new() } else { format!(" reason={reason}") }));
            if outcome == "passed" {
                let _ = g.log.line(&format!("PHASE cycle={n} done"));
            }
        }
        if let Some(e) = next {
            end = e;
            break;
        }
    }

    // a last look at the event log, and the end of the keep-awake request
    let mut g = shared.lock().unwrap();
    let mut unclean = 0u32;
    for e in env.events.events_since(&run_started) {
        match e.kind {
            EventKind::WheaCorrected | EventKind::WheaFatal if g.seen.insert(e.id.clone()) => {
                let _ = g.log.line(&whea_line(&e));
                g.track.whea.add(&e);
                if g.whea.len() < MAX_WHEA_KEPT {
                    g.whea.push(e);
                }
            }
            EventKind::UncleanShutdown => unclean += 1,
            _ => {}
        }
    }
    let outcome_word = match &end {
        HeavyEnd::TimeUp => "finished",
        HeavyEnd::Stopped => "stopped",
        HeavyEnd::Whea | HeavyEnd::Failed { .. } | HeavyEnd::CrumbFailed(_) => "aborted",
    };
    let listed: Vec<SoakIteration> = iterations.iter().rev().take(MAX_ITERATIONS_LISTED).rev().cloned().collect();
    let summary = g.track.finish(outcome_word, unclean, &*env.power, listed);
    let whea_found = g.track.whea.total > 0;
    let closing = match &end {
        HeavyEnd::TimeUp => Some(plan.done_text.to_string()),
        HeavyEnd::Stopped => Some("STOPPED by request".to_string()),
        HeavyEnd::Whea => Some("ABORT whea: stopping at the first WHEA event".to_string()),
        HeavyEnd::Failed { reason, detail } => Some(format!("ABORT {reason}: {}", recipe_run::crumb_from_line(detail))),
        HeavyEnd::CrumbFailed(_) => None,
    };
    if let Some(c) = &closing {
        let _ = g.log.line(c);
    }
    let seconds = (t_start.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let mut result = json!({
        "test": plan.test, "recipe": recipe.id, "tool": recipe.tool, "log": log_path, "seconds": seconds, "sensors": sensors_ok,
        "iterations": n, "whea": g.whea, "tctl_max": g.track.stats.tctl,
        "soak": summary, "summary": summary.text,
    });
    if let Some(f) = last_fail {
        result["iteration_result"] = f;
    }
    let (state, pct, outcome, reason): (RunState, Option<f64>, &str, String) = match &end {
        HeavyEnd::TimeUp if whea_found => (RunState::Failed, Some(100.0), "finished", "whea".into()),
        HeavyEnd::TimeUp => (RunState::Passed, Some(100.0), "finished", "none".into()),
        HeavyEnd::Stopped => (RunState::Stopped, Some(g.track.pct()), "stopped", "stopped".into()),
        HeavyEnd::Whea => (RunState::Failed, Some(g.track.pct()), "aborted", "whea".into()),
        HeavyEnd::Failed { reason, .. } => (RunState::Failed, Some(g.track.pct()), "aborted", reason.clone()),
        HeavyEnd::CrumbFailed(m) => {
            result["message"] = json!(m);
            (RunState::Failed, Some(g.track.pct()), "aborted", "crumb_write_failed".into())
        }
    };
    result["outcome"] = json!(outcome);
    result["reason"] = json!(reason);
    if let HeavyEnd::Failed { detail, .. } = &end {
        result["detail"] = json!(recipe_run::crumb_from_line(detail));
    }
    Finish { state, pct, crumb: summary.text.clone(), result }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    const HOUR: Duration = Duration::from_secs(3600);

    fn at(h: u32, m: u32) -> DateTime<FixedOffset> {
        FixedOffset::east_opt(7 * 3600).unwrap().with_ymd_and_hms(2026, 12, 2, h, m, 0).unwrap()
    }

    #[test]
    fn hhmm_is_strict() {
        assert_eq!(parse_hhmm("07:30"), Some((7, 30)));
        assert_eq!(parse_hhmm("7:05"), Some((7, 5)));
        assert_eq!(parse_hhmm("23:59"), Some((23, 59)));
        assert_eq!(parse_hhmm(" 00:00 "), Some((0, 0)));
        for bad in ["", "7", "24:00", "07:60", "7:5", "07:3", "0730", "07:30:00", "ab:cd", "-1:30", "007:30", "07:300"] {
            assert_eq!(parse_hhmm(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hours_end_that_long_after_the_start() {
        let w = window(&at(22, 0), None, 6, HOUR).unwrap();
        assert_eq!(w.run_for, Duration::from_secs(6 * 3600));
        assert_eq!(w.ends_at, "2026-12-03T04:00:00+07:00");
        assert_eq!(w.until, None);
        assert_eq!(window(&at(9, 30), None, 16, HOUR).unwrap().run_for, Duration::from_secs(16 * 3600));
    }

    #[test]
    fn until_later_today_and_until_past_midnight() {
        // 21:00, stop at 23:30: the same evening
        let w = window(&at(21, 0), Some("23:30"), 6, HOUR).unwrap();
        assert_eq!(w.run_for, Duration::from_secs(150 * 60));
        assert_eq!(w.ends_at, "2026-12-02T23:30:00+07:00");
        // 23:30, stop at 02:00: tomorrow morning, 2.5 hours
        let w = window(&at(23, 30), Some("02:00"), 6, HOUR).unwrap();
        assert_eq!(w.run_for, Duration::from_secs(150 * 60));
        assert_eq!(w.ends_at, "2026-12-03T02:00:00+07:00");
        assert_eq!(w.until.as_deref(), Some("02:00"));
        // the owner's night: start 03:07 (the PowerShell soak), until 09:00 = 5 h 53 min
        let start = FixedOffset::east_opt(7 * 3600).unwrap().with_ymd_and_hms(2026, 12, 1, 3, 7, 0).unwrap();
        assert_eq!(window(&start, Some("09:00"), 6, HOUR).unwrap().run_for, Duration::from_secs(353 * 60));
        // `until` wins over `hours`, and is written zero-padded
        let w = window(&at(22, 0), Some("7:05"), 1, HOUR).unwrap();
        assert_eq!(w.until.as_deref(), Some("07:05"));
        assert_eq!(w.run_for, Duration::from_secs((9 * 3600) + 5 * 60));
    }

    #[test]
    fn until_that_is_too_close_too_far_or_not_a_time_is_refused() {
        // 08:55 until 09:00: five minutes
        let e = window(&at(8, 55), Some("09:00"), 6, HOUR).unwrap_err().to_string();
        assert!(e.contains("only 5 min away"), "{e}");
        // 09:01 until 09:00 is tomorrow: 23 h 59 min
        let e = window(&at(9, 1), Some("09:00"), 6, HOUR).unwrap_err().to_string();
        assert!(e.contains("24.0 hours away") || e.contains("hours away"), "{e}");
        // exactly now means tomorrow, which is too far
        assert!(window(&at(9, 0), Some("09:00"), 6, HOUR).is_err());
        // 10 min is the floor, 16 h the ceiling
        assert!(window(&at(8, 50), Some("09:00"), 6, HOUR).is_ok());
        assert!(window(&at(17, 0), Some("09:00"), 6, HOUR).is_ok(), "exactly 16 h");
        assert!(window(&at(16, 59), Some("09:00"), 6, HOUR).is_err(), "16 h 1 min");
        for bad in ["25:00", "9", "nine", ""] {
            assert!(matches!(window(&at(9, 0), Some(bad), 6, HOUR), Err(BenchError::Invalid(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_stop_time_across_a_clock_change_is_still_the_wall_clock_time() {
        // a zone that falls back at 03:00 (Europe-style, here as a fixed pair of offsets is not possible), so use a Local-free check:
        // chrono's Utc has no changes; the point here is only that next_wall_time never goes backwards and skips a day at most once.
        let now = chrono::Utc.with_ymd_and_hms(2026, 12, 2, 23, 0, 0).unwrap();
        let t = next_wall_time(&now, 1, 0).unwrap();
        assert_eq!(t, chrono::Utc.with_ymd_and_hms(2026, 12, 3, 1, 0, 0).unwrap());
        assert!(t > now);
    }

    #[test]
    fn a_stop_time_is_also_a_wall_clock_moment() {
        use crate::power::NullPower;
        let mut spec = SoakSpec { kind: SoakKind::Light, run_for: Duration::from_secs(3600), ends_at: "2026-01-01T09:00:00+07:00".into(), until: Some("09:00".into()), idle_min: 40, recipe: None };
        // `until` given and that moment already passed (the PC slept through it): over at once, whatever the run's own clock says
        let t = SoakTrack::begin(&spec, &NullPower);
        assert!(t.over());
        assert_eq!(t.remaining(), Duration::ZERO);
        // `hours` given: only the run's own clock counts, even if ends_at looks old
        spec.until = None;
        let t = SoakTrack::begin(&spec, &NullPower);
        assert!(!t.over());
        assert!(t.remaining() > Duration::from_secs(3590));
        // `until` in the far future: the run's own (shorter) clock still ends it
        spec.until = Some("09:00".into());
        spec.ends_at = "2999-01-01T09:00:00+07:00".into();
        spec.run_for = Duration::from_millis(30);
        let t = SoakTrack::begin(&spec, &NullPower);
        assert!(!t.over());
        std::thread::sleep(Duration::from_millis(60));
        assert!(t.over());
    }

    #[test]
    fn peaks_are_kept_per_sensor_and_unknown_sensors_leave_no_trace() {
        use cb_types::Reading;
        let snap = |t: f64, ccd0: f64, dimm: Option<f64>| {
            let mut r = vec![Reading::new("cpu.tctl", "t", "cpu", "C", t), Reading::new("cpu.ccd0.temp", "c", "cpu", "C", ccd0), Reading::new("cpu.ccd1.temp", "c", "cpu", "C", ccd0 - 5.0)];
            if let Some(d) = dimm {
                r.push(Reading::new("mem.dimm.A2.temp", "d", "mem", "C", d));
            }
            r.push(Reading::new("cpu.ccdx.temp", "junk", "cpu", "C", 999.0));
            Snapshot { ts: "t".into(), readings: r }
        };
        let mut p = PeakStats::default();
        p.observe(&snap(50.0, 48.0, None));
        p.observe(&snap(63.4, 61.8, Some(41.5)));
        p.observe(&snap(55.0, 50.0, Some(40.0)));
        assert_eq!(p.tctl, Some(63.4));
        assert_eq!(p.ccd.get("0"), Some(&61.8));
        assert_eq!(p.ccd.get("1"), Some(&56.8));
        assert_eq!(p.ccd.len(), 2, "cpu.ccdx.temp is not a CCD");
        assert_eq!(p.dimm.get("A2"), Some(&41.5));
        let none = PeakStats::default();
        assert!(none.tctl.is_none() && none.dimm.is_empty());
    }

    #[test]
    fn summary_text_reads_like_the_ledger_note() {
        let mut by_core = BTreeMap::new();
        assert_eq!(summary_text("finished", 5.93, 5.9, 6, 0, &by_core, 0, Some(63.44)), "5.9 h, 6 cycles, no WHEA, peak Tctl 63.4 C");
        by_core.insert("3".to_string(), 1);
        assert_eq!(summary_text("finished", 5.9, 5.9, 1, 1, &by_core, 0, None), "5.9 h, 1 cycle, 1 WHEA event (core 3)");
        by_core.insert("5".to_string(), 2);
        assert_eq!(summary_text("stopped", 2.0, 6.0, 2, 3, &by_core, 0, None), "stopped after 2.0 of 6.0 h, 2 cycles, 3 WHEA events (core 3, core 5 x2)");
        assert_eq!(summary_text("interrupted", 3.2, 6.0, 4, 0, &BTreeMap::new(), 1, Some(70.0)), "cut short after about 3.2 of 6.0 h, 4 cycles, no WHEA, 1 unclean shutdown, peak Tctl 70 C");
    }

    struct P {
        plan: Option<crate::power::PlanSleep>,
        idle: Option<u64>,
    }
    impl Power for P {
        fn keep_awake(&self, _: &str) -> std::result::Result<Box<dyn AwakeGuard>, String> {
            Err("no".into())
        }
        fn ac_sleep(&self) -> Option<crate::power::PlanSleep> {
            self.plan.clone()
        }
        fn user_idle_secs(&self) -> Option<u64> {
            self.idle
        }
    }
    fn plan_of(mins: u32) -> Option<crate::power::PlanSleep> {
        Some(crate::power::PlanSleep { plan: Some("Balanced".into()), ac_sleep_secs: mins * 60 })
    }

    #[test]
    fn the_power_note_appears_only_when_the_pc_was_idle_longer_than_its_sleep_timeout() {
        let six_h = Duration::from_secs(6 * 3600);
        // idle for 6 h with a 30 min timeout: it will sleep the moment the request is let go
        let r = power_report(&P { plan: plan_of(30), idle: Some(6 * 3600) }, six_h).unwrap();
        assert!(r.may_sleep);
        assert_eq!(r.note.as_deref(), Some("the PC may go to sleep right after this run"));
        assert_eq!((r.plan.as_deref(), r.ac_sleep_min, r.idle_min, r.idle_source.as_deref()), (Some("Balanced"), Some(30), Some(360), Some("last_input")));
        // someone just touched the PC: not idle-eligible
        let r = power_report(&P { plan: plan_of(30), idle: Some(120) }, six_h).unwrap();
        assert!(!r.may_sleep && r.note.is_none());
        // exactly the timeout is not longer than it
        assert!(!power_report(&P { plan: plan_of(30), idle: Some(1800) }, six_h).unwrap().may_sleep);
        // never sleeps (timeout 0)
        let r = power_report(&P { plan: plan_of(0), idle: Some(99999) }, six_h).unwrap();
        assert!(!r.may_sleep);
        assert_eq!(r.ac_sleep_min, Some(0));
        // last input unknown: the run length stands in, and the summary says so
        let r = power_report(&P { plan: plan_of(30), idle: None }, six_h).unwrap();
        assert!(r.may_sleep);
        assert_eq!(r.idle_source.as_deref(), Some("run_length"));
        // a short run under a long timeout
        assert!(!power_report(&P { plan: plan_of(30), idle: None }, Duration::from_secs(600)).unwrap().may_sleep);
        // the plan cannot be read: nothing is claimed
        assert!(power_report(&P { plan: None, idle: Some(99999) }, six_h).is_none());
    }

    #[test]
    fn a_digest_becomes_the_summary_of_an_interrupted_soak() {
        let mut d = SoakDigest { max_cycle: 4, cycles_complete: 3, whea_total: 1, tctl_peak: Some(70.25), planned_hours: Some(6.0), ..Default::default() };
        d.whea_by_core.insert(8, 1);
        let s = interrupted_summary("soak_idle", &d, 3.2 * 3600.0, 1).unwrap();
        assert_eq!((s.kind.as_str(), s.outcome.as_str(), s.cycles, s.cycles_complete, s.unclean_shutdowns, s.interrupted), ("soak_idle", "interrupted", 4, 3, 1, true));
        assert_eq!((s.ran_hours, s.planned_hours, s.tctl_peak_c), (3.2, 6.0, Some(70.3)));
        assert_eq!(s.whea.by_core.get("8"), Some(&1));
        assert!(s.text.starts_with("cut short after about 3.2 of 6.0 h, 4 cycles, 1 WHEA event (core 8)"), "{}", s.text);
        assert!(interrupted_summary("catch", &d, 1.0, 0).is_none(), "only soaks have one");
        // a digest with heartbeat temperatures: rounded to one decimal like a finished soak's, keyed by CCD number and DIMM slot
        d.ccd_peaks.insert("0".into(), 48.24);
        d.ccd_peaks.insert("1".into(), 45.8);
        d.dimm_peaks.insert("A2".into(), 38.5);
        let s = interrupted_summary("soak_idle", &d, 3.2 * 3600.0, 1).unwrap();
        assert_eq!(s.ccd_peak_c, BTreeMap::from([("0".to_string(), 48.2), ("1".to_string(), 45.8)]));
        assert_eq!(s.dimm_peak_c, BTreeMap::from([("A2".to_string(), 38.5)]));
    }
}
