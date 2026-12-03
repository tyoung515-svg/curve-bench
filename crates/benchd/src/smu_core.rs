//! OS-neutral SMU knowledge shared by the Linux (ryzen_smu) and Windows (PawnIO RyzenSMU module) backends: the RSMU read
//! messages benchd may send, the read allowlist, the per-core mask and the answer decoders. Message ids are ZenStates-Core's
//! Zen 4 table (`Hardware/Smu/Settings/Zen4Settings.cs`), which Zen 5 inherits for RSMU.
//!
//! CONTRACTS "Hard limits": no SMU write method exists. Every backend must refuse a message outside READ_ALLOWLIST before
//! it reaches the driver.

pub const MSG_GET_DLDO_PSM_MARGIN: u32 = 0xD5;
pub const MSG_GET_PBO_SCALAR: u32 = 0x6D;
pub const MSG_GET_CURVE_SHAPER_MARGIN: u32 = 0x84;

/// The only messages this module will ever send. All are reads.
pub const READ_ALLOWLIST: [u32; 3] = [MSG_GET_DLDO_PSM_MARGIN, MSG_GET_PBO_SCALAR, MSG_GET_CURVE_SHAPER_MARGIN];

/// ryzen_smu status word -> the ZenStates-Core status name the Windows bridge reports.
pub fn status_name(s: u32) -> String {
    match s {
        0x01 => "OK".into(),
        0xFF => "FAILED".into(),
        0xFE => "UNKNOWN_CMD".into(),
        0xFD => "CMD_REJECTED_PREREQ".into(),
        0xFC => "CMD_REJECTED_BUSY".into(),
        other => format!("STATUS_0x{other:02X}"),
    }
}

/// Core mask for GetDldoPsmMargin on Zen 3+ (ZenStates-Core `Cpu.MakeCoreMask`): ccd << 28 | (core % 8) << 20.
/// Valid only when every CCD has all 8 cores (the Windows bridge has the same rule); `None` otherwise.
pub fn core_mask(core: u32, cores: u32, ccds: u32) -> Option<u32> {
    if ccds == 0 || cores != ccds * 8 || core >= cores {
        return None;
    }
    Some(((core / 8) << 28) | ((core % 8) << 20))
}

/// CO answer word -> signed count (low 16 bits, two's complement), refusing garbage outside ±200.
pub fn decode_co(word: u32) -> Option<i32> {
    let v = (word & 0xFFFF) as i32;
    let v = if v >= 0x8000 { v - 0x10000 } else { v };
    (-200..=200).contains(&v).then_some(v)
}

/// PBO scalar answer word -> scalar, only inside the 1..10 range the SMU uses (ZenStates-Core PBO_SCALAR_MIN/MAX).
pub fn decode_scalar(word: u32) -> Option<f64> {
    let f = f32::from_bits(word) as f64;
    (f.is_finite() && (1.0..=10.0).contains(&f)).then(|| (f * 1000.0).round() / 1000.0)
}

// ---------------------------------------------------------------- CPU identity and core topology (fuses)

/// The parts benchd knows the SMU layout of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeName {
    /// Zen 4 desktop (Ryzen 7000), family 19h model 61h
    Raphael,
    /// Zen 5 desktop (Ryzen 9000), family 1Ah models 40h-4Fh
    GraniteRidge,
}

pub fn code_name(family: u32, model: u32) -> Option<CodeName> {
    match (family, model) {
        (0x19, 0x61) => Some(CodeName::Raphael),
        (0x1A, 0x40..=0x4F) => Some(CodeName::GraniteRidge),
        _ => None,
    }
}

