//! OS-neutral part of the Intel Level Zero Sysman GPU read-out (`win_levelzero`): the enum values benchd cares about
//! (from oneapi-src/level-zero `zes_api.h`) and the pure maths/selection on counters, so they are unit-tested on Linux.
//! Read-only: only `zes*Get*`, `zes*Enum*`, `zesInit` and `zesDriverGet` are ever called; no set/reset/overclock call exists.

// zes_structure_type_t (stype of the structs we pass in)
pub const STYPE_DEVICE_PROPERTIES: u32 = 0x1;
pub const STYPE_ENGINE_PROPERTIES: u32 = 0x5;
pub const STYPE_FREQ_PROPERTIES: u32 = 0x9;
pub const STYPE_MEM_PROPERTIES: u32 = 0xb;
pub const STYPE_POWER_PROPERTIES: u32 = 0xd;
pub const STYPE_TEMP_PROPERTIES: u32 = 0x14;
pub const STYPE_FREQ_STATE: u32 = 0x1b;
pub const STYPE_MEM_STATE: u32 = 0x1e;
/// ze_structure_type_t of the embedded core `ze_device_properties_t`.
pub const ZE_STYPE_DEVICE_PROPERTIES: u32 = 0x3;

/// ze_device_type_t
pub const ZE_DEVICE_TYPE_GPU: u32 = 1;
/// ZE_DEVICE_PROPERTY_FLAG_INTEGRATED
pub const ZE_DEVICE_FLAG_INTEGRATED: u32 = 1;

// zes_temp_sensors_t
pub const TEMP_GLOBAL: u32 = 0;
pub const TEMP_GPU: u32 = 1;
pub const TEMP_MEMORY: u32 = 2;
// zes_freq_domain_t
pub const FREQ_GPU: u32 = 0;
pub const FREQ_MEMORY: u32 = 1;
// zes_engine_group_t
pub const ENGINE_ALL: u32 = 0;
pub const ENGINE_COMPUTE_ALL: u32 = 1;
pub const ENGINE_3D_RENDER_COMPUTE_ALL: u32 = 11;
pub const ENGINE_RENDER_ALL: u32 = 12;
pub const ENGINE_3D_ALL: u32 = 13;
// zes_mem_loc_t
pub const MEM_LOC_SYSTEM: u32 = 0;
pub const MEM_LOC_DEVICE: u32 = 1;

/// Sysman is initialised with flags 0, which may also enumerate non-GPU devices (an NPU is ZE_DEVICE_TYPE_VPU = 5).
/// Keep GPUs; 0 (a loader that leaves the field unset) is given the benefit of the doubt.
pub fn is_gpu_type(t: u32) -> bool {
    t == ZE_DEVICE_TYPE_GPU || t == 0
}

pub fn temp_ok(t: f64) -> bool {
    t.is_finite() && (-40.0..=200.0).contains(&t)
}

/// (gpu temperature, memory temperature) from the sensors `(zes_temp_sensors_t, degrees C)`: the GPU sensor, else the
/// device-global maximum; the memory sensor for `mem_temp`.
pub fn pick_temps(sensors: &[(u32, f64)]) -> (Option<f64>, Option<f64>) {
    let find = |ty: u32| sensors.iter().find(|(t, v)| *t == ty && temp_ok(*v)).map(|(_, v)| *v);
    (find(TEMP_GPU).or_else(|| find(TEMP_GLOBAL)), find(TEMP_MEMORY))
}

/// Actual frequency in MHz; Level Zero uses a negative value for "unknown".
pub fn freq_ok(mhz: f64) -> bool {
    mhz.is_finite() && (0.0..100_000.0).contains(&mhz)
}

/// (core clock, memory clock) from `(zes_freq_domain_t, actual MHz)`.
pub fn pick_clocks(freqs: &[(u32, f64)]) -> (Option<f64>, Option<f64>) {
    let find = |d: u32| freqs.iter().find(|(t, v)| *t == d && freq_ok(*v)).map(|(_, v)| *v);
    (find(FREQ_GPU), find(FREQ_MEMORY))
}

/// Usage % from two `zes_engine_stats_t` samples (activeTime and timestamp are both microseconds): the share of the
/// elapsed time the engine group was active.
pub fn usage_pct(a0: u64, t0: u64, a1: u64, t1: u64) -> Option<f64> {
    if t1 <= t0 || a1 < a0 {
        return None;
    }
    Some(((a1 - a0) as f64 * 100.0 / (t1 - t0) as f64).clamp(0.0, 100.0))
}

