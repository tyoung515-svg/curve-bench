//! The core probe (`probe`, "Core probe"): every core alone under the same load, so cores can be compared like for like.
//!
//! Plan shape (see `plan::probe_plan`): per core, `REST_SECS` of rest, then `seconds_per_core` of a pinned spin load at 100 % on
//! BOTH logical CPUs of the core (one thread per SMT sibling; one thread on a CPU without SMT). Loading only one sibling made the
//! sensors read an average with an idle thread (LibreHardwareMonitor's effective clock is the average of the core's two threads).
//! The executor takes one sensor sample per second-step of the load phase; the samples of the
//! first `SETTLE_SECS` steps are settling and do not count, so `seconds_per_core - SETTLE_SECS` samples per core are averaged
//! here. The step's snapshot is the poller's latest one (up to a poll period old), so the time-to-first-counted-sample from the load
//! start is a little over 5 s, not 5 s on the dot.
//!
//! Each reported field is the mean over the counted samples that carried the sensor; a field whose sensor was absent in every
//! counted sample is left out (never 0). Which sensor feeds which field:
//!
//! | field | sensor id |
//! |---|---|
//! | `eff_mhz` | `cpu.core.<n>.eff_clock` |
//! | `clock_mhz` | `cpu.core.<n>.clock` |
//! | `usage_pct` | `cpu.core.<n>.usage` (the busier thread) |
//! | `usage_min_pct` | `cpu.core.<n>.usage_min` (the less busy thread: close to `usage_pct` when both siblings really were loaded) |
//! | `vid_v` | `cpu.core.<n>.vid` (the per-core VID only: the package `cpu.vid` is the max over cores and would not compare cores) |
//! | `power_w` | `cpu.core.<n>.power` |
//! | `tctl_c` | `cpu.tctl` |
//! | `ccd_temp_c` | `cpu.ccd<k>.temp` of the core's own CCD `k` (needs the CCD count, see [`ccd_of_core`]) |
//! | `vcore_v` | `cpu.vcore` |
//!
//! Load kinds (`load` param; the result stores the kind as `load_kind` so probes are only compared with probes of the same kind):
//!
//! | `load` | what runs | why |
//! |---|---|---|
//! | `spin` (default) | the pinned xorshift spin on both SMT threads | what every earlier probe did; draws about 7-9 W per core on a 9950X |
//! | `heavy` | an AVX2/FMA vector loop ([`crate::load::HeavyState`]) on both threads | draws more per core (the aim is Cinebench-like, 11-12 W, not measured), so clock stretching can show |
//! | `low` | the spin, with the power plan's maximum processor state capped (`low_cap_pct`, default 50) | the cores sit in a low frequency band, where the Curve Shaper's low rows apply; the cap is put back on every way out (see `power::CpuCap`) |

use crate::backends::reading;
use crate::load::{heavy_kernel_name, Kernel};
use cb_types::{probe_load, ProbeCore, ProbeResult, Snapshot};
use std::collections::BTreeMap;

/// Phase label of the loaded part of a probe core.
pub const LOAD_LABEL: &str = "load";
/// Phase label of the rest before it.
pub const REST_LABEL: &str = "rest";
/// Seconds of rest before each core's load.
pub const REST_SECS: u32 = 4;
/// The first seconds of each core's load that do not count.
pub const SETTLE_SECS: u32 = 5;
/// The load a probe puts on each core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeLoad {
    /// The pinned xorshift spin (the default, what every earlier probe did).
    Spin,
    /// The AVX2/FMA-style vector loop.
    Heavy,
    /// The spin, with the power plan's maximum processor state (AC) capped at this percent.
    Low { cap_pct: u32 },
}

/// Default, smallest and largest cap of the `low` load, in percent of the plan's processor state.
pub const LOW_CAP_DEFAULT_PCT: u32 = 50;
pub const LOW_CAP_MIN_PCT: u32 = 20;
pub const LOW_CAP_MAX_PCT: u32 = 90;

