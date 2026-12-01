//! Built-in tests as data: a `Plan` is a list of phases (load shape + seconds). The executor in `builtin` walks any
//! plan the same way, writing a crumb every tick, so catch, idle, screen and vmap share one safe loop.
//!
//! | id | ported from | what it does |
//! |---|---|---|
//! | `catch` | `core-catch.ps1` | one core at a time: full 8 s, burst 16 s (25 ms per 100 ms), tick 8 s (5 ms per 100 ms), rest 6 s |
//! | `screen` | mockup "Quick per-core screen" | verified compute on one core at a time |
//! | `idle` | mockup "Idle-transition test" | short bursts, then idle, per core, over and over |
//! | `vmap` | `vmap-run.ps1` + `vmap-analyze.ps1` | idle, bursty and N-thread load steps with sensor sampling |
//! | `probe` | contract 0.2 "Core probe" | per core: 4 s rest, then `seconds_per_core` of a pinned load (`load`: spin, heavy or low) on both SMT siblings (2 threads); sensors averaged per core |
//! | `soak_light` | `soak-overnight.ps1` | cycles of catch rounds then plain idle, until a stop time (see `soak`) |
//! | `soak_idle` | idle-transition test | cycles of idle-transition rounds then plain idle |
//! | `soak_heavy` | contract 0.2 "Overnight soaks" | one approved external recipe, again and again (no phases: see `soak::execute_heavy`) |

use crate::config::BenchConfig;
use crate::error::{BenchError, Result};
use crate::load::{Kernel, LoadSpec};
use crate::probe::{ProbeLoad, ProbeSpec, LOAD_LABEL, LOW_CAP_DEFAULT_PCT, LOW_CAP_MAX_PCT, LOW_CAP_MIN_PCT, REST_LABEL, REST_SECS};
use crate::soak::{self, SoakKind, SoakSpec, IDLE_LABEL};
use crate::topology::Topology;
use cb_types::TestDef;
use chrono::{DateTime, TimeZone};
use serde_json::{json, Map, Value};

#[derive(Clone, Debug)]
pub struct Phase {
    pub label: String,
    pub round: Option<u32>,
    pub core: Option<u32>,
    pub secs: u32,
    /// `None` = idle phase (rest, gap): nothing runs.
    pub load: Option<LoadSpec>,
    /// Crumb line written after the phase, e.g. `round=3 complete`.
    pub after: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub test: &'static str,
    pub rounds: Option<u32>,
    pub cores: Vec<u32>,
    pub phases: Vec<Phase>,
    /// Text of the closing DONE line.
    pub done_text: &'static str,
    /// Record sensor columns into a CSV (vmap).
    pub record_csv: bool,
    /// Stop at the first WHEA event instead of finishing the plan.
    pub stop_on_whea: bool,
    /// Collect per-core sensor means from the load phases (the core probe).
    pub probe: Option<ProbeSpec>,
    /// An overnight soak: `phases` is then ONE cycle, walked again and again until `run_for` has passed.
    pub soak: Option<SoakSpec>,
}

impl Plan {
    /// Seconds of one pass over the phases (for a soak: one cycle).
    pub fn total_secs(&self) -> u64 {
        self.phases.iter().map(|p| p.secs as u64).sum()
    }
    pub fn max_threads(&self) -> usize {
        self.phases.iter().filter_map(|p| p.load.as_ref()).map(|l| l.thread_count()).max().unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Parameter parsing

/// Strict view of a params object: every key must be read, anything left over is an error.
pub struct Params {
    map: Map<String, Value>,
}

impl Params {
    pub fn new(v: &Value) -> Result<Self> {
        match v {
            Value::Null => Ok(Params { map: Map::new() }),
            Value::Object(m) => Ok(Params { map: m.clone() }),
            _ => Err(BenchError::invalid("params must be an object")),
        }
    }

    pub fn int(&mut self, name: &str, default: i64, min: i64, max: i64) -> Result<i64> {
        match self.map.remove(name) {
            None | Some(Value::Null) => Ok(default),
            Some(v) => {
                let n = v.as_i64().ok_or_else(|| BenchError::invalid(format!("{name} must be an integer")))?;
                if n < min || n > max {
                    return Err(BenchError::invalid(format!("{name} must be between {min} and {max}")));
                }
                Ok(n)
            }
        }
    }

    pub fn bool(&mut self, name: &str, default: bool) -> Result<bool> {
        match self.map.remove(name) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(b)) => Ok(b),
            Some(_) => Err(BenchError::invalid(format!("{name} must be true or false"))),
        }
    }

