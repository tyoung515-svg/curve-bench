//! Built-in tests as data: a `Plan` is a list of phases (load shape + seconds). The executor in `builtin` walks any
//! plan the same way, writing a crumb every tick, so catch, idle, screen and vmap share one safe loop.
//!
//! | id | ported from | what it does |
//! |---|---|---|
//! | `catch` | `core-catch.ps1` | one core at a time: full 8 s, burst 16 s (25 ms per 100 ms), tick 8 s (5 ms per 100 ms), rest 6 s |
//! | `screen` | mockup "Quick per-core screen" | verified compute on one core at a time |
//! | `idle` | mockup "Idle-transition test" | short bursts, then idle, per core, over and over |
//! | `vmap` | `vmap-run.ps1` + `vmap-analyze.ps1` | idle, bursty and N-thread load steps with sensor sampling |

use crate::config::BenchConfig;
use crate::error::{BenchError, Result};
use crate::load::{Kernel, LoadSpec};
use crate::topology::Topology;
use cb_types::TestDef;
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
}

impl Plan {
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

    pub fn finish(self) -> Result<()> {
        if let Some(k) = self.map.keys().next() {
            return Err(BenchError::invalid(format!("unknown param \"{k}\"")));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Test definitions (bench.tests)

pub const BUILTIN_IDS: [&str; 4] = ["catch", "screen", "idle", "vmap"];

pub fn builtin_defs() -> Vec<TestDef> {
    let cores = json!({"type": "int_list", "default": "all"});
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
        },
    ]
}

// ---------------------------------------------------------------------------------------------------------------------
// Plan builders

fn rest(label: &str, round: Option<u32>, core: Option<u32>, secs: u32, after: Option<String>) -> Phase {
    Phase { label: label.into(), round, core, secs, load: None, after }
}

pub fn build_plan(test: &str, params: &Value, cfg: &BenchConfig) -> Result<Plan> {
    let mut p = Params::new(params)?;
    let topo = &cfg.topology;
    let plan = match test {
        "catch" => catch_plan(&mut p, topo)?,
        "screen" => screen_plan(&mut p, topo)?,
        "idle" => idle_plan(&mut p, topo)?,
        "vmap" => vmap_plan(&mut p, topo)?,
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

/// The catch test: for each round, for each core, four phases (full / burst / tick / rest), as `core-catch.ps1`.
pub fn catch_plan(p: &mut Params, topo: &Topology) -> Result<Plan> {
    let rounds = p.int("rounds", 4, 1, 48)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let mut phases = Vec::new();
    for r in 1..=rounds {
        for &c in &cores {
            let cpu = cpu_of(topo, c);
            let k = Kernel::Spin;
            phases.push(Phase { label: "full".into(), round: Some(r), core: Some(c), secs: 8, load: Some(LoadSpec::pinned(cpu, 100, 100, k)), after: None });
            phases.push(Phase { label: "burst".into(), round: Some(r), core: Some(c), secs: 16, load: Some(LoadSpec::pinned(cpu, 25, 100, k)), after: None });
            phases.push(Phase { label: "tick".into(), round: Some(r), core: Some(c), secs: 8, load: Some(LoadSpec::pinned(cpu, 5, 100, k)), after: None });
            phases.push(rest("rest", Some(r), Some(c), 6, None));
        }
        phases.last_mut().unwrap().after = Some(format!("round={r} complete"));
    }
    Ok(Plan { test: "catch", rounds: Some(rounds), cores, phases, done_text: "DONE all rounds finished, no freeze", record_csv: false, stop_on_whea })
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
    Ok(Plan { test: "screen", rounds: Some(rounds), cores, phases, done_text: "DONE all cores checked, no mismatch", record_csv: false, stop_on_whea })
}

/// The burst shapes the idle-transition test cycles through on each core: (label, ms of work, period in ms).
pub const IDLE_PATTERNS: [(&str, u32, u32); 4] = [("b10", 10, 250), ("b50", 50, 500), ("b200", 200, 1000), ("b1000", 1000, 3000)];

/// Idle-transition test: bursts of 10 ms to 1 s followed by idle, so the core keeps dropping into the low
/// Curve Shaper bands. One core at a time (one load thread).
pub fn idle_plan(p: &mut Params, topo: &Topology) -> Result<Plan> {
    let rounds = p.int("rounds", 1, 1, 24)? as u32;
    let cores = p.core_list("cores", topo)?;
    let stop_on_whea = p.bool("stop_on_whea", false)?;
    let mut phases = Vec::new();
    for r in 1..=rounds {
        for &c in &cores {
            let cpu = cpu_of(topo, c);
            for (label, on, period) in IDLE_PATTERNS {
                phases.push(Phase { label: label.into(), round: Some(r), core: Some(c), secs: 25, load: Some(LoadSpec::pinned(cpu, on, period, Kernel::Spin)), after: None });
            }
            phases.push(rest("rest", Some(r), Some(c), 6, None));
        }
        phases.last_mut().unwrap().after = Some(format!("round={r} complete"));
    }
    Ok(Plan { test: "idle", rounds: Some(rounds), cores, phases, done_text: "DONE all rounds finished, no freeze", record_csv: false, stop_on_whea })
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
    Ok(Plan { test: "vmap", rounds: None, cores, phases, done_text: "DONE all steps finished", record_csv: true, stop_on_whea: false })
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
    }
}
