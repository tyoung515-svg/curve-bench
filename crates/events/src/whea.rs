//! WHEA raw-data decode: the `RawData` hex of a WHEA-Logger / Kernel-WHEA record is a UEFI CPER
//! error record. Ported from an earlier PowerShell decoder, `whea-decode.ps1` (MCA section: cpu @+16, bank @+36,
//! status @+40) with bounds checks, plus the APIC id from the Processor Generic section, which the
//! PowerShell script never printed because it looked for the wrong section GUID.
//!
//! CPER layout used (all little endian):
//!   header 128 bytes: "CPER" @0, section count u16 @10, severity u32 @12
//!   section descriptors 72 bytes each from @128: offset u32 @0, length u32 @4, section-type GUID @16
//!   MCA section (8a1e1d01-..): FILETIME @8, logical cpu u32 @16, bank u32 @36, MCi_STATUS u64 @40
//!   Processor Generic section (9876ccad-..): validation bits u64 @0, processor id (= APIC id) u64 @152

use chrono::{DateTime, Utc};

pub const GUID_MCA: &str = "8a1e1d01-42f9-4557-9c33-565e5cc3f7e8";
pub const GUID_PROC_GENERIC: &str = "9876ccad-47b4-4bdb-b65e-16f193c4f3db";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CperSeverity {
    Recoverable,
    Fatal,
    Corrected,
    Informational,
    Unknown(u32),
}

impl CperSeverity {
    fn from_u32(v: u32) -> Self {
        match v {
            0 => CperSeverity::Recoverable,
            1 => CperSeverity::Fatal,
            2 => CperSeverity::Corrected,
            3 => CperSeverity::Informational,
            n => CperSeverity::Unknown(n),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McaSection {
    /// Windows logical processor number (what `whea-decode.ps1` calls cpu).
    pub cpu: u32,
    pub bank: u32,
    /// MCi_STATUS.
    pub status: u64,
    /// Hardware error time (FILETIME in the section), usually ~1 s before the log record.
    pub error_time: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cper {
    pub severity: CperSeverity,
    pub section_count: u16,
    pub mca: Option<McaSection>,
    /// Local APIC id from the Processor Generic section, when its validation bit says it is valid.
    pub apic_id: Option<u64>,
    /// Some section descriptor or body ran past the buffer.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WheaError {
    TooShort(usize),
    BadSignature,
}

impl std::fmt::Display for WheaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WheaError::TooShort(n) => {
                write!(f, "WHEA raw data too short for a CPER header ({n} bytes)")
            }
            WheaError::BadSignature => write!(f, "WHEA raw data does not start with CPER"),
        }
    }
}
impl std::error::Error for WheaError {}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Canonical text form of a mixed-endian (Windows) GUID.
pub fn guid_string(b: &[u8]) -> Option<String> {
    let d1 = u32_at(b, 0)?;
    let d2 = u16_at(b, 4)?;
    let d3 = u16_at(b, 6)?;
    let t = b.get(8..16)?;
    Some(format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        t[0], t[1], t[2], t[3], t[4], t[5], t[6], t[7]
    ))
}

pub fn filetime_to_utc(ft: u64) -> Option<DateTime<Utc>> {
    const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let since_unix = ft.checked_sub(EPOCH_DIFF_100NS)?;
    DateTime::from_timestamp(
        (since_unix / 10_000_000) as i64,
        ((since_unix % 10_000_000) * 100) as u32,
    )
}