    /// `"all"` (or absent) means the default order; otherwise a non-empty list of core numbers below `core_count`.
    pub fn core_list(&mut self, name: &str, topo: &Topology) -> Result<Vec<u32>> {
        let default: Vec<u32> = topo.default_core_order().into_iter().map(|c| c as u32).collect();
        match self.map.remove(name) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::String(s)) if s == "all" => Ok(default),
            Some(Value::Array(a)) => {
                if a.is_empty() {
                    return Err(BenchError::invalid(format!("{name} must not be empty")));
                }
                let mut out = Vec::new();
                for v in a {
                    let n = v.as_u64().ok_or_else(|| BenchError::invalid(format!("{name} must hold core numbers")))?;
                    if n as usize >= topo.core_count() {
                        return Err(BenchError::invalid(format!("core {n} does not exist (this CPU has {} cores)", topo.core_count())));
                    }
                    if out.contains(&(n as u32)) {
                        return Err(BenchError::invalid(format!("core {n} listed twice")));
                    }
                    out.push(n as u32);
                }
                Ok(out)
            }
            Some(_) => Err(BenchError::invalid(format!("{name} must be \"all\" or a list of core numbers"))),
        }
    }

    /// Text that must be one of `options`; absent, null or empty is `default`.
    pub fn choice(&mut self, name: &str, default: &'static str, options: &[&'static str]) -> Result<&'static str> {
        match self.opt_string(name)? {
            None => Ok(default),
            Some(v) => options
                .iter()
                .find(|o| **o == v)
                .copied()
                .ok_or_else(|| BenchError::invalid(format!("{name} must be one of {}", options.iter().map(|o| format!("\"{o}\"")).collect::<Vec<_>>().join(", ")))),
        }
    }

    /// Optional text: absent, null or empty is `None`.
    pub fn opt_string(&mut self, name: &str) -> Result<Option<String>> {
        match self.map.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.trim().to_string())),
            Some(_) => Err(BenchError::invalid(format!("{name} must be text"))),
        }
    }

    /// Required text.
    pub fn string(&mut self, name: &str) -> Result<String> {
        self.opt_string(name)?.ok_or_else(|| BenchError::invalid(format!("{name} is required")))
    }

    pub fn finish(self) -> Result<()> {
        if let Some(k) = self.map.keys().next() {
            return Err(BenchError::invalid(format!("unknown param \"{k}\"")));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Test definitions (bench.tests)

pub const BUILTIN_IDS: [&str; 8] = ["catch", "screen", "idle", "vmap", "probe", "soak_light", "soak_idle", "soak_heavy"];

pub fn builtin_defs() -> Vec<TestDef> {
    let cores = json!({"type": "int_list", "default": "all"});
    let until = json!({"type": "time", "format": "HH:MM", "optional": true});
    let hours = json!({"type": "int", "default": 6, "min": 1, "max": 16});
    vec![
        TestDef {
            id: "catch".into(),
            name: "Catch test".into(),
            kind: "builtin".into(),
            params: json!({
                "rounds": {"type": "int", "default": 4, "min": 1, "max": 48},
                "cores": cores,
                "stop_on_whea": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("quick".into()),
        },
        TestDef {
            id: "screen".into(),
            name: "Quick per-core screen".into(),
            kind: "builtin".into(),
            params: json!({
                "seconds_per_core": {"type": "int", "default": 30, "min": 5, "max": 600},
                "rounds": {"type": "int", "default": 1, "min": 1, "max": 12},
                "cores": cores,
                "stop_on_whea": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("quick".into()),
        },
        TestDef {
            id: "idle".into(),
            name: "Idle-transition test".into(),
            kind: "builtin".into(),
            params: json!({
                "rounds": {"type": "int", "default": 1, "min": 1, "max": 24},
                "cores": cores,
                "stop_on_whea": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("quick".into()),
        },
        TestDef {
            id: "vmap".into(),
            name: "Voltage / clock map".into(),
            kind: "builtin".into(),
            params: json!({
                "quick": {"type": "bool", "default": true},
                "all_levels": {"type": "bool", "default": false},
                "per_core": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("quick".into()),
        },
        TestDef {
            id: "probe".into(),
            name: "Core probe".into(),
            kind: "builtin".into(),
            params: json!({
                "seconds_per_core": {"type": "int", "default": 15, "min": 8, "max": 60},
                "cores": cores,
                "load": {"type": "choice", "options": ["spin", "heavy", "low"], "default": "spin"},
                "low_cap_pct": {"type": "int", "default": LOW_CAP_DEFAULT_PCT, "min": LOW_CAP_MIN_PCT, "max": LOW_CAP_MAX_PCT}
            }),
            destructive: false,
            group: Some("quick".into()),
        },
        TestDef {
            id: "soak_light".into(),
            name: "Overnight light soak".into(),
            kind: "builtin".into(),
            params: json!({
                "until": until, "hours": hours,
                "catch_rounds": {"type": "int", "default": 2, "min": 1, "max": 8},
                "idle_min": {"type": "int", "default": 40, "min": 5, "max": 120},
                "cores": cores,
                "stop_on_whea": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("soak".into()),
        },
        TestDef {
            id: "soak_idle".into(),
            name: "Overnight idle-transition soak".into(),
            kind: "builtin".into(),
            params: json!({
                "until": until, "hours": hours,
                "rounds": {"type": "int", "default": 1, "min": 1, "max": 8},
                "idle_min": {"type": "int", "default": 20, "min": 5, "max": 120},
                "cores": cores,
                "stop_on_whea": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("soak".into()),
        },
        TestDef {
            id: "soak_heavy".into(),
            name: "Overnight heavy soak".into(),
            kind: "builtin".into(),
            params: json!({
                "recipe": {"type": "recipe"},
                "until": until, "hours": hours,
                "stop_on_whea": {"type": "bool", "default": false}
            }),
            destructive: false,
            group: Some("soak".into()),
        },
    ]
}

// ---------------------------------------------------------------------------------------------------------------------
// Plan builders

fn rest(label: &str, round: Option<u32>, core: Option<u32>, secs: u32, after: Option<String>) -> Phase {
    Phase { label: label.into(), round, core, secs, load: None, after }
}

pub fn build_plan(test: &str, params: &Value, cfg: &BenchConfig) -> Result<Plan> {
    build_plan_at(test, params, cfg, &chrono::Local::now())
}

/// [`build_plan`] with the clock given: the soaks work out their end time from `now` (tests pass a fixed time).
pub fn build_plan_at<Tz: TimeZone>(test: &str, params: &Value, cfg: &BenchConfig, now: &DateTime<Tz>) -> Result<Plan>
where
    Tz::Offset: std::fmt::Display,
{
    let mut p = Params::new(params)?;
    let topo = &cfg.topology;
    let plan = match test {
        "catch" => catch_plan(&mut p, topo)?,
        "screen" => screen_plan(&mut p, topo)?,
        "idle" => idle_plan(&mut p, topo)?,
        "vmap" => vmap_plan(&mut p, topo)?,
        "probe" => probe_plan(&mut p, topo, cfg.ccds())?,
        "soak_light" => soak_light_plan(&mut p, topo, now, cfg.soak_hour)?,
        "soak_idle" => soak_idle_plan(&mut p, topo, now, cfg.soak_hour)?,
        "soak_heavy" => soak_heavy_plan(&mut p, now, cfg.soak_hour)?,
        other => return Err(BenchError::NotFound(format!("test {other}"))),
    };
    p.finish()?;
    if plan.max_threads() > cfg.max_load_threads {
        return Err(BenchError::limit(
            "max_load_threads",
            format!("this test needs {} load threads, the cap is {}", plan.max_threads(), cfg.max_load_threads),
        ));
    }
    Ok(plan)
}

fn cpu_of(topo: &Topology, core: u32) -> usize {
    topo.first_cpu(core as usize).expect("core validated against topology")
}

/// Every logical CPU of `core` (its SMT siblings), ascending; never empty for a core validated against the topology.
fn siblings_of(topo: &Topology, core: u32) -> Vec<usize> {
    let mut cpus = topo.cores.get(core as usize).cloned().unwrap_or_default();
    cpus.sort_unstable();
    assert!(!cpus.is_empty(), "core validated against topology");
    cpus
}

/// The phases of the catch test: for each round, for each core, four phases (full / burst / tick / rest), as `core-catch.ps1`.
/// The last phase of each round carries the `round=N complete` marker.
pub fn catch_phases(topo: &Topology, rounds: u32, cores: &[u32]) -> Vec<Phase> {
    let mut phases = Vec::new();
    for r in 1..=rounds {
        for &c in cores {
            let cpu = cpu_of(topo, c);
            let k = Kernel::Spin;
            phases.push(Phase { label: "full".into(), round: Some(r), core: Some(c), secs: 8, load: Some(LoadSpec::pinned(cpu, 100, 100, k)), after: None });
            phases.push(Phase { label: "burst".into(), round: Some(r), core: Some(c), secs: 16, load: Some(LoadSpec::pinned(cpu, 25, 100, k)), after: None });
            phases.push(Phase { label: "tick".into(), round: Some(r), core: Some(c), secs: 8, load: Some(LoadSpec::pinned(cpu, 5, 100, k)), after: None });
            phases.push(rest("rest", Some(r), Some(c), 6, None));
        }
        phases.last_mut().unwrap().after = Some(format!("round={r} complete"));
    }
    phases
}

/// The catch test: for each round, for each core, four phases (full / burst / tick / rest), as `core-catch.ps1`.
pub fn catch_plan(p: &mut Params, topo: &Topology) -> Result<Plan> {
    let rounds = p.int("rounds", 4, 1, 48)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let phases = catch_phases(topo, rounds, &cores);
    Ok(Plan { test: "catch", rounds: Some(rounds), cores, phases, done_text: "DONE all rounds finished, no freeze", record_csv: false, stop_on_whea, probe: None, soak: None })
}

/// Quick per-core screen: continuous verified compute on one core at a time.
pub fn screen_plan(p: &mut Params, topo: &Topology) -> Result<Plan> {
    let secs = p.int("seconds_per_core", 30, 5, 600)? as u32;
    let rounds = p.int("rounds", 1, 1, 12)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let mut phases = Vec::new();
    for r in 1..=rounds {
        for &c in &cores {
            let cpu = cpu_of(topo, c);
            phases.push(Phase { label: "check".into(), round: Some(r), core: Some(c), secs, load: Some(LoadSpec::pinned(cpu, 100, 100, Kernel::Check)), after: None });
            phases.push(rest("rest", Some(r), Some(c), 2, None));
        }
        phases.last_mut().unwrap().after = Some(format!("round={r} complete"));
    }
    Ok(Plan { test: "screen", rounds: Some(rounds), cores, phases, done_text: "DONE all cores checked, no mismatch", record_csv: false, stop_on_whea, probe: None, soak: None })
}

/// The burst shapes the idle-transition test cycles through on each core: (label, ms of work, period in ms).
pub const IDLE_PATTERNS: [(&str, u32, u32); 4] = [("b10", 10, 250), ("b50", 50, 500), ("b200", 200, 1000), ("b1000", 1000, 3000)];

/// The phases of the idle-transition test: per round, per core, the four burst shapes then a rest.
pub fn idle_transition_phases(topo: &Topology, rounds: u32, cores: &[u32]) -> Vec<Phase> {
    let mut phases = Vec::new();
    for r in 1..=rounds {
        for &c in cores {
            let cpu = cpu_of(topo, c);
            for (label, on, period) in IDLE_PATTERNS {
                phases.push(Phase { label: label.into(), round: Some(r), core: Some(c), secs: 25, load: Some(LoadSpec::pinned(cpu, on, period, Kernel::Spin)), after: None });
            }
            phases.push(rest("rest", Some(r), Some(c), 6, None));
        }
        phases.last_mut().unwrap().after = Some(format!("round={r} complete"));
    }
    phases
}

/// Idle-transition test: bursts of 10 ms to 1 s followed by idle, so the core keeps dropping into the low
/// Curve Shaper bands. One core at a time (one load thread).
pub fn idle_plan(p: &mut Params, topo: &Topology) -> Result<Plan> {
    let rounds = p.int("rounds", 1, 1, 24)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let phases = idle_transition_phases(topo, rounds, &cores);
    Ok(Plan { test: "idle", rounds: Some(rounds), cores, phases, done_text: "DONE all rounds finished, no freeze", record_csv: false, stop_on_whea, probe: None, soak: None })
}

/// Voltage / clock map. Steps and durations follow `vmap-run.ps1` (`quick` = its `-Quick` timings). By default only
/// the load levels the mockup lists (1 thread, 4 threads, all threads); `all_levels` runs the script's 1, 2, 4, 8, 16, 32;
/// `per_core` adds each core alone.
pub fn vmap_plan(p: &mut Params, topo: &Topology) -> Result<Plan> {
    let quick = p.bool("quick", true)?;
    let all_levels = p.bool("all_levels", false)?;
    let per_core = p.bool("per_core", false)?;
    let logical = topo.logical_count();
    let t = if quick { 20 } else { 40 };
    let mut phases = Vec::new();
    let step = |phases: &mut Vec<Phase>, label: &str, secs: u32, load: Option<LoadSpec>, gap: u32| {
        phases.push(Phase { label: label.into(), round: None, core: None, secs, load, after: None });
        if gap > 0 {
            phases.push(Phase { label: "gap".into(), round: None, core: None, secs: gap, load: None, after: None });
        }
    };
    step(&mut phases, "idle", if quick { 30 } else { 90 }, None, 0);
    step(&mut phases, "burst1T-25", t, Some(LoadSpec::unpinned(1, 25, 100, Kernel::Spin)), 15);
    step(&mut phases, "burst4T-25", t, Some(LoadSpec::unpinned(4.min(logical), 25, 100, Kernel::Spin)), 15);
    step(&mut phases, "burst8T-10", t, Some(LoadSpec::unpinned(8.min(logical), 10, 100, Kernel::Spin)), 15);
    let levels: Vec<usize> = if all_levels { vec![1, 2, 4, 8, 16, 32] } else { vec![1, 4, logical] };
    let mut seen = Vec::new();
    for n in levels {
        let n = n.min(logical);
        if n == 0 || seen.contains(&n) {
            continue;
        }
        seen.push(n);
        step(&mut phases, &format!("load-{n}T"), t, Some(LoadSpec::unpinned(n, 100, 100, Kernel::Spin)), 20);
    }
    let mut cores = Vec::new();
    if per_core {
        for c in 0..topo.core_count() as u32 {
            cores.push(c);
            let cpu = cpu_of(topo, c);
            step(&mut phases, &format!("core{c}"), if quick { 10 } else { 20 }, Some(LoadSpec::pinned(cpu, 100, 100, Kernel::Spin)), 5);
        }
    }
    step(&mut phases, "idle-end", 30, None, 0);
    Ok(Plan { test: "vmap", rounds: None, cores, phases, done_text: "DONE all steps finished", record_csv: true, stop_on_whea: false, probe: None, soak: None })
}

/// The core probe: for each core, `REST_SECS` of rest, then `seconds_per_core` of a pinned spin load at 100 % on BOTH logical CPUs of the
/// core (one thread per SMT sibling, taken from the topology; one thread on a CPU without SMT). One core at a time, two load threads
/// (so `max_load_threads` below 2 refuses the plan), nothing destructive. The executor averages the loaded core's sensors over the
/// steps after the first `SETTLE_SECS` of the load (see `probe`). `ccds` (0 = unknown) is how many CCDs the CPU has. Cores run in
/// the default order (CCD1 first on a 9950X, like the catch test); the result lists them by core number.
///
/// `load` picks what runs on the core: `"spin"` (default), `"heavy"` (the AVX2/FMA vector kernel) or `"low"` (the spin, with the power plan's maximum
/// processor state capped at `low_cap_pct` percent, 20..=90, default 50; the executor puts the cap on before the first core and takes it off on
/// every way out). `low_cap_pct` is read with every load and only used by `"low"`.
pub fn probe_plan(p: &mut Params, topo: &Topology, ccds: u32) -> Result<Plan> {
    let secs = p.int("seconds_per_core", 15, 8, 60)? as u32;
    let cores = p.core_list("cores", topo)?;
    let kind = p.choice("load", "spin", &["spin", "heavy", "low"])?;
    let cap = p.int("low_cap_pct", LOW_CAP_DEFAULT_PCT as i64, LOW_CAP_MIN_PCT as i64, LOW_CAP_MAX_PCT as i64)? as u32;
    let load = match kind {
        "heavy" => ProbeLoad::Heavy,
        "low" => ProbeLoad::Low { cap_pct: cap },
        _ => ProbeLoad::Spin,
    };
    let mut phases = Vec::new();
    let mut threads_per_core = 1usize;
    for &c in &cores {
        let cpus = siblings_of(topo, c);
        threads_per_core = threads_per_core.max(cpus.len());
        phases.push(rest(REST_LABEL, None, Some(c), REST_SECS, None));
        phases.push(Phase { label: LOAD_LABEL.into(), round: None, core: Some(c), secs, load: Some(LoadSpec::pinned_set(cpus, 100, 100, load.kernel())), after: None });
    }
    let spec = ProbeSpec::spin(secs, topo.core_count() as u32, ccds, threads_per_core as u32).with_load(load);
    Ok(Plan { test: "probe", rounds: None, cores, phases, done_text: "DONE all cores probed", record_csv: false, stop_on_whea: false, probe: Some(spec), soak: None })
}

// ---------------------------------------------------------------------------------------------------------------------
// Overnight soaks

/// `until` / `hours`, the time half of every soak's params.
fn soak_window<Tz: TimeZone>(p: &mut Params, now: &DateTime<Tz>, hour: std::time::Duration) -> Result<soak::Window>
where
    Tz::Offset: std::fmt::Display,
{
    let until = p.opt_string("until")?;
    let hours = p.int("hours", 6, 1, soak::MAX_HOURS as i64)? as u32;
    soak::window(now, until.as_deref(), hours, hour)
}

fn idle_gap(idle_min: u32) -> Phase {
    rest(IDLE_LABEL, None, None, idle_min * 60, None)
}

/// `soak_light`: one cycle = `catch_rounds` rounds of the catch test, then `idle_min` minutes of plain idle; repeated until the end.
/// What the owner's PowerShell soak did on the night of 2026-12-01 (2 catch rounds + 40 min idle, 6 cycles).
pub fn soak_light_plan<Tz: TimeZone>(p: &mut Params, topo: &Topology, now: &DateTime<Tz>, hour: std::time::Duration) -> Result<Plan>
where
    Tz::Offset: std::fmt::Display,
{
    let win = soak_window(p, now, hour)?;
    let catch_rounds = p.int("catch_rounds", 2, 1, 8)? as u32;
    let idle_min = p.int("idle_min", 40, 5, 120)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let mut phases = catch_phases(topo, catch_rounds, &cores);
    phases.push(idle_gap(idle_min));
    let spec = SoakSpec { kind: SoakKind::Light, run_for: win.run_for, ends_at: win.ends_at, until: win.until, idle_min, recipe: None };
    Ok(Plan { test: "soak_light", rounds: Some(catch_rounds), cores, phases, done_text: "DONE soak finished, no freeze", record_csv: false, stop_on_whea, probe: None, soak: Some(spec) })
}

/// `soak_idle`: one cycle = `rounds` rounds of the idle-transition test, then `idle_min` minutes of plain idle.
pub fn soak_idle_plan<Tz: TimeZone>(p: &mut Params, topo: &Topology, now: &DateTime<Tz>, hour: std::time::Duration) -> Result<Plan>
where
    Tz::Offset: std::fmt::Display,
{
    let win = soak_window(p, now, hour)?;
    let rounds = p.int("rounds", 1, 1, 8)? as u32;
    let idle_min = p.int("idle_min", 20, 5, 120)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let mut phases = idle_transition_phases(topo, rounds, &cores);
    phases.push(idle_gap(idle_min));
    let spec = SoakSpec { kind: SoakKind::IdleTransition, run_for: win.run_for, ends_at: win.ends_at, until: win.until, idle_min, recipe: None };
    Ok(Plan { test: "soak_idle", rounds: Some(rounds), cores, phases, done_text: "DONE soak finished, no freeze", record_csv: false, stop_on_whea, probe: None, soak: Some(spec) })
}

/// `soak_heavy`: no phases of its own; the plan only carries the time and the id of the recipe (`soak::execute_heavy` launches it).
/// Whether that recipe exists and is approved is the runner's check, made at launch and again before every iteration.
pub fn soak_heavy_plan<Tz: TimeZone>(p: &mut Params, now: &DateTime<Tz>, hour: std::time::Duration) -> Result<Plan>
where
    Tz::Offset: std::fmt::Display,
{
    let recipe = p.string("recipe")?;
    let win = soak_window(p, now, hour)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let spec = SoakSpec { kind: SoakKind::Heavy, run_for: win.run_for, ends_at: win.ends_at, until: win.until, idle_min: 0, recipe: Some(recipe) };
    Ok(Plan { test: "soak_heavy", rounds: None, cores: Vec::new(), phases: Vec::new(), done_text: "DONE soak finished, no freeze", record_csv: false, stop_on_whea, probe: None, soak: Some(spec) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> BenchConfig {
        BenchConfig::new(std::env::temp_dir().join("cb-plan-test"), Topology::uniform(16, 2))
    }

    #[test]
    fn catch_defaults_match_the_contract_and_the_powershell_tool() {
        let plan = build_plan("catch", &json!({}), &cfg()).unwrap();
        assert_eq!(plan.rounds, Some(4));
        assert_eq!(plan.cores, vec![8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7]);
        // 4 rounds x 16 cores x (8 + 16 + 8 + 6) seconds
        assert_eq!(plan.total_secs(), 4 * 16 * 38);
        let first: Vec<_> = plan.phases[..4].iter().map(|p| (p.label.as_str(), p.secs, p.core)).collect();
        assert_eq!(first, vec![("full", 8, Some(8)), ("burst", 16, Some(8)), ("tick", 8, Some(8)), ("rest", 6, Some(8))]);
        // first core 8 -> logical CPU 16 on a 2-thread-per-core part
        let l = plan.phases[0].load.as_ref().unwrap();
        assert_eq!(l.cpus, Some(vec![16]));
        assert!(l.continuous());
        let b = plan.phases[1].load.as_ref().unwrap();
        assert_eq!((b.on_ms, b.period_ms), (25, 100));
        let t = plan.phases[2].load.as_ref().unwrap();
        assert_eq!((t.on_ms, t.period_ms), (5, 100));
        assert!(plan.phases[3].load.is_none());
        assert_eq!(plan.max_threads(), 1, "catch never uses more than one load thread");
        // a round-complete marker after the last phase of each round
        assert_eq!(plan.phases.iter().filter(|p| p.after.is_some()).count(), 4);
        assert_eq!(plan.phases.last().unwrap().after.as_deref(), Some("round=4 complete"));
    }

    #[test]
    fn param_validation() {
        let c = cfg();
        assert!(matches!(build_plan("catch", &json!({"rounds": 0}), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("catch", &json!({"rounds": 49}), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("catch", &json!({"cores": [16]}), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("catch", &json!({"cores": [1, 1]}), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("catch", &json!({"cores": []}), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("catch", &json!({"bogus": 1}), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("catch", &json!([1]), &c), Err(BenchError::Invalid(_))));
        assert!(matches!(build_plan("nope", &json!({}), &c), Err(BenchError::NotFound(_))));
        let ok = build_plan("catch", &json!({"rounds": 1, "cores": [3, 5], "stop_on_whea": true}), &c).unwrap();
        assert_eq!(ok.cores, vec![3, 5]);
        assert!(ok.stop_on_whea);
        assert_eq!(ok.total_secs(), 2 * 38);
        assert!(build_plan("catch", &json!({"cores": "all"}), &c).is_ok());
        assert!(build_plan("catch", &Value::Null, &c).is_ok());
    }

    #[test]
    fn thread_cap_refuses_a_big_plan_before_anything_runs() {
        let mut c = cfg();
        c.max_load_threads = 1;
        // vmap needs 4 and 32 threads
        match build_plan("vmap", &json!({}), &c) {
            Err(BenchError::LimitRefused { limit, .. }) => assert_eq!(limit, "max_load_threads"),
            other => panic!("{other:?}"),
        }
        // single-thread tests are fine
        assert!(build_plan("catch", &json!({}), &c).is_ok());
        assert!(build_plan("screen", &json!({}), &c).is_ok());
        assert!(build_plan("idle", &json!({}), &c).is_ok());
    }

    #[test]
    fn screen_and_idle_shapes() {
        let c = cfg();
        let s = build_plan("screen", &json!({}), &c).unwrap();
        // 16 cores x (30 s check + 2 s rest) = 8.5 min, the mockup's "about 8 min"
        assert_eq!(s.total_secs(), 16 * 32);
        assert_eq!(s.phases[0].load.as_ref().unwrap().kernel, Kernel::Check);
        let i = build_plan("idle", &json!({}), &c).unwrap();
        // 16 cores x (4 x 25 s + 6 s) = 28 min, the mockup's "30 min"
        assert_eq!(i.total_secs(), 16 * 106);
        assert_eq!(i.max_threads(), 1);
    }

    #[test]
    fn vmap_steps_follow_the_script() {
        let c = cfg();
        let v = build_plan("vmap", &json!({}), &c).unwrap();
        let labels: Vec<_> = v.phases.iter().filter(|p| p.label != "gap").map(|p| p.label.as_str()).collect();
        assert_eq!(labels, vec!["idle", "burst1T-25", "burst4T-25", "burst8T-10", "load-1T", "load-4T", "load-32T", "idle-end"]);
        assert_eq!(v.max_threads(), 32);
        assert!(v.record_csv);
        let full = build_plan("vmap", &json!({"all_levels": true, "per_core": true, "quick": false}), &c).unwrap();
        let labels: Vec<_> = full.phases.iter().filter(|p| p.label.starts_with("load-")).map(|p| p.label.as_str()).collect();
        assert_eq!(labels, vec!["load-1T", "load-2T", "load-4T", "load-8T", "load-16T", "load-32T"]);
        assert_eq!(full.phases.iter().filter(|p| p.label.starts_with("core")).count(), 16);
        // core N alone is pinned to the first thread of core N
        let c5 = full.phases.iter().find(|p| p.label == "core5").unwrap();
        assert_eq!(c5.load.as_ref().unwrap().cpus, Some(vec![10]));
    }

    #[test]
    fn test_defs_cover_the_mockup_list() {
        let ids: Vec<_> = builtin_defs().into_iter().map(|d| d.id).collect();
        assert_eq!(ids, BUILTIN_IDS);
        let catch = &builtin_defs()[0];
        assert_eq!(catch.params["rounds"], json!({"type": "int", "default": 4, "min": 1, "max": 48}));
        assert_eq!(catch.params["cores"], json!({"type": "int_list", "default": "all"}));
        let probe = builtin_defs().into_iter().find(|d| d.id == "probe").unwrap();
        assert_eq!((probe.name.as_str(), probe.destructive), ("Core probe", false));
        assert_eq!(probe.params["seconds_per_core"], json!({"type": "int", "default": 15, "min": 8, "max": 60}));
        assert_eq!(probe.params["cores"], json!({"type": "int_list", "default": "all"}));
        // the load options (contract 0.2 "Core probe"): a choice and the cap of the low load
        assert_eq!(probe.params["load"], json!({"type": "choice", "options": ["spin", "heavy", "low"], "default": "spin"}));
        assert_eq!(probe.params["low_cap_pct"], json!({"type": "int", "default": 50, "min": 20, "max": 90}));
        assert_eq!(probe.params.as_object().unwrap().len(), 4, "the contract's four params and nothing else");
    }

    // ---- the core probe ----

    #[test]
    fn probe_defaults_follow_the_contract_and_lay_out_rest_then_load_per_core() {
        let c = cfg();
        c.set_ccds(2);
        let plan = build_plan("probe", &json!({}), &c).unwrap();
        assert_eq!(plan.test, "probe");
        assert_eq!(plan.cores, vec![8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7]);
        // 16 cores x (4 s rest + 15 s load)
        assert_eq!(plan.total_secs(), 16 * (4 + 15));
        assert_eq!(plan.phases.len(), 32);
        let first: Vec<_> = plan.phases[..4].iter().map(|p| (p.label.as_str(), p.secs, p.core, p.load.is_some())).collect();
        assert_eq!(first, vec![("rest", 4, Some(8), false), ("load", 15, Some(8), true), ("rest", 4, Some(9), false), ("load", 15, Some(9), true)]);
        // a pinned thread at 100 % on EACH logical CPU of the core (both SMT siblings: core 8 = CPUs 16 and 17), the plain spin kernel
        // (no result checking). One sibling alone would make the core's sensors read an average with an idle thread.
        let l = plan.phases[1].load.as_ref().unwrap();
        assert_eq!((l.cpus.clone(), l.thread_count(), l.kernel, l.continuous()), (Some(vec![16, 17]), 2, Kernel::Spin, true));
        assert_eq!(plan.max_threads(), 2);
        // what the executor needs: 15 s per core, 5 s settling, so 10 counted steps; the CCD count is read from the config
        let spec = plan.probe.clone().unwrap();
        assert_eq!((spec.secs_per_core, spec.settle_secs, spec.core_count, spec.ccds, spec.counted_steps(), spec.threads_per_core), (15, 5, 16, 2, 10, 2));
        assert!(!plan.stop_on_whea && !plan.record_csv && plan.rounds.is_none());
        assert_eq!(plan.done_text, "DONE all cores probed");
    }

    #[test]
    fn probe_param_validation() {
        let c = cfg();
        for bad in [
            json!({"seconds_per_core": 7}),
            json!({"seconds_per_core": 61}),
            json!({"seconds_per_core": 0}),
            json!({"seconds_per_core": "15"}),
            json!({"seconds_per_core": 15.5}),
            json!({"cores": [16]}),
            json!({"cores": [3, 3]}),
            json!({"cores": []}),
            json!({"cores": "some"}),
            json!({"rounds": 1}),
            json!({"stop_on_whea": false}),
            json!([8]),
            json!({"load": "extreme"}),
            json!({"load": 1}),
            json!({"load": "Heavy"}),
            json!({"load": "low", "low_cap_pct": 19}),
            json!({"load": "low", "low_cap_pct": 91}),
            json!({"load": "low", "low_cap_pct": "50"}),
        ] {
            assert!(matches!(build_plan("probe", &bad, &c), Err(BenchError::Invalid(_))), "{bad}");
        }
        // the bounds themselves are fine; null and "all" mean the defaults
        assert_eq!(build_plan("probe", &json!({"seconds_per_core": 8}), &c).unwrap().total_secs(), 16 * 12);
        assert_eq!(build_plan("probe", &json!({"seconds_per_core": 60}), &c).unwrap().total_secs(), 16 * 64);
        assert!(build_plan("probe", &json!({"cores": "all"}), &c).is_ok());
        assert!(build_plan("probe", &Value::Null, &c).is_ok());
        assert!(build_plan("probe", &json!({"seconds_per_core": null}), &c).is_ok());
    }

    #[test]
    fn probe_load_options_pick_the_kernel_and_the_cap() {
        use crate::probe::ProbeLoad;
        let c = cfg();
        let kernel_of = |plan: &Plan| plan.phases.iter().filter_map(|p| p.load.as_ref()).map(|l| (l.kernel, l.thread_count(), l.continuous())).collect::<Vec<_>>();
        // the default and the explicit spin are the same plan
        let spin = build_plan("probe", &json!({}), &c).unwrap();
        let explicit = build_plan("probe", &json!({"load": "spin"}), &c).unwrap();
        assert_eq!(spin.probe.as_ref().unwrap().load, ProbeLoad::Spin);
        assert_eq!(kernel_of(&spin), kernel_of(&explicit));
        assert!(kernel_of(&spin).iter().all(|k| *k == (Kernel::Spin, 2, true)));
        // heavy: the vector kernel on both siblings, and the plan says which code will run
        let heavy = build_plan("probe", &json!({"load": "heavy"}), &c).unwrap();
        let spec = heavy.probe.clone().unwrap();
        assert_eq!(spec.load, ProbeLoad::Heavy);
        assert_eq!(spec.heavy_kernel, Some(crate::load::heavy_kernel_name()));
        assert!(kernel_of(&heavy).iter().all(|k| *k == (Kernel::Heavy, 2, true)));
        assert_eq!(heavy.total_secs(), spin.total_secs(), "same timing, only the load differs");
        // low: the plain spin, and a cap the executor reads (50 by default)
        let low = build_plan("probe", &json!({"load": "low"}), &c).unwrap();
        assert_eq!(low.probe.as_ref().unwrap().load, ProbeLoad::Low { cap_pct: 50 });
        assert!(kernel_of(&low).iter().all(|k| *k == (Kernel::Spin, 2, true)));
        let low30 = build_plan("probe", &json!({"load": "low", "low_cap_pct": 30}), &c).unwrap();
        assert_eq!(low30.probe.as_ref().unwrap().load.cap_pct(), Some(30));
        // the cap param is read with every load (the app sends the defaults) and only the low load uses it
        let h = build_plan("probe", &json!({"load": "heavy", "low_cap_pct": 30}), &c).unwrap();
        assert_eq!(h.probe.unwrap().load.cap_pct(), None);
        assert!(build_plan("probe", &json!({"load": null, "low_cap_pct": null}), &c).is_ok());
    }

    #[test]
    fn probe_runs_the_cores_it_is_asked_for_in_that_order() {
        let plan = build_plan("probe", &json!({"seconds_per_core": 10, "cores": [5, 3]}), &cfg()).unwrap();
        assert_eq!(plan.cores, vec![5, 3]);
        assert_eq!(plan.total_secs(), 2 * (4 + 10));
        let loads: Vec<_> = plan.phases.iter().filter_map(|p| p.load.as_ref()).map(|l| l.cpus.clone()).collect();
        assert_eq!(loads, vec![Some(vec![10, 11]), Some(vec![6, 7])]);
        // a CCD count that is not known yet is carried as 0, not guessed
        assert_eq!(plan.probe.unwrap().ccds, 0);
    }

    #[test]
    fn probe_needs_two_load_threads_so_a_cap_of_one_refuses_it_before_anything_runs() {
        let mut c = cfg();
        c.max_load_threads = 1;
        match build_plan("probe", &json!({}), &c) {
            Err(BenchError::LimitRefused { limit, .. }) => assert_eq!(limit, "max_load_threads"),
            other => panic!("{other:?}"),
        }
        c.max_load_threads = 2;
        assert!(build_plan("probe", &json!({}), &c).is_ok());
    }

    #[test]
    fn probe_loads_the_siblings_the_topology_names_not_a_guessed_pair() {
        // Linux-style numbering: core c = CPUs c and c + 4 (thread_siblings_list "0,4"), three cores
        let topo = Topology { cores: vec![vec![0, 4], vec![1, 5], vec![2, 6]] };
        let c = BenchConfig::new(std::env::temp_dir().join("cb-plan-test-sib"), topo);
        let plan = build_plan("probe", &json!({"seconds_per_core": 8}), &c).unwrap();
        let loads: Vec<_> = plan.phases.iter().filter_map(|p| p.load.as_ref()).map(|l| l.cpus.clone().unwrap()).collect();
        assert_eq!(loads, vec![vec![0, 4], vec![1, 5], vec![2, 6]]);
        assert_eq!(plan.max_threads(), 2);
    }

    #[test]
    fn probe_on_a_cpu_without_smt_loads_the_one_thread_there_is() {
        let c = BenchConfig::new(std::env::temp_dir().join("cb-plan-test-nosmt"), Topology::uniform(16, 1));
        let plan = build_plan("probe", &json!({}), &c).unwrap();
        let loads: Vec<_> = plan.phases.iter().filter_map(|p| p.load.as_ref()).map(|l| l.cpus.clone().unwrap()).collect();
        assert_eq!(loads[0], vec![8], "core 8 first, one logical CPU");
        assert_eq!(plan.max_threads(), 1);
        assert_eq!(plan.probe.unwrap().threads_per_core, 1);
        // so a cap of one is fine there
        let mut c = c;
        c.max_load_threads = 1;
        assert!(build_plan("probe", &json!({}), &c).is_ok());
    }

    // ---- overnight soaks ----

    fn at(h: u32, m: u32) -> chrono::DateTime<chrono::FixedOffset> {
        chrono::FixedOffset::east_opt(7 * 3600).unwrap().with_ymd_and_hms(2026, 12, 2, h, m, 0).unwrap()
    }

    fn soak(test: &str, params: Value, now: &chrono::DateTime<chrono::FixedOffset>) -> Result<Plan> {
        build_plan_at(test, &params, &cfg(), now)
    }

    #[test]
    fn soak_light_defaults_are_the_powershell_soak_of_the_good_night() {
        // 2 catch rounds over 16 cores, then 40 minutes of idle, for 6 hours: what soak-overnight.ps1 ran on 2026-12-01
        let plan = soak("soak_light", json!({}), &at(22, 0)).unwrap();
        assert_eq!((plan.test, plan.rounds), ("soak_light", Some(2)));
        assert_eq!(plan.cores, vec![8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7]);
        // one cycle: 2 x 16 x (8 + 16 + 8 + 6) s of catch, then the idle gap
        assert_eq!(plan.phases.len(), 2 * 16 * 4 + 1);
        assert_eq!(plan.total_secs(), 2 * 16 * 38 + 40 * 60);
        let gap = plan.phases.last().unwrap();
        assert_eq!((gap.label.as_str(), gap.secs, gap.round, gap.core, gap.load.is_none()), ("idle", 2400, None, None, true));
        // the catch part IS the catch plan's phases (same labels, same loads, same round markers)
        let catch = build_plan("catch", &json!({"rounds": 2}), &cfg()).unwrap();
        let cycle_work = &plan.phases[..plan.phases.len() - 1];
        assert_eq!(cycle_work.len(), catch.phases.len());
        for (a, b) in cycle_work.iter().zip(&catch.phases) {
            assert_eq!((&a.label, a.round, a.core, a.secs, &a.after), (&b.label, b.round, b.core, b.secs, &b.after));
            assert_eq!(a.load.as_ref().map(|l| (l.cpus.clone(), l.on_ms, l.period_ms)), b.load.as_ref().map(|l| (l.cpus.clone(), l.on_ms, l.period_ms)));
        }
        let sk = plan.soak.as_ref().unwrap();
        assert_eq!((sk.run_for, sk.idle_min, sk.until.clone(), sk.recipe.clone()), (std::time::Duration::from_secs(6 * 3600), 40, None, None));
        assert_eq!(sk.ends_at, "2026-12-03T04:00:00+07:00");
        assert_eq!(sk.planned_hours(), 6.0);
        assert_eq!(plan.max_threads(), 1, "idle and one pinned thread");
        assert!(!plan.stop_on_whea && plan.probe.is_none() && !plan.record_csv);
        assert_eq!(plan.done_text, "DONE soak finished, no freeze");
    }

    #[test]
    fn soak_idle_defaults_are_idle_transition_rounds_then_twenty_minutes_idle() {
        let plan = soak("soak_idle", json!({}), &at(23, 0)).unwrap();
        assert_eq!(plan.test, "soak_idle");
        // one round over 16 cores (4 x 25 s + 6 s each) and the gap
        assert_eq!(plan.total_secs(), 16 * 106 + 20 * 60);
        let idle = build_plan("idle", &json!({}), &cfg()).unwrap();
        let work = &plan.phases[..plan.phases.len() - 1];
        assert_eq!(work.len(), idle.phases.len());
        assert!(work.iter().zip(&idle.phases).all(|(a, b)| a.label == b.label && a.core == b.core && a.secs == b.secs));
        assert_eq!(plan.phases.last().unwrap().secs, 1200);
        assert_eq!(plan.soak.as_ref().unwrap().kind.test_id(), "soak_idle");
        let more = soak("soak_idle", json!({"rounds": 3, "idle_min": 5, "cores": [4, 5]}), &at(23, 0)).unwrap();
        assert_eq!(more.total_secs(), 3 * 2 * 106 + 300);
        assert_eq!(more.cores, vec![4, 5]);
    }

    #[test]
    fn soak_params_are_checked_strictly_and_until_beats_hours() {
        let now = at(22, 0);
        for bad in [
            json!({"hours": 0}),
            json!({"hours": 17}),
            json!({"hours": "6"}),
            json!({"hours": 2.5}),
            json!({"catch_rounds": 0}),
            json!({"catch_rounds": 9}),
            json!({"idle_min": 4}),
            json!({"idle_min": 121}),
            json!({"until": "25:00"}),
            json!({"until": "0700"}),
            json!({"until": 7}),
            json!({"until": "22:05"}),
            json!({"until": "21:59"}),
            json!({"cores": [16]}),
            json!({"cores": []}),
            json!({"rounds": 1}),
            json!({"recipe": "x"}),
            json!({"bogus": true}),
            json!([1]),
        ] {
            assert!(matches!(soak("soak_light", bad.clone(), &now), Err(BenchError::Invalid(_))), "{bad}");
        }
        for ok in [json!({"hours": 1}), json!({"hours": 16}), json!({"catch_rounds": 8, "idle_min": 120}), json!({"idle_min": 5}), json!({"until": "07:00"}), json!({"until": null, "hours": null}), json!({"until": ""}), json!({"stop_on_whea": true})] {
            assert!(soak("soak_light", ok.clone(), &now).is_ok(), "{ok}");
        }
        // `until` wins; hours is still checked but not used
        let p = soak("soak_light", json!({"until": "02:00", "hours": 16}), &now).unwrap();
        assert_eq!(p.soak.as_ref().unwrap().run_for, std::time::Duration::from_secs(4 * 3600));
        assert_eq!(p.soak.as_ref().unwrap().until.as_deref(), Some("02:00"));
        assert_eq!(p.soak.as_ref().unwrap().ends_at, "2026-12-03T02:00:00+07:00");
        assert!(soak("soak_light", json!({"stop_on_whea": true}), &now).unwrap().stop_on_whea);
        // the catch plan still refuses the soak's params (a soak param on another test is a typo, not a request)
        assert!(matches!(build_plan("catch", &json!({"hours": 2}), &cfg()), Err(BenchError::Invalid(_))));
    }

    #[test]
    fn until_past_midnight_through_the_plan() {
        // 23:40 until 03:10: three and a half hours, across the date change
        let p = soak("soak_idle", json!({"until": "03:10"}), &at(23, 40)).unwrap();
        let sk = p.soak.unwrap();
        assert_eq!(sk.run_for, std::time::Duration::from_secs(3 * 3600 + 30 * 60));
        assert_eq!(sk.ends_at, "2026-12-03T03:10:00+07:00");
        assert_eq!(sk.planned_hours(), 3.5);
        // at 03:10 sharp the same stop time means tomorrow: refused as too far
        assert!(matches!(soak("soak_idle", json!({"until": "03:10"}), &at(3, 10)), Err(BenchError::Invalid(_))));
    }

    #[test]
    fn a_sixteen_hour_soak_is_one_cycle_of_phases_not_sixteen_hours_of_them() {
        // the plan holds ONE cycle and the executor repeats it: the biggest plan (8 catch rounds on 16 cores) is 513 phases
        for (test, params) in [("soak_light", json!({"hours": 16})), ("soak_idle", json!({"hours": 16})), ("soak_light", json!({"hours": 16, "catch_rounds": 8}))] {
            let p = soak(test, params, &at(20, 0)).unwrap();
            assert_eq!(p.soak.as_ref().unwrap().run_for, std::time::Duration::from_secs(16 * 3600));
            assert!(p.phases.len() <= 8 * 16 * 4 + 1, "{} phases", p.phases.len());
            assert!(p.total_secs() < 16 * 3600, "one cycle is shorter than the soak: {}", p.total_secs());
        }
    }

    #[test]
    fn soak_heavy_names_a_recipe_and_has_no_phases_of_its_own() {
        let p = soak("soak_heavy", json!({"recipe": "corecycler-screen-1iter", "hours": 8}), &at(22, 0)).unwrap();
        assert_eq!((p.test, p.phases.len(), p.max_threads()), ("soak_heavy", 0, 0));
        let sk = p.soak.unwrap();
        assert_eq!((sk.recipe.as_deref(), sk.run_for), (Some("corecycler-screen-1iter"), std::time::Duration::from_secs(8 * 3600)));
        for bad in [json!({}), json!({"recipe": ""}), json!({"recipe": 5}), json!({"recipe": "x", "idle_min": 20}), json!({"recipe": "x", "cores": "all"}), json!({"recipe": "x", "hours": 0})] {
            assert!(matches!(soak("soak_heavy", bad.clone(), &at(22, 0)), Err(BenchError::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn soak_hours_follow_the_configured_hour_so_tests_can_shrink_them() {
        let mut c = cfg();
        c.soak_hour = std::time::Duration::from_millis(500);
        let p = build_plan_at("soak_light", &json!({"hours": 3}), &c, &at(22, 0)).unwrap();
        assert_eq!(p.soak.unwrap().run_for, std::time::Duration::from_millis(1500));
    }

    #[test]
    fn soak_thread_cap_and_groups() {
        let mut c = cfg();
        c.max_load_threads = 1;
        assert!(build_plan_at("soak_light", &json!({}), &c, &at(22, 0)).is_ok());
        assert!(build_plan_at("soak_idle", &json!({}), &c, &at(22, 0)).is_ok());
        let defs = builtin_defs();
        let group = |id: &str| defs.iter().find(|d| d.id == id).unwrap().group.clone();
        for id in ["catch", "screen", "idle", "vmap", "probe"] {
            assert_eq!(group(id).as_deref(), Some("quick"), "{id}");
        }
        for id in ["soak_light", "soak_idle", "soak_heavy"] {
            assert_eq!(group(id).as_deref(), Some("soak"), "{id}");
        }
        let light = defs.iter().find(|d| d.id == "soak_light").unwrap();
        assert_eq!(light.name, "Overnight light soak");
        assert_eq!(light.params["hours"], json!({"type": "int", "default": 6, "min": 1, "max": 16}));
        assert_eq!(light.params["catch_rounds"], json!({"type": "int", "default": 2, "min": 1, "max": 8}));
        assert_eq!(light.params["idle_min"], json!({"type": "int", "default": 40, "min": 5, "max": 120}));
        assert_eq!(light.params["until"]["type"], "time");
        let idle = defs.iter().find(|d| d.id == "soak_idle").unwrap();
        assert_eq!(idle.params["idle_min"]["default"], 20);
        assert_eq!(defs.iter().find(|d| d.id == "soak_heavy").unwrap().params["recipe"], json!({"type": "recipe"}));
        // the shipped defs and the plan builders agree on every param name
        for d in defs.iter().filter(|d| d.id.starts_with("soak_")) {
            let mut params = serde_json::Map::new();
            for (k, spec) in d.params.as_object().unwrap() {
                if let Some(v) = spec.get("default") {
                    params.insert(k.clone(), v.clone());
                }
            }
            if d.id == "soak_heavy" {
                params.insert("recipe".into(), json!("r"));
            }
            assert!(build_plan_at(&d.id, &Value::Object(params), &cfg(), &at(22, 0)).is_ok(), "{} with its own defaults", d.id);
        }
    }
}
