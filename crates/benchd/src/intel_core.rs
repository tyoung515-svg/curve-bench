//! OS-neutral Intel CPU knowledge for the sensor bridges (first target: the MSI Claw's Core Ultra 7 258V, Lunar Lake).
//! Read-only: the MSRs below are the architectural thermal / RAPL / APERF registers every monitoring tool reads, all on
//! PawnIO's IntelMSR read list; benchd refuses any other MSR before it reaches a driver.
//!
//! Intel has no AMD SMU: Curve Optimizer, PBO, the PM table and the BIOS layouts are AMD-only and stay unsupported.

pub const IA32_MPERF: u32 = 0xE7;
pub const IA32_APERF: u32 = 0xE8;
pub const IA32_THERM_STATUS: u32 = 0x19C;
pub const IA32_TEMPERATURE_TARGET: u32 = 0x1A2;
pub const IA32_PACKAGE_THERM_STATUS: u32 = 0x1B1;
pub const MSR_RAPL_POWER_UNIT: u32 = 0x606;
pub const MSR_PKG_ENERGY_STATUS: u32 = 0x611;
/// Power plane 0: the CPU cores.
pub const MSR_PP0_ENERGY_STATUS: u32 = 0x639;
/// Power plane 1: the integrated graphics.
pub const MSR_PP1_ENERGY_STATUS: u32 = 0x641;
/// PSys: the whole platform (SoC + memory + more) on mobile parts that report it.
pub const MSR_PLATFORM_ENERGY_STATUS: u32 = 0x64D;
pub const MSR_PERF_LIMIT_REASONS: u32 = 0x64F;

pub const INTEL_MSR_READ_ALLOWLIST: [u32; 11] = [
    IA32_MPERF,
    IA32_APERF,
    IA32_THERM_STATUS,
    IA32_TEMPERATURE_TARGET,
    IA32_PACKAGE_THERM_STATUS,
    MSR_RAPL_POWER_UNIT,
    MSR_PKG_ENERGY_STATUS,
    MSR_PP0_ENERGY_STATUS,
    MSR_PP1_ENERGY_STATUS,
    MSR_PLATFORM_ENERGY_STATUS,
    MSR_PERF_LIMIT_REASONS,
];

/// Tj,max in C from IA32_TEMPERATURE_TARGET [23:16]; `None` for an implausible value.
pub fn tjmax(temp_target: u64) -> Option<f64> {
    let t = ((temp_target >> 16) & 0xFF) as f64;
    (60.0..=125.0).contains(&t).then_some(t)
}

/// Temperature from IA32_(PACKAGE_)THERM_STATUS: Tj,max minus the digital readout [22:16], valid only with bit 31.
pub fn therm_temp(therm_status: u64, tjmax: f64) -> Option<f64> {
    if therm_status & (1 << 31) == 0 {
        return None;
    }
    let t = tjmax - ((therm_status >> 16) & 0x7F) as f64;
    (t > -40.0 && t <= tjmax).then_some(t)
}

/// Joules per RAPL energy tick (MSR_RAPL_POWER_UNIT ESU [12:8]).
pub fn rapl_energy_unit(power_unit: u64) -> f64 {
    0.5f64.powi(((power_unit >> 8) & 0x1F) as i32)
}

/// Lunar Lake = family 6 model 0xBD; others report "unknown" by name but still get the architectural sensors.
pub fn codename(family: u32, model: u32) -> &'static str {
    match (family, model) {
        (6, 0xBD) => "LunarLake",
        (6, 0xAA | 0xAC) => "MeteorLake",
        (6, 0xC5 | 0xC6) => "ArrowLake",
        (6, 0x97 | 0x9A | 0xB7 | 0xBA | 0xBF) => "AlderRaptorLake",
        _ => "unknown",
    }
}

/// Hybrid core type from CPUID leaf 0x1A EAX [31:24], read on that CPU: P-core (0x40) or E-core (0x20).
pub fn core_kind(cpuid_1a_eax: u32) -> Option<&'static str> {
    match cpuid_1a_eax >> 24 {
        0x40 => Some("P"),
        0x20 => Some("E"),
        _ => None,
    }
}

/// Throttle reasons from MSR_PERF_LIMIT_REASONS status bits [15:0] (Intel SDM; the common ones named).
pub fn limit_reasons(v: u64) -> Vec<&'static str> {
    const R: [(u64, &str); 8] = [
        (1 << 0, "prochot"),
        (1 << 1, "thermal"),
        (1 << 4, "residency_state"),
        (1 << 6, "vr_thermal_alert"),
        (1 << 8, "electrical_design_point"),
        (1 << 10, "pl1"),
        (1 << 11, "pl2"),
        (1 << 12, "max_turbo_limit"),
    ];
    R.iter().filter(|(b, _)| v & b != 0).map(|(_, n)| *n).collect()
}

/// CPU vendor from CPUID leaf 0.
pub fn is_intel() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        #[allow(unused_unsafe)]
        let r = unsafe { core::arch::x86_64::__cpuid(0) };
        let mut v = Vec::new();
        for w in [r.ebx, r.edx, r.ecx] {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v == b"GenuineIntel"
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoders() {
        assert_eq!(tjmax(100 << 16), Some(100.0));
        assert_eq!(tjmax(0), None);
        // valid, readout 45 -> 100 - 45 = 55 C
        assert_eq!(therm_temp((1 << 31) | (45 << 16), 100.0), Some(55.0));
        assert_eq!(therm_temp(45 << 16, 100.0), None, "not valid without bit 31");
        assert_eq!(rapl_energy_unit(14 << 8), 1.0 / 16384.0);
        assert_eq!(codename(6, 0xBD), "LunarLake");
        assert_eq!(core_kind(0x40 << 24), Some("P"));
        assert_eq!(core_kind(0x20 << 24), Some("E"));
        assert_eq!(limit_reasons((1 << 1) | (1 << 10)), ["thermal", "pl1"]);
        assert!(!INTEL_MSR_READ_ALLOWLIST.contains(&0x610), "power-limit MSRs (writable) are not read through us");
        let _ = is_intel();
    }
}