/// (family, model) from CPUID leaf 1, x86_64 only.
pub fn cpuid_family_model() -> Option<(u32, u32)> {
    #[cfg(target_arch = "x86_64")]
    {
        #[allow(unused_unsafe)] // __cpuid is safe on newer Rust, unsafe on older
        let eax = unsafe { core::arch::x86_64::__cpuid(1) }.eax;
        let base_fam = (eax >> 8) & 0xF;
        let fam = if base_fam == 0xF { base_fam + ((eax >> 20) & 0xFF) } else { base_fam };
        let model = ((eax >> 4) & 0xF) | (((eax >> 16) & 0xF) << 4);
        Some((fam, model))
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// SMN address of the CCD fuse word on Zen 4 / Zen 5 (ZenStates-Core CCD_FUSE_ZEN4): present bits [23:22], down [31:30].
pub const CCD_FUSE_ZEN4: u32 = 0x5D218 + 0x1A4;

/// Enabled CCDs (bit per physical CCD) from the CCD fuse word.
pub fn ccd_enable_map(fuse: u32) -> u32 {
    ((fuse >> 22) & 0b11) & !((fuse >> 30) & 0b11)
}

/// SMN address of the core fuse word of physical CCD `ccd` (bits [7:0] = disabled core slots), from ZenStates-Core's
/// topology table; 8 slots per CCD, one CCX.
pub fn core_fuse_addr(cn: CodeName, ccd: u32) -> u32 {
    let base = match cn {
        CodeName::Raphael => 0x3008_1CD0,
        CodeName::GraniteRidge => 0x304A_03DC,
    };
    base + (ccd << 25)
}

/// Per physical CCD: (ccd index, disabled-slot mask). Logical core `core` is the `core`-th enabled slot in CCD order, as
/// the OS numbers cores; the SMU core mask is ccd << 28 | slot << 20. `None` past the last enabled core.
pub fn core_mask_from_fuses(core: u32, ccds: &[(u32, u32)]) -> Option<u32> {
    let mut n = 0;
    for &(ccd, disabled) in ccds {
        for slot in 0..8u32 {
            if disabled & (1 << slot) == 0 {
                if n == core {
                    return Some((ccd << 28) | (slot << 20));
                }
                n += 1;
            }
        }
    }
    None
}

/// Enabled cores the fuse map describes (must equal the OS's physical core count before the map is trusted).
pub fn fuse_core_count(ccds: &[(u32, u32)]) -> u32 {
    ccds.iter().map(|(_, d)| 8 - (d & 0xFF).count_ones()).sum()
}

/// SMN addresses benchd may read: the CCD fuse and the per-CCD core fuses of the parts it knows. A backend refuses any
/// other SMN address (CONTRACTS: no raw SMN access).
pub fn smn_read_allowed(addr: u32) -> bool {
    addr == CCD_FUSE_ZEN4
        || addr == THM_TCON_CUR_TMP
        || (CCD_TEMP_BASE..CCD_TEMP_BASE + 8 * 4).contains(&addr) && addr % 4 == 0
        || [CodeName::Raphael, CodeName::GraniteRidge].iter().any(|cn| (0..2).any(|ccd| core_fuse_addr(*cn, ccd) == addr))
}

// ---------------------------------------------------------------- temperatures and energy (the k10temp / LHM formulas)

/// SMN THM_TCON_CUR_TMP: Tctl in bits [31:21] (x 0.125 C), minus 49 C when RANGE_SEL [19] or TJ_SEL [17:16] = 3 is set.
pub const THM_TCON_CUR_TMP: u32 = 0x0005_9800;
/// Per-CCD temperature words on Raphael / Granite Ridge (CCD i at + 4 i); [11:0] raw, 0 = no such CCD.
pub const CCD_TEMP_BASE: u32 = 0x0005_9B08;

pub fn tctl_from_raw(raw: u32) -> f64 {
    let offset = raw & 0x80000 != 0 || raw & 0x30000 == 0x30000;
    (raw >> 21) as f64 * 0.125 - if offset { 49.0 } else { 0.0 }
}

/// CCD temperature in C, `None` for an absent CCD or a value out of range.
pub fn ccd_temp_from_raw(raw: u32) -> Option<f64> {
    let r = raw & 0xFFF;
    let t = (r as f64 * 125.0 - 305_000.0) / 1000.0;
    (r > 0 && t > -40.0 && t < 125.0).then_some(t)
}

/// MSRs benchd reads (all read-only in AMD's sense and on PawnIO's AMDFamily17 read list).
pub const MSR_PWR_UNIT: u32 = 0xC001_0299;
pub const MSR_PKG_ENERGY_STAT: u32 = 0xC001_029B;
pub const MSR_MPERF_RO: u32 = 0xC000_00E7;
pub const MSR_APERF_RO: u32 = 0xC000_00E8;
pub const MSR_READ_ALLOWLIST: [u32; 4] = [MSR_PWR_UNIT, MSR_PKG_ENERGY_STAT, MSR_MPERF_RO, MSR_APERF_RO];

/// Joules per energy-counter tick from MSR_PWR_UNIT (ESU [12:8]: 1 / 2^ESU J).
pub fn energy_unit_j(pwr_unit: u64) -> f64 {
    0.5f64.powi(((pwr_unit >> 8) & 0x1F) as i32)
}

/// Watts from two 32-bit package energy counts (wraps at 2^32).
/// Counter-based readings (power, effective clock, usage) need at least this much time between two reads.
pub const MIN_DELTA_SECS: f64 = 0.05;

/// True when `now` is too close to the baseline taken at `t0` for a counter delta. The bridges then keep the older baseline,
/// so one early read (two polls back to back) cannot leave the next read without a usable interval too.
pub fn too_soon(t0: std::time::Instant, now: std::time::Instant) -> bool {
    now.duration_since(t0).as_secs_f64() <= MIN_DELTA_SECS
}

pub fn package_watts(e0: u32, e1: u32, unit_j: f64, secs: f64) -> Option<f64> {
    (secs > MIN_DELTA_SECS).then(|| e1.wrapping_sub(e0) as f64 * unit_j / secs).filter(|w| *w < 2000.0)
}

/// The CPU brand string from CPUID 0x80000002..4, trimmed.
pub fn cpuid_brand() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        let mut b = Vec::with_capacity(48);
        for leaf in 0x8000_0002u32..=0x8000_0004 {
            #[allow(unused_unsafe)]
            let r = unsafe { core::arch::x86_64::__cpuid(leaf) };
            for w in [r.eax, r.ebx, r.ecx, r.edx] {
                b.extend_from_slice(&w.to_le_bytes());
            }
        }
        let s = String::from_utf8_lossy(&b).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
        (!s.is_empty()).then_some(s)
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// Read the fuse map with an SMN reader (`read(addr)`), or explain why not.
pub fn read_core_map(cn: CodeName, read: &mut dyn FnMut(u32) -> Option<u32>) -> Result<Vec<(u32, u32)>, String> {
    let fuse = read(CCD_FUSE_ZEN4).ok_or("cannot read the CCD fuse")?;
    let enabled = ccd_enable_map(fuse);
    if enabled == 0 {
        return Err(format!("CCD fuse 0x{fuse:08X} shows no enabled CCD"));
    }
    let mut out = Vec::new();
    for ccd in 0..2u32 {
        if enabled & (1 << ccd) != 0 {
            let v = read(core_fuse_addr(cn, ccd)).ok_or_else(|| format!("cannot read the core fuse of CCD{ccd}"))?;
            if v == 0xFFFF_FFFF {
                return Err(format!("core fuse of CCD{ccd} reads 0xFFFFFFFF"));
            }
            out.push((ccd, v & 0xFF));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- PM table layouts

/// (id, label, offset, unit, min, max) per decoded value.
type PmField = (&'static str, &'static str, usize, &'static str, f32, f32);

/// PM-table layouts benchd decodes, from ZenStates-Core `Hardware/PowerTable.cs`; each value is range-checked and a
/// table of another version is not decoded at all. Granite Ridge checked on a 9950X (FCLK 2000, UCLK = MCLK 2800 on
/// DDR5-5600); Raphael 0x5401xx offsets are ZenStates'.
pub fn pm_layout(version: u32) -> Option<(usize, &'static [PmField])> {
    const GRANITE_RIDGE: [PmField; 5] = [
        ("mem.fclk", "Infinity Fabric clock (FCLK)", 0x11C, "MHz", 400.0, 3500.0),
        ("mem.uclk", "Memory controller clock (UCLK)", 0x12C, "MHz", 400.0, 5000.0),
        ("mem.mclk", "Memory clock (MCLK)", 0x13C, "MHz", 400.0, 5000.0),
        ("cpu.vsoc", "SoC voltage", 0xD8, "V", 0.5, 1.6),
        ("cpu.vmisc", "MISC voltage", 0xEC, "V", 0.5, 1.6),
    ];
    // 0x620205 only, mapped on a 9950X on 2026-12-03 (Windows, PawnIO) against HWiNFO at idle / 1 / 4 / 32 threads:
    // the package VID HWiNFO shows as every "Core n VID" (steady-phase medians within 0.006 V).
    const GRANITE_RIDGE_0205: [PmField; 6] = [
        GRANITE_RIDGE[0],
        GRANITE_RIDGE[1],
        GRANITE_RIDGE[2],
        GRANITE_RIDGE[3],
        GRANITE_RIDGE[4],
        ("cpu.vid", "CPU VID (package)", 0xC4, "V", 0.5, 1.6),
    ];
    const RAPHAEL: [PmField; 5] = [
        ("mem.fclk", "Infinity Fabric clock (FCLK)", 0x118, "MHz", 400.0, 3500.0),
        ("mem.uclk", "Memory controller clock (UCLK)", 0x128, "MHz", 400.0, 5000.0),
        ("mem.mclk", "Memory clock (MCLK)", 0x138, "MHz", 400.0, 5000.0),
        ("cpu.vsoc", "SoC voltage", 0xD0, "V", 0.5, 1.6),
        ("cpu.vmisc", "MISC voltage", 0xE4, "V", 0.5, 1.6),
    ];
    match version {
        0x620205 => Some((0x994, &GRANITE_RIDGE_0205)),
        0x620105 => Some((0x994, &GRANITE_RIDGE)),
        0x540100..=0x540105 => Some((0x618, &RAPHAEL)),
        _ => None,
    }
}

/// Per-core PM-table arrays, one f32 per core slot (slot = 8 x CCD + core in the CCD): (id tail, label, base offset, unit,
/// min, max). Table 0x620205 only, mapped on a 9950X on 2026-12-03 (Windows, PawnIO) against HWiNFO sampled at the same
/// time across idle / 1 / 4 / 32 threads (steady-phase medians):
/// - `temp` 0x534: HWiNFO "CoreN (CCDx)", within 0.5 C at every load (worst 1.2 C right after a load moved);
/// - `power` 0x4B4: HWiNFO "Core n Power", within 1 % with all cores loaded (lighter loads differ while threads move,
///   HWiNFO averages over its 2 s poll);
/// - `vid` 0x4F4: the SMU's per-core voltage. A loaded core reads the package VID (1.30 vs 1.317 V, 1.13 vs 1.129 V),
///   an idle core about 0.8 V. HWiNFO has no equivalent (its "Core n VID" is the package VID on every core).
pub fn pm_core_layout(version: u32) -> Option<&'static [PmField]> {
    const GRANITE_RIDGE_0205: [PmField; 3] = [
        ("temp", "temperature", 0x534, "C", 1.0, 125.0),
        ("power", "power", 0x4B4, "W", 0.0, 60.0),
        ("vid", "voltage (SMU)", 0x4F4, "V", 0.2, 1.6),
    ];
    match version {
        0x620205 => Some(&GRANITE_RIDGE_0205),
        _ => None,
    }
}

/// Per-core readings from the PM table: (core, id tail, label, unit, value). Only when every enabled CCD has all 8 cores
/// (`fuse_map`, see `read_core_map`) and that matches `n_cores`, so slot n is core n. With disabled cores (6-core CCDs)
/// the slot of a core is not verified, and nothing is returned rather than a guess.
pub fn decode_pm_cores(version: u32, table: &[u8], fuse_map: Option<&[(u32, u32)]>, n_cores: usize) -> Vec<(u32, &'static str, &'static str, &'static str, f64)> {
    let (Some(fields), Some(map), Some((min_len, _))) = (pm_core_layout(version), fuse_map, pm_layout(version)) else { return Vec::new() };
    if table.len() < min_len || map.is_empty() || map.iter().any(|(_, disabled)| disabled & 0xFF != 0) || map.len() * 8 != n_cores {
        return Vec::new();
    }
    let mut out = Vec::new();
    for core in 0..n_cores as u32 {
        for (tail, label, base, unit, lo, hi) in fields {
            let off = base + 4 * core as usize;
            let Some(v) = table.get(off..off + 4).and_then(|b| b.try_into().ok()).map(f32::from_le_bytes) else { continue };
            if v.is_finite() && v >= *lo && v <= *hi {
                out.push((core, *tail, *label, *unit, (v as f64 * 10000.0).round() / 10000.0));
            }
        }
    }
    out
}

pub fn decode_pm(version: u32, table: &[u8]) -> Vec<(&'static str, &'static str, &'static str, f64)> {
    let Some((min_len, fields)) = pm_layout(version) else { return Vec::new() };
    if table.len() < min_len {
        return Vec::new();
    }
    fields
        .iter()
        .filter_map(|(id, label, off, unit, lo, hi)| {
            let v = f32::from_le_bytes(table.get(*off..off + 4)?.try_into().ok()?);
            (v.is_finite() && v >= *lo && v <= *hi).then_some((*id, *label, *unit, (v as f64 * 10000.0).round() / 10000.0))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_masks_and_decodes() {
        assert_eq!(READ_ALLOWLIST, [0xD5, 0x6D, 0x84]);
        assert_eq!(core_mask(0, 16, 2), Some(0));
        assert_eq!(core_mask(3, 16, 2), Some(3 << 20));
        assert_eq!(core_mask(9, 16, 2), Some((1 << 28) | (1 << 20)));
        assert_eq!(core_mask(0, 12, 2), None, "6-core CCDs need the APOB map, not this arithmetic");
        assert_eq!(core_mask(5, 6, 1), None, "a 6-core single CCD (7500F) is not all-8-core either");
        assert_eq!(decode_co(0xFFE6), Some(-26));
        assert_eq!(decode_co(0x0005), Some(5));
        assert_eq!(decode_co(0x7000), None);
        assert_eq!(decode_scalar(7.0f32.to_bits()), Some(7.0));
        assert_eq!(decode_scalar(0), None);
        assert_eq!(status_name(1), "OK");
        assert_eq!(status_name(0xFE), "UNKNOWN_CMD");
    }

    #[test]
    fn fuses_map_logical_cores_to_slots() {
        // 9950X: two full CCDs -> same masks as the plain arithmetic
        let full = [(0, 0), (1, 0)];
        for c in 0..16 {
            assert_eq!(core_mask_from_fuses(c, &full), core_mask(c, 16, 2), "core {c}");
        }
        assert_eq!(fuse_core_count(&full), 16);
        // a 6-core CCD with slots 2 and 5 fused off: logical 2 is slot 3, logical 4 is slot 6
        let six = [(0, 0b0010_0100)];
        assert_eq!(fuse_core_count(&six), 6);
        assert_eq!(core_mask_from_fuses(2, &six), Some(3 << 20));
        assert_eq!(core_mask_from_fuses(4, &six), Some(6 << 20));
        assert_eq!(core_mask_from_fuses(6, &six), None);
        // CCD fuse: present 0b11, CCD1 down -> only CCD0 enabled
        assert_eq!(ccd_enable_map((0b11 << 22) | (0b10 << 30)), 0b01);
        assert_eq!(code_name(0x1A, 0x44), Some(CodeName::GraniteRidge));
        assert_eq!(code_name(0x19, 0x61), Some(CodeName::Raphael));
        assert_eq!(core_fuse_addr(CodeName::Raphael, 1), 0x3008_1CD0 + (1 << 25));
    }

    #[test]
    fn temps_and_energy() {
        // 50.0 C with the -49 C range offset: (99 * 8) << 21 | RANGE_SEL
        assert_eq!(tctl_from_raw(((99 * 8) << 21) | 0x80000), 50.0);
        assert_eq!(tctl_from_raw((400 << 21) as u32), 50.0);
        assert_eq!(ccd_temp_from_raw(2840), Some(50.0)); // (2840*125 - 305000)/1000
        assert_eq!(ccd_temp_from_raw(0), None);
        assert_eq!(energy_unit_j(16 << 8), 1.0 / 65536.0);
        assert_eq!(package_watts(u32::MAX - 65535, 65536 * 99, 1.0 / 65536.0, 1.0), Some(100.0), "wrap");
        assert!(smn_read_allowed(THM_TCON_CUR_TMP) && smn_read_allowed(CCD_TEMP_BASE + 4) && !smn_read_allowed(CCD_TEMP_BASE + 2));
        assert!(!smn_read_allowed(0x03B1_0524), "the SMU mailbox is never a plain SMN read");
        assert!(cpuid_brand().is_some());
    }

    #[test]
    fn pm_layouts() {
        let mut t = vec![0u8; 0x994];
        let put = |t: &mut Vec<u8>, off: usize, v: f32| t[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut t, 0x118, 2000.0);
        put(&mut t, 0x138, 3000.0);
        put(&mut t, 0xD0, 1.2);
        let r = decode_pm(0x540104, &t);
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), ["mem.fclk", "mem.mclk", "cpu.vsoc"]);
        assert!(decode_pm(0x400005, &t).is_empty());
    }

    #[test]
    fn granite_ridge_0205_package_vid_and_per_core_arrays() {
        let mut t = vec![0u8; 0x1000];
        let put = |t: &mut Vec<u8>, off: usize, v: f32| t[off..off + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut t, 0xC4, 1.317);
        for c in 0..16 {
            put(&mut t, 0x534 + 4 * c, 30.0 + c as f32);
            put(&mut t, 0x4B4 + 4 * c, 0.5 + c as f32);
            put(&mut t, 0x4F4 + 4 * c, 0.8);
        }
        put(&mut t, 0x4F4 + 4 * 15, 1.30); // the loaded core
        put(&mut t, 0x534 + 4 * 3, 400.0); // out of range: dropped, never shown
        // package VID: 0x620205 only (0x620105 was not mapped)
        assert!(decode_pm(0x620205, &t).iter().any(|x| x.0 == "cpu.vid" && (x.3 - 1.317).abs() < 1e-4));
        assert!(!decode_pm(0x620105, &t).iter().any(|x| x.0 == "cpu.vid"));

        let all8 = [(0u32, 0u32), (1, 0)];
        let got = decode_pm_cores(0x620205, &t, Some(&all8), 16);
        assert_eq!(got.len(), 16 * 3 - 1, "one temperature was out of range");
        assert!(got.contains(&(15, "vid", "voltage (SMU)", "V", 1.3)));
        assert!(got.contains(&(0, "temp", "temperature", "C", 30.0)));
        assert!(!got.iter().any(|g| g.0 == 3 && g.1 == "temp"));
        assert!(got.iter().any(|g| g.0 == 15 && g.1 == "power" && (g.4 - 15.5).abs() < 1e-4));

        // 6-core CCDs (a 9900X: two cores fused off per CCD): slot n is not core n, so nothing rather than a guess
        assert!(decode_pm_cores(0x620205, &t, Some(&[(0, 0b1100_0000), (1, 0b1100_0000)]), 12).is_empty());
        // a map that does not match the OS's core count, no map, or another table version: nothing
        assert!(decode_pm_cores(0x620205, &t, Some(&all8), 12).is_empty());
        assert!(decode_pm_cores(0x620205, &t, None, 16).is_empty());
        assert!(decode_pm_cores(0x620105, &t, Some(&all8), 16).is_empty());
        // a table shorter than the layout's length is not decoded at all (as decode_pm)
        assert!(decode_pm_cores(0x620205, &t[..0x540], Some(&all8), 16).is_empty());
    }
}