impl ProbeLoad {
    /// `"spin"` | `"heavy"` | `"low"`, as stored in `ProbeResult.load_kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            ProbeLoad::Spin => probe_load::SPIN,
            ProbeLoad::Heavy => probe_load::HEAVY,
            ProbeLoad::Low { .. } => probe_load::LOW,
        }
    }
    /// The kernel the load threads run.
    pub fn kernel(&self) -> Kernel {
        match self {
            ProbeLoad::Heavy => Kernel::Heavy,
            ProbeLoad::Spin | ProbeLoad::Low { .. } => Kernel::Spin,
        }
    }
    /// The processor-state cap this load asks for, in percent.
    pub fn cap_pct(&self) -> Option<u32> {
        match self {
            ProbeLoad::Low { cap_pct } => Some(*cap_pct),
            _ => None,
        }
    }
}

fn threads_text(threads: u32) -> String {
    match threads {
        0 | 1 => "1 thread".to_string(),
        2 => "2 threads (both SMT siblings)".to_string(),
        n => format!("{n} threads (all SMT siblings)"),
    }
}

/// `ProbeResult.load` of a plain spin for a core with `threads` load threads (its logical CPUs): "2 threads (both SMT siblings), spin, pinned",
/// "1 thread, spin, pinned" on a CPU without SMT.
pub fn load_description(threads: u32) -> String {
    load_description_for(threads, ProbeLoad::Spin, None, None)
}

/// `ProbeResult.load` for any load kind. `kernel` is the code the heavy load ran on ("avx2+fma" | "scalar"), `cap_pct` the processor state the
/// `low` load really ran under (the plan's own value when that was already lower than the cap that was asked for).
pub fn load_description_for(threads: u32, load: ProbeLoad, kernel: Option<&str>, cap_pct: Option<u32>) -> String {
    let t = threads_text(threads);
    match load {
        ProbeLoad::Spin => format!("{t}, spin, pinned"),
        ProbeLoad::Heavy => match kernel.unwrap_or("avx2+fma") {
            "scalar" => format!("{t}, heavy (scalar fallback: no AVX2/FMA), pinned"),
            _ => format!("{t}, heavy (AVX2/FMA), pinned"),
        },
        ProbeLoad::Low { cap_pct: asked } => format!("{t}, spin, max processor state {} %, pinned", cap_pct.unwrap_or(asked)),
    }
}

/// CCD index (0-based, the `k` of `cpu.ccd<k>.temp`) of `core`, when `core_count` cores are spread evenly over `ccds` CCDs:
/// `core / cores_per_ccd`, cores per CCD rounded up. The topology the runner has (logical CPUs per core) says nothing about CCDs,
/// so this is derived from the CPU facts `system.info` carries (`cpu.cores`, `cpu.ccds`). `None` when the CCD count is unknown (0)
/// or there are no cores; a core outside `0..core_count` is `None` too.
pub fn ccd_of_core(core: u32, core_count: u32, ccds: u32) -> Option<u32> {
    if ccds == 0 || core_count == 0 || core >= core_count {
        return None;
    }
    let per_ccd = core_count.div_ceil(ccds.min(core_count)).max(1);
    Some(core / per_ccd)
}

/// What the executor needs to know about a probe plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeSpec {
    pub secs_per_core: u32,
    pub settle_secs: u32,
    pub core_count: u32,
    /// Number of CCDs, 0 = unknown (then `ccd_temp_c` is left out).
    pub ccds: u32,
    /// Load threads per probed core (the core's logical CPUs: 2 with SMT, 1 without). Only used for `ProbeResult.load`.
    pub threads_per_core: u32,
    /// Which load the plan puts on each core.
    pub load: ProbeLoad,
    /// For a `heavy` load, the code that will run on this CPU ("avx2+fma" | "scalar"), decided when the plan is built.
    pub heavy_kernel: Option<&'static str>,
}

impl ProbeSpec {
    /// The spec of a plain spin probe (what the plan builder makes without a `load` param).
    pub fn spin(secs_per_core: u32, core_count: u32, ccds: u32, threads_per_core: u32) -> Self {
        ProbeSpec { secs_per_core, settle_secs: SETTLE_SECS, core_count, ccds, threads_per_core, load: ProbeLoad::Spin, heavy_kernel: None }
    }
    /// The same probe under another load.
    pub fn with_load(mut self, load: ProbeLoad) -> Self {
        self.heavy_kernel = (load == ProbeLoad::Heavy).then(heavy_kernel_name);
        self.load = load;
        self
    }
}