/// GPU usage from per-group `(zes_engine_group_t, usage %)`: the "all engines" group when present, else the busiest of the
/// render / compute groups.
pub fn pick_usage(groups: &[(u32, Option<f64>)]) -> Option<f64> {
    if let Some(u) = groups.iter().find(|(g, u)| *g == ENGINE_ALL && u.is_some()).and_then(|(_, u)| *u) {
        return Some(u);
    }
    groups
        .iter()
        .filter(|(g, _)| matches!(*g, ENGINE_COMPUTE_ALL | ENGINE_3D_RENDER_COMPUTE_ALL | ENGINE_RENDER_ALL | ENGINE_3D_ALL))
        .filter_map(|(_, u)| *u)
        .fold(None, |m: Option<f64>, u| Some(m.map_or(u, |m| m.max(u))))
}

/// Watts from two `zes_power_energy_counter_t` samples (energy in microjoules, timestamp in microseconds: uJ/us = W).
pub fn watts(e0: u64, t0: u64, e1: u64, t1: u64) -> Option<f64> {
    if t1 <= t0 || e1 < e0 {
        return None;
    }
    let w = (e1 - e0) as f64 / (t1 - t0) as f64;
    (w.is_finite() && w < 2000.0).then_some(w)
}

/// (used, total) bytes from a memory module: `total` is `physicalSize` (0 = unknown, then the state's `size`), used is
/// total - free. `None` when the total is unknown or free exceeds it.
pub fn vram(physical: u64, state_size: u64, free: u64) -> Option<(u64, u64)> {
    let total = if physical > 0 { physical } else { state_size };
    (total > 0 && free <= total).then(|| (total - free, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temps_prefer_gpu_sensor_then_global() {
        assert_eq!(pick_temps(&[(TEMP_GLOBAL, 50.0), (TEMP_GPU, 45.0), (TEMP_MEMORY, 40.0)]), (Some(45.0), Some(40.0)));
        assert_eq!(pick_temps(&[(TEMP_GLOBAL, 50.0)]), (Some(50.0), None));
        assert_eq!(pick_temps(&[(TEMP_GPU, f64::NAN), (TEMP_GLOBAL, 51.0)]), (Some(51.0), None));
        assert_eq!(pick_temps(&[(TEMP_GPU, -300.0)]), (None, None));
        assert_eq!(pick_temps(&[]), (None, None));
    }

    #[test]
    fn clocks_by_domain_and_negative_is_absent() {
        assert_eq!(pick_clocks(&[(2, 100.0), (FREQ_GPU, 400.0), (FREQ_MEMORY, 8533.0)]), (Some(400.0), Some(8533.0)));
        assert_eq!(pick_clocks(&[(FREQ_GPU, -1.0)]), (None, None));
        assert_eq!(pick_clocks(&[(FREQ_GPU, 0.0)]), (Some(0.0), None));
    }

    #[test]
    fn usage_is_active_share_of_elapsed() {
        assert_eq!(usage_pct(1_000, 10_000, 1_500, 11_000), Some(50.0));
        assert_eq!(usage_pct(0, 0, 5, 0), None); // no time elapsed
        assert_eq!(usage_pct(10, 0, 5, 100), None); // counter went back
        assert_eq!(usage_pct(0, 0, 300, 100), Some(100.0)); // clamped
    }

    #[test]
    fn usage_picks_all_group_else_busiest_render_compute() {
        assert_eq!(pick_usage(&[(ENGINE_RENDER_ALL, Some(70.0)), (ENGINE_ALL, Some(30.0))]), Some(30.0));
        assert_eq!(pick_usage(&[(ENGINE_COMPUTE_ALL, Some(10.0)), (ENGINE_RENDER_ALL, Some(70.0)), (3, Some(99.0))]), Some(70.0));
        assert_eq!(pick_usage(&[(ENGINE_ALL, None), (ENGINE_RENDER_ALL, Some(5.0))]), Some(5.0));
        assert_eq!(pick_usage(&[(3, Some(99.0))]), None);
        assert_eq!(pick_usage(&[]), None);
    }

    #[test]
    fn watts_from_microjoules_and_microseconds() {
        assert_eq!(watts(1_000_000, 0, 6_000_000, 1_000_000), Some(5.0));
        assert_eq!(watts(5, 10, 4, 20), None);
        assert_eq!(watts(5, 10, 9, 10), None);
        assert_eq!(watts(0, 0, u64::MAX, 1), None); // absurd
    }

    #[test]
    fn vram_used_is_total_minus_free() {
        assert_eq!(vram(16 << 30, 0, 10 << 30), Some((6 << 30, 16 << 30)));
        assert_eq!(vram(0, 8 << 30, 8 << 30), Some((0, 8 << 30)));
        assert_eq!(vram(0, 0, 5), None);
        assert_eq!(vram(100, 0, 200), None);
    }

    #[test]
    fn only_gpus_are_kept() {
        assert!(is_gpu_type(1) && is_gpu_type(0));
        assert!(!is_gpu_type(5)); // VPU / NPU
    }
}