pub fn decode_cper(raw: &[u8]) -> Result<Cper, WheaError> {
    if raw.len() < 128 {
        return Err(WheaError::TooShort(raw.len()));
    }
    if &raw[0..4] != b"CPER" {
        return Err(WheaError::BadSignature);
    }
    let section_count = u16_at(raw, 10).unwrap_or(0);
    let severity = CperSeverity::from_u32(u32_at(raw, 12).unwrap_or(u32::MAX));
    let mut out = Cper {
        severity,
        section_count,
        mca: None,
        apic_id: None,
        truncated: false,
    };

    for i in 0..usize::from(section_count).min(64) {
        let d = 128 + 72 * i;
        let (Some(off), Some(len), Some(guid)) = (
            u32_at(raw, d),
            u32_at(raw, d + 4),
            raw.get(d + 16..d + 32).and_then(guid_string),
        ) else {
            out.truncated = true;
            break;
        };
        let (off, len) = (off as usize, len as usize);
        let Some(body) = off.checked_add(len).and_then(|end| raw.get(off..end)) else {
            out.truncated = true;
            continue;
        };
        match guid.as_str() {
            GUID_MCA if out.mca.is_none() => {
                match (u32_at(body, 16), u32_at(body, 36), u64_at(body, 40)) {
                    (Some(cpu), Some(bank), Some(status)) => {
                        out.mca = Some(McaSection {
                            cpu,
                            bank,
                            status,
                            error_time: u64_at(body, 8).and_then(filetime_to_utc),
                        });
                    }
                    _ => out.truncated = true,
                }
            }
            GUID_PROC_GENERIC if out.apic_id.is_none() => {
                if let (Some(valid), Some(apic)) = (u64_at(body, 0), u64_at(body, 152)) {
                    if valid >> 8 & 1 == 1 {
                        out.apic_id = Some(apic);
                    }
                } else {
                    out.truncated = true;
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// FNV-1a over the raw record. Twin records (WHEA-Logger and Kernel-WHEA/Errors for the same error)
/// carry byte-identical raw data, so this is the de-duplication key.
pub fn raw_fingerprint(raw: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in raw {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Logical processor to physical core. Windows numbers SMT siblings next to each other (cpu 2k, 2k+1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreMap {
    pub threads_per_core: u32,
}

impl Default for CoreMap {
    fn default() -> Self {
        CoreMap {
            threads_per_core: 2,
        }
    }
}

impl CoreMap {
    pub fn core_of_cpu(&self, cpu: u32) -> u32 {
        cpu / self.threads_per_core.max(1)
    }
    /// 9950X (Zen 5): APIC ids follow the same sibling layout, so id/threads is the core. Verified for
    /// core 1 only (cpu 2 / APIC 2); other cores are not yet checked against a WHEA record.
    pub fn core_of_apic(&self, apic: u64) -> u32 {
        (apic / u64::from(self.threads_per_core.max(1))) as u32
    }
}

/// Builders for synthetic CPER buffers, shared by this crate's unit tests only.
#[cfg(test)]
pub(crate) mod testkit {
    #[allow(unused_imports)]
    use super::{guid_string, GUID_MCA, GUID_PROC_GENERIC};

    /// Build a CPER with the given sections (guid text, body).
    pub fn build(severity: u32, sections: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[0..4].copy_from_slice(b"CPER");
        b[10..12].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        b[12..16].copy_from_slice(&severity.to_le_bytes());
        let mut body_off = 128 + 72 * sections.len();
        let mut desc = Vec::new();
        let mut bodies: Vec<u8> = Vec::new();
        for (g, body) in sections {
            let mut d = vec![0u8; 72];
            d[0..4].copy_from_slice(&(body_off as u32).to_le_bytes());
            d[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
            d[16..32].copy_from_slice(&guid_bytes(g));
            desc.extend(d);
            bodies.extend(body);
            body_off += body.len();
        }
        b.extend(desc);
        b.extend(bodies);
        b
    }

    pub fn guid_bytes(g: &str) -> [u8; 16] {
        let h: String = g.chars().filter(|c| *c != '-').collect();
        let v = crate::record::hex_decode(&h).unwrap();
        let mut o = [0u8; 16];
        o[0..4].copy_from_slice(&[v[3], v[2], v[1], v[0]]);
        o[4..6].copy_from_slice(&[v[5], v[4]]);
        o[6..8].copy_from_slice(&[v[7], v[6]]);
        o[8..16].copy_from_slice(&v[8..16]);
        o
    }

    pub fn mca_body(cpu: u32, bank: u32, status: u64) -> Vec<u8> {
        let mut m = vec![0u8; 64];
        m[16..20].copy_from_slice(&cpu.to_le_bytes());
        m[36..40].copy_from_slice(&bank.to_le_bytes());
        m[40..48].copy_from_slice(&status.to_le_bytes());
        m
    }

    pub fn generic_body(apic: u64) -> Vec<u8> {
        let mut g = vec![0u8; 192];
        g[0..8].copy_from_slice(&0x17fu64.to_le_bytes());
        g[152..160].copy_from_slice(&apic.to_le_bytes());
        g
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;

    #[test]
    fn guid_roundtrip() {
        assert_eq!(
            guid_string(&guid_bytes(GUID_MCA)).as_deref(),
            Some(GUID_MCA)
        );
    }

    #[test]
    fn decodes_built_record() {
        let raw = build(
            2,
            &[
                (GUID_PROC_GENERIC, generic_body(2)),
                (GUID_MCA, mca_body(2, 0, 0x9C20_4000_000D_0175)),
            ],
        );
        let c = decode_cper(&raw).unwrap();
        assert_eq!(c.severity, CperSeverity::Corrected);
        let m = c.mca.unwrap();
        assert_eq!((m.cpu, m.bank, m.status), (2, 0, 0x9C20_4000_000D_0175));
        assert_eq!(c.apic_id, Some(2));
        assert!(!c.truncated);
    }

    #[test]
    fn truncated_records_do_not_panic() {
        let raw = build(2, &[(GUID_MCA, mca_body(2, 0, 1))]);
        for n in 0..raw.len() {
            let _ = decode_cper(&raw[..n]);
        }
        let cut = decode_cper(&raw[..raw.len() - 30]).unwrap();
        assert!(cut.truncated);
        assert!(cut.mca.is_none());
    }

    #[test]
    fn bad_input() {
        assert_eq!(decode_cper(&[0u8; 10]), Err(WheaError::TooShort(10)));
        assert_eq!(decode_cper(&[0u8; 200]), Err(WheaError::BadSignature));
    }

    #[test]
    fn filetime() {
        // any date after 1970 round-trips
        let ft = (1_795_952_422u64 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_to_utc(ft).unwrap().timestamp(), 1_795_952_422);
        assert!(filetime_to_utc(5).is_none());
    }

    #[test]
    fn core_map() {
        let m = CoreMap::default();
        assert_eq!(m.core_of_cpu(2), 1);
        assert_eq!(m.core_of_cpu(3), 1);
        assert_eq!(m.core_of_apic(2), 1);
        assert_eq!(
            CoreMap {
                threads_per_core: 1
            }
            .core_of_cpu(5),
            5
        );
    }
}