impl ProbeSpec {
    /// Does the sample of step `sec` (1-based) of the phase labelled `label` count? Only the load phase, only after the settling steps.
    pub fn counts(&self, label: &str, sec: u32) -> bool {
        label == LOAD_LABEL && sec > self.settle_secs
    }

    /// Samples per core when every step has a snapshot.
    pub fn counted_steps(&self) -> u32 {
        self.secs_per_core.saturating_sub(self.settle_secs)
    }
}

#[derive(Default, Clone)]
struct Acc {
    sum: f64,
    n: u32,
}

impl Acc {
    fn add(&mut self, v: Option<f64>) {
        if let Some(v) = v.filter(|x| x.is_finite()) {
            self.sum += v;
            self.n += 1;
        }
    }
    fn mean(&self, decimals: i32) -> Option<f64> {
        if self.n == 0 {
            return None;
        }
        let k = 10f64.powi(decimals);
        Some((self.sum / self.n as f64 * k).round() / k)
    }
}

#[derive(Default, Clone)]
struct CoreAcc {
    samples: u32,
    eff: Acc,
    clock: Acc,
    usage: Acc,
    usage_min: Acc,
    vid: Acc,
    power: Acc,
    tctl: Acc,
    ccd: Acc,
    vcore: Acc,
}

/// Collects the counted samples of a probe and turns them into the contract result.
pub struct ProbeCollector {
    spec: ProbeSpec,
    cores: BTreeMap<u32, CoreAcc>,
    /// The processor state the `low` load really ran under, once the cap is on (see `set_effective_cap`).
    effective_cap: Option<u32>,
}

impl ProbeCollector {
    /// `cores` are the cores the plan will probe: each gets a line in the result even if it never got a sample.
    pub fn new(spec: ProbeSpec, cores: &[u32]) -> Self {
        ProbeCollector { spec, cores: cores.iter().map(|c| (*c, CoreAcc::default())).collect(), effective_cap: None }
    }

    /// The processor state the cores really ran under (the plan's own value when it was already below the cap asked for).
    pub fn set_effective_cap(&mut self, pct: u32) {
        self.effective_cap = Some(pct);
    }

    pub fn spec(&self) -> &ProbeSpec {
        &self.spec
    }

    /// Count `snap` as one sample of `core`.
    pub fn add(&mut self, core: u32, snap: &Snapshot) {
        let ccd_id = ccd_of_core(core, self.spec.core_count, self.spec.ccds).map(|k| format!("cpu.ccd{k}.temp"));
        let a = self.cores.entry(core).or_default();
        a.samples += 1;
        a.eff.add(reading(snap, &format!("cpu.core.{core}.eff_clock")));
        a.clock.add(reading(snap, &format!("cpu.core.{core}.clock")));
        a.usage.add(reading(snap, &format!("cpu.core.{core}.usage")));
        a.usage_min.add(reading(snap, &format!("cpu.core.{core}.usage_min")));
        a.vid.add(reading(snap, &format!("cpu.core.{core}.vid")));
        a.power.add(reading(snap, &format!("cpu.core.{core}.power")));
        a.tctl.add(reading(snap, "cpu.tctl"));
        if let Some(id) = ccd_id {
            a.ccd.add(reading(snap, &id));
        }
        a.vcore.add(reading(snap, "cpu.vcore"));
    }

