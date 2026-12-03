//! NVIDIA GPU read-out through NVML (Linux and Windows) Read-only.
//!
//! `nvml-wrapper` dlopens libnvidia-ml at runtime: no NVIDIA driver = `NvGpu::count() == 0` and no readings, never an error.
//! Ids follow the contract 0.2 table and the Windows map (bridge/SENSOR-MAP.md) so both platforms report the same numbers:
//!   temp, power, usage, vram.used/total, core_clock ("GPU Core"), mem_clock ("GPU Memory": NVML's memory clock, 405 MHz
//!   idle on the 4070 Ti SUPER, same as LHM), fan.<k>.rpm (k from 1; 0 rpm in zero-rpm mode is reported).
//! Not available from NVML on GeForce, so absent (Windows gets them from NVAPI via LHM): hotspot, mem_temp, vcore.
//!
//! `info()` is the non-sensor part for the GPU tuning and LLM bench work: power limits, pstate, throttle reasons, memory bus
//! width and the card's peak memory bandwidth (an estimate from max memory clock x 2 (DDR) x bus width, labelled as such).

use nvml_wrapper::enum_wrappers::device::{Clock, TemperatureSensor};
use nvml_wrapper::Nvml;
use serde_json::{json, Value};

pub struct NvGpu {
    nvml: Option<Nvml>,
}

fn reading(id: String, label: String, unit: &str, value: f64, device: &str) -> Value {
    json!({ "id": id, "label": label, "group": "gpu", "unit": unit, "value": value, "device": device })
}

/// Peak memory bandwidth in GB/s (decimal) from the max memory clock NVML reports (MHz) and the bus width (bits).
/// GDDR6/6X transfer twice per NVML memory clock: 10501 MHz x 2 x 256 bit / 8 = 672 GB/s on the 4070 Ti SUPER, its spec.
pub fn peak_bandwidth_gbs(max_mem_clock_mhz: u32, bus_width_bits: u32) -> f64 {
    max_mem_clock_mhz as f64 * 1e6 * 2.0 * (bus_width_bits as f64 / 8.0) / 1e9
}

/// NVML throttle ("clocks event") reason bits -> stable names, for `info()`.
pub fn throttle_names(bits: u64) -> Vec<&'static str> {
    const NAMES: [(u64, &str); 9] = [
        (0x1, "gpu_idle"),
        (0x2, "applications_clocks_setting"),
        (0x4, "sw_power_cap"),
        (0x8, "hw_slowdown"),
        (0x10, "sync_boost"),
        (0x20, "sw_thermal_slowdown"),
        (0x40, "hw_thermal_slowdown"),
        (0x80, "hw_power_brake_slowdown"),
        (0x100, "display_clock_setting"),
    ];
    NAMES.iter().filter(|(b, _)| bits & b != 0).map(|(_, n)| *n).collect()
}

impl NvGpu {
    pub fn new() -> Self {
        NvGpu { nvml: Nvml::init().ok() }
    }

    /// NVML is loaded (the NVIDIA driver is present).
    pub fn available(&self) -> bool {
        self.nvml.is_some()
    }

    pub fn count(&self) -> usize {
        self.nvml.as_ref().and_then(|n| n.device_count().ok()).unwrap_or(0) as usize
    }

    /// Contract readings for NVIDIA card `i` (gpu.<i>). Each field NVML cannot read is left out.
    pub fn readings(&self, i: usize) -> Vec<Value> {
        let Some(nvml) = &self.nvml else { return Vec::new() };
        let Ok(d) = nvml.device_by_index(i as u32) else { return Vec::new() };
        let name = d.name().unwrap_or_else(|_| "NVIDIA GPU".into());
        let mut out = Vec::new();
        let mut push = |key: &str, label: &str, unit: &str, v: Option<f64>| {
            if let Some(v) = v.filter(|v| v.is_finite()) {
                out.push(reading(format!("gpu.{i}.{key}"), format!("GPU {i} {label}"), unit, v, &name));
            }
        };
        push("temp", "temperature", "C", d.temperature(TemperatureSensor::Gpu).ok().map(f64::from));
        push("power", "power", "W", d.power_usage().ok().map(|mw| mw as f64 / 1000.0));
        push("usage", "usage", "%", d.utilization_rates().ok().map(|u| u.gpu as f64));
        if let Ok(m) = d.memory_info() {
            push("vram.used", "VRAM used", "bytes", Some(m.used as f64));
            push("vram.total", "VRAM total", "bytes", Some(m.total as f64));
        }
        push("core_clock", "core clock", "MHz", d.clock_info(Clock::Graphics).ok().map(f64::from));
        push("mem_clock", "memory clock", "MHz", d.clock_info(Clock::Memory).ok().map(f64::from));
        for k in 0..d.num_fans().unwrap_or(0) {
            push(&format!("fan.{}.rpm", k + 1), &format!("fan {}", k + 1), "rpm", d.fan_speed_rpm(k).ok().map(f64::from));
        }
        out
    }

    /// Limits and state for card `i`; `null` for anything NVML cannot give.
    pub fn info(&self, i: usize) -> Value {
        let Some(nvml) = &self.nvml else { return Value::Null };
        let Ok(d) = nvml.device_by_index(i as u32) else { return Value::Null };
        let limits = d.power_management_limit_constraints().ok();
        let max_mem = d.max_clock_info(Clock::Memory).ok();
        let bus = d.memory_bus_width().ok();
        json!({
            "index": i,
            "name": d.name().ok(),
            "driver": nvml.sys_driver_version().ok(),
            "pstate": d.performance_state().ok().map(|p| format!("{p:?}")),
            "power_limit_w": d.power_management_limit().ok().map(|mw| mw as f64 / 1000.0),
            "power_limit_default_w": d.power_management_limit_default().ok().map(|mw| mw as f64 / 1000.0),
            "power_limit_min_w": limits.as_ref().map(|l| l.min_limit as f64 / 1000.0),
            "power_limit_max_w": limits.as_ref().map(|l| l.max_limit as f64 / 1000.0),
            "max_core_clock_mhz": d.max_clock_info(Clock::Graphics).ok(),
            "max_mem_clock_mhz": max_mem,
            "mem_bus_width_bits": bus,
            "peak_mem_bandwidth_gbs_est": match (max_mem, bus) { (Some(c), Some(b)) => Some(peak_bandwidth_gbs(c, b)), _ => None },
            "throttle_reasons": d.current_throttle_reasons().ok().map(|r| throttle_names(r.bits())),
        })
    }
}

impl Default for NvGpu {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bandwidth_and_throttle_names() {
        assert!((peak_bandwidth_gbs(10501, 256) - 672.06).abs() < 0.1, "4070 Ti SUPER spec is 672 GB/s");
        assert_eq!(throttle_names(0x1 | 0x4), ["gpu_idle", "sw_power_cap"]);
        assert!(throttle_names(0).is_empty());
    }

    /// On a machine with an NVIDIA driver: readings pass benchd's contract check and info has the limits.
    #[test]
    fn live_nvml_readings_pass_the_contract() {
        let g = NvGpu::new();
        if !g.available() {
            return; // no NVIDIA driver here: nothing to check
        }
        for i in 0..g.count() {
            for item in g.readings(i) {
                let r: cb_types::Reading = serde_json::from_value(item.clone()).expect("contract shape");
                assert_eq!(crate::sensors::reading_problem(&r), None, "{item}");
            }
            let info = g.info(i);
            assert!(info["power_limit_max_w"].as_f64().unwrap_or(0.0) > 0.0, "{info}");
        }
    }
}