    /// The contract result, cores in ascending core number whatever order they ran in.
    pub fn result(&self, profile: &str) -> ProbeResult {
        ProbeResult {
            secs_per_core: self.spec.secs_per_core,
            load: load_description_for(self.spec.threads_per_core, self.spec.load, self.spec.heavy_kernel, self.effective_cap),
            profile: profile.to_string(),
            load_kind: Some(self.spec.load.kind().to_string()),
            kernel: self.spec.heavy_kernel.map(str::to_string),
            max_cpu_state_pct: self.spec.load.cap_pct().map(|asked| self.effective_cap.unwrap_or(asked)),
            cores: self
                .cores
                .iter()
                .map(|(core, a)| ProbeCore {
                    core: *core,
                    samples: a.samples,
                    eff_mhz: a.eff.mean(1),
                    clock_mhz: a.clock.mean(1),
                    usage_pct: a.usage.mean(1),
                    usage_min_pct: a.usage_min.mean(1),
                    vid_v: a.vid.mean(3),
                    power_w: a.power.mean(1),
                    tctl_c: a.tctl.mean(1),
                    ccd_temp_c: a.ccd.mean(1),
                    vcore_v: a.vcore.mean(3),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::Reading;

    fn snap(vals: &[(&str, f64)]) -> Snapshot {
        Snapshot { ts: "2026-12-01T10:00:00+07:00".into(), readings: vals.iter().map(|(id, v)| Reading::new(*id, *id, "g", "?", *v)).collect() }
    }

    fn spec(ccds: u32) -> ProbeSpec {
        ProbeSpec::spin(15, 16, ccds, 2)
    }

    #[test]
    fn ccd_of_core_splits_the_cores_evenly() {
        // 9950X: 16 cores, 2 CCDs of 8
        assert_eq!([0, 7, 8, 15].map(|c| ccd_of_core(c, 16, 2)), [Some(0), Some(0), Some(1), Some(1)]);
        // 9900X: 12 cores, 2 CCDs of 6
        assert_eq!([0, 5, 6, 11].map(|c| ccd_of_core(c, 12, 2)), [Some(0), Some(0), Some(1), Some(1)]);
        // one CCD: everything is CCD 0
        assert_eq!([0, 7].map(|c| ccd_of_core(c, 8, 1)), [Some(0), Some(0)]);
        // not divisible: cores per CCD rounds up (10 cores, 4 CCDs -> 3 per CCD), and the last CCD is never past the count
        assert_eq!([0, 2, 3, 8, 9].map(|c| ccd_of_core(c, 10, 4)), [Some(0), Some(0), Some(1), Some(2), Some(3)]);
        // more CCDs than cores cannot happen; it does not divide by zero or run past the cores
        assert_eq!(ccd_of_core(1, 2, 8), Some(1));
        // unknown
        assert_eq!(ccd_of_core(3, 16, 0), None);
        assert_eq!(ccd_of_core(3, 0, 2), None);
        assert_eq!(ccd_of_core(16, 16, 2), None);
    }

    #[test]
    fn only_the_load_steps_after_the_settling_seconds_count() {
        let s = spec(2);
        assert_eq!(s.counted_steps(), 10);
        let counted: Vec<u32> = (1..=15).filter(|sec| s.counts("load", *sec)).collect();
        assert_eq!(counted, (6..=15).collect::<Vec<_>>());
        assert!((1..=4).all(|sec| !s.counts("rest", sec)));
        assert!(!s.counts("rest", 9));
    }

    #[test]
    fn the_result_is_the_mean_of_the_loaded_cores_own_sensors() {
        let mut c = ProbeCollector::new(spec(2), &[3, 9]);
        // core 9 is the one under test; its CCD is 1. Other cores' sensors and the other CCD's temperature must not leak in.
        for k in 0..4 {
            let k = k as f64;
            c.add(
                9,
                &snap(&[
                    ("cpu.core.9.eff_clock", 5600.0 + k * 10.0), // mean 5615
                    ("cpu.core.9.clock", 5700.0),
                    ("cpu.core.9.usage", 99.0 + k * 0.2), // mean 99.3
                    ("cpu.core.9.usage_min", 97.0 + k * 0.2), // mean 97.3
                    ("cpu.core.9.vid", 1.3 + k * 0.002), // mean 1.303
                    ("cpu.core.9.power", 11.0 + k), // mean 12.5
                    ("cpu.tctl", 70.0 + k), // mean 71.5
                    ("cpu.ccd0.temp", 40.0),
                    ("cpu.ccd1.temp", 66.0 + k * 0.5), // mean 66.75 -> 66.8
                    ("cpu.vcore", 1.25 + k * 0.01), // mean 1.265
                    ("cpu.core.3.eff_clock", 400.0),
                    ("cpu.core.3.vid", 0.5),
                    ("cpu.vid", 1.4),
                ]),
            );
        }
        let r = c.result("C10");
        assert_eq!((r.secs_per_core, r.load.as_str(), r.profile.as_str()), (15, "2 threads (both SMT siblings), spin, pinned", "C10"));
        // core 3 never got a sample: it is still listed, honestly empty
        assert_eq!(r.cores.iter().map(|x| (x.core, x.samples)).collect::<Vec<_>>(), vec![(3, 0), (9, 4)]);
        let z = &r.cores[0];
        assert_eq!((z.eff_mhz, z.vid_v, z.tctl_c, z.ccd_temp_c), (None, None, None, None));
        let n = &r.cores[1];
        assert_eq!(n.eff_mhz, Some(5615.0));
        assert_eq!(n.clock_mhz, Some(5700.0));
        assert_eq!(n.usage_pct, Some(99.3));
        assert_eq!(n.usage_min_pct, Some(97.3));
        assert_eq!(n.vid_v, Some(1.303));
        assert_eq!(n.power_w, Some(12.5));
        assert_eq!(n.tctl_c, Some(71.5));
        assert_eq!(n.ccd_temp_c, Some(66.8));
        assert_eq!(n.vcore_v, Some(1.265));
    }

    #[test]
    fn a_missing_sensor_is_left_out_not_zero_and_the_package_vid_is_not_a_stand_in() {
        let mut c = ProbeCollector::new(spec(2), &[0]);
        // no per-core vid, no per-core power, no usage; only the package VID (max over cores), Tctl and the clocks
        c.add(0, &snap(&[("cpu.core.0.eff_clock", 5500.0), ("cpu.tctl", 65.0), ("cpu.vid", 1.4), ("cpu.ccd0.temp", 60.0)]));
        c.add(0, &snap(&[("cpu.core.0.eff_clock", 5400.0), ("cpu.tctl", 67.0), ("cpu.ccd0.temp", 62.0)]));
        let r = c.result("X");
        let x = &r.cores[0];
        assert_eq!(x.samples, 2);
        assert_eq!((x.eff_mhz, x.tctl_c, x.ccd_temp_c), (Some(5450.0), Some(66.0), Some(61.0)));
        assert_eq!((x.vid_v, x.power_w, x.usage_pct, x.usage_min_pct, x.clock_mhz, x.vcore_v), (None, None, None, None, None, None));
        // and the JSON has no keys for them
        let v = serde_json::to_value(x).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["ccd_temp_c", "core", "eff_mhz", "samples", "tctl_c"]);
    }

    #[test]
    fn a_sensor_that_appears_part_way_is_averaged_over_the_samples_that_had_it() {
        let mut c = ProbeCollector::new(spec(1), &[0]);
        c.add(0, &snap(&[("cpu.tctl", 60.0)]));
        c.add(0, &snap(&[("cpu.tctl", 70.0), ("cpu.core.0.power", 10.0)]));
        let x = &c.result("X").cores[0];
        assert_eq!((x.samples, x.tctl_c, x.power_w), (2, Some(65.0), Some(10.0)));
    }

    #[test]
    fn an_unknown_ccd_count_leaves_the_ccd_temperature_out() {
        let mut c = ProbeCollector::new(spec(0), &[0]);
        c.add(0, &snap(&[("cpu.tctl", 60.0), ("cpu.ccd0.temp", 58.0), ("cpu.ccd1.temp", 50.0)]));
        let x = &c.result("X").cores[0];
        assert_eq!((x.tctl_c, x.ccd_temp_c), (Some(60.0), None), "with no CCD count, guessing a CCD would be a wrong number");
    }

    #[test]
    fn non_finite_values_are_not_averaged_in() {
        let mut c = ProbeCollector::new(spec(1), &[0]);
        c.add(0, &snap(&[("cpu.tctl", f64::NAN)]));
        c.add(0, &snap(&[("cpu.tctl", 64.0)]));
        let x = &c.result("X").cores[0];
        assert_eq!((x.samples, x.tctl_c), (2, Some(64.0)));
    }

    #[test]
    fn the_load_text_says_how_many_threads_each_core_got() {
        assert_eq!(load_description(2), "2 threads (both SMT siblings), spin, pinned");
        assert_eq!(load_description(1), "1 thread, spin, pinned");
        assert_eq!(load_description(0), "1 thread, spin, pinned");
        assert_eq!(load_description(4), "4 threads (all SMT siblings), spin, pinned");
        // a CPU without SMT: the result says so
        let one = ProbeSpec { threads_per_core: 1, ..spec(1) };
        assert_eq!(ProbeCollector::new(one, &[0]).result("X").load, "1 thread, spin, pinned");
        assert_eq!(ProbeCollector::new(spec(1), &[0]).result("X").load, "2 threads (both SMT siblings), spin, pinned");
    }

    #[test]
    fn the_result_stores_the_load_kind_so_probes_are_only_compared_with_their_own_kind() {
        // spin: the text is what it always was, and the kind is stored beside it
        let r = ProbeCollector::new(spec(1), &[0]).result("C10");
        assert_eq!((r.load.as_str(), r.load_kind.as_deref(), r.kernel.as_deref(), r.max_cpu_state_pct), ("2 threads (both SMT siblings), spin, pinned", Some("spin"), None, None));

        // heavy: says which code ran
        let heavy = spec(1).with_load(ProbeLoad::Heavy);
        let r = ProbeCollector::new(heavy.clone(), &[0]).result("C10");
        assert_eq!((r.load_kind.as_deref(), r.kernel.as_deref(), r.max_cpu_state_pct), (Some("heavy"), Some(heavy_kernel_name()), None));
        assert!(r.load.starts_with("2 threads (both SMT siblings), heavy ("), "{}", r.load);
        let scalar = ProbeSpec { heavy_kernel: Some("scalar"), ..heavy };
        assert_eq!(ProbeCollector::new(scalar, &[0]).result("X").load, "2 threads (both SMT siblings), heavy (scalar fallback: no AVX2/FMA), pinned");
        assert_eq!(load_description_for(2, ProbeLoad::Heavy, Some("avx2+fma"), None), "2 threads (both SMT siblings), heavy (AVX2/FMA), pinned");

        // low: the cap that was asked for, or the lower value the plan already had once the cap is on
        let low = spec(1).with_load(ProbeLoad::Low { cap_pct: 50 });
        let mut c = ProbeCollector::new(low, &[0]);
        let r = c.result("C11");
        assert_eq!((r.load_kind.as_deref(), r.max_cpu_state_pct, r.kernel.as_deref()), (Some("low"), Some(50), None));
        assert_eq!(r.load, "2 threads (both SMT siblings), spin, max processor state 50 %, pinned");
        c.set_effective_cap(40);
        let r = c.result("C11");
        assert_eq!((r.max_cpu_state_pct, r.load.as_str()), (Some(40), "2 threads (both SMT siblings), spin, max processor state 40 %, pinned"));
    }

    #[test]
    fn each_load_picks_its_kernel_and_only_low_wants_a_cap() {
        assert_eq!((ProbeLoad::Spin.kernel(), ProbeLoad::Spin.cap_pct()), (Kernel::Spin, None));
        assert_eq!((ProbeLoad::Heavy.kernel(), ProbeLoad::Heavy.cap_pct()), (Kernel::Heavy, None));
        assert_eq!((ProbeLoad::Low { cap_pct: 50 }.kernel(), ProbeLoad::Low { cap_pct: 50 }.cap_pct()), (Kernel::Spin, Some(50)));
        assert_eq!(ProbeSpec::spin(15, 16, 2, 2).heavy_kernel, None);
        assert!(ProbeSpec::spin(15, 16, 2, 2).with_load(ProbeLoad::Heavy).heavy_kernel.is_some());
        assert_eq!(ProbeSpec::spin(15, 16, 2, 2).with_load(ProbeLoad::Heavy).with_load(ProbeLoad::Spin).heavy_kernel, None);
    }

    #[test]
    fn the_result_is_in_core_order_whatever_order_the_cores_ran_in() {
        let order = [8, 9, 0, 1];
        let mut c = ProbeCollector::new(spec(2), &order);
        for core in order {
            c.add(core, &snap(&[("cpu.tctl", 60.0)]));
        }
        let cores: Vec<u32> = c.result("X").cores.iter().map(|x| x.core).collect();
        assert_eq!(cores, [0, 1, 8, 9]);
    }
}
