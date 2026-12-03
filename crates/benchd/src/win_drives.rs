//! Drive temperatures and lifetime totals on Windows, with no driver and no admin right: the Storage class IOCTLs
//! (`IOCTL_STORAGE_QUERY_PROPERTY`) on `\\.\PhysicalDrive<n>`, opened with ZERO access rights (the handle can ask the driver for
//! descriptors; it can neither read nor write the disk). Nothing here sends anything but that one query IOCTL; there is no ATA
//! pass-through and no write path.
//!
//! Per drive, in this order:
//!   model         `StorageDeviceProperty` descriptor (vendor + product, the same text `disk.<n>` uses for `device`)
//!   NVMe          `StorageDeviceProtocolSpecificProperty`, NVMe SMART / health log page 0x02: composite temperature (Kelvin),
//!                 data units read / written (1 unit = 1000 x 512 = 512 000 bytes) -> temp + read_total + write_total
//!   otherwise     `StorageDeviceTemperatureProperty` (what SATA and USB drives expose through the class driver), temp only; a drive
//!                 that does not answer is skipped (no 0, no guess)
//!
//! Ids follow docs/CONTRACTS.md: `drive.<i>.temp` (C), `drive.<i>.read_total` / `write_total` (bytes). `<i>` is the PhysicalDrive
//! number, so the order is PhysicalDrive order (gaps are possible: a drive that answers nothing has no id). `device` is the model
//! name, the same string `disk.<n>` carries, so the UI can join the two namespaces by it.
//!
//! The parsers are pure functions over byte buffers (tested on every OS); only the I/O is `#[cfg(windows)]`.

#![cfg_attr(not(windows), allow(dead_code))]

use serde_json::{json, Value};

/// `STORAGE_PROPERTY_ID` values (checked against windows-sys on Windows, see `sys`).
const PROP_DEVICE: u32 = 0; // StorageDeviceProperty
const PROP_PROTOCOL_SPECIFIC: u32 = 50; // StorageDeviceProtocolSpecificProperty
const PROP_DEVICE_TEMPERATURE: u32 = 52; // StorageDeviceTemperatureProperty
const QUERY_STANDARD: u32 = 0; // PropertyStandardQuery
const PROTOCOL_NVME: u32 = 3; // ProtocolTypeNvme
const NVME_DATA_LOG_PAGE: u32 = 2; // NVMeDataTypeLogPage
const NVME_LOG_HEALTH: u32 = 2; // NVME_LOG_PAGE_HEALTH_INFO
/// sizeof(STORAGE_PROTOCOL_SPECIFIC_DATA) (ten ULONGs; the SDK's current layout with the three sub-values).
const PROTO_DATA_LEN: usize = 40;
/// Size of the NVMe health log page.
const NVME_LOG_LEN: usize = 512;
/// One NVMe "data unit" is 1000 x 512 bytes.
const NVME_UNIT_BYTES: u128 = 512_000;
/// How many PhysicalDrive numbers are tried.
pub const MAX_DRIVES: u32 = 32;

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u128_at(b: &[u8], o: usize) -> Option<u128> {
    Some(u128::from_le_bytes(b.get(o..o + 16)?.try_into().ok()?))
}

/// `STORAGE_PROPERTY_QUERY` (PropertyId, QueryType, then the AdditionalParameters bytes), as the byte string the IOCTL takes.
pub fn build_query(property_id: u32, additional: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + additional.len());
    v.extend_from_slice(&property_id.to_le_bytes());
    v.extend_from_slice(&QUERY_STANDARD.to_le_bytes());
    v.extend_from_slice(additional);
    v
}

/// The query for `StorageDeviceProperty`. 12 bytes: sizeof(STORAGE_PROPERTY_QUERY) is 12 (the one-byte AdditionalParameters
/// array is padded to 4), and the driver answers a shorter input with ERROR_BAD_LENGTH (24).
pub fn device_query() -> Vec<u8> {
    build_query(PROP_DEVICE, &[0; 4])
}

/// The query for `StorageDeviceTemperatureProperty`.
pub fn temperature_query() -> Vec<u8> {
    build_query(PROP_DEVICE_TEMPERATURE, &[0; 4])
}

/// The query for the NVMe health log (log page 0x02): STORAGE_PROPERTY_QUERY + STORAGE_PROTOCOL_SPECIFIC_DATA. The output buffer
/// must be `nvme_output_len()` bytes (descriptor header + protocol data + the 512-byte log).
pub fn nvme_health_query() -> Vec<u8> {
    let mut p = Vec::with_capacity(PROTO_DATA_LEN);
    for field in [
        PROTOCOL_NVME,        // ProtocolType
        NVME_DATA_LOG_PAGE,   // DataType
        NVME_LOG_HEALTH,      // ProtocolDataRequestValue (log id)
        0,                    // ProtocolDataRequestSubValue (offset, low)
        PROTO_DATA_LEN as u32, // ProtocolDataOffset
        NVME_LOG_LEN as u32,  // ProtocolDataLength
        0,                    // FixedProtocolReturnData
        0,                    // ProtocolDataRequestSubValue2 (offset, high)
        0,                    // SubValue3
        0,                    // SubValue4
    ] {
        p.extend_from_slice(&field.to_le_bytes());
    }
    debug_assert_eq!(p.len(), PROTO_DATA_LEN);
    build_query(PROP_PROTOCOL_SPECIFIC, &p)
}

pub fn nvme_output_len() -> usize {
    8 + PROTO_DATA_LEN + NVME_LOG_LEN
}

/// Vendor and product strings of a `STORAGE_DEVICE_DESCRIPTOR` (offsets are from the start of the descriptor, 0 = none), plus the
/// STORAGE_BUS_TYPE.
pub fn parse_device_descriptor(buf: &[u8]) -> Option<(String, String, u32)> {
    let size = u32_at(buf, 4)? as usize;
    if size < 36 || buf.len() < 36 {
        return None;
    }
    let text = |off: u32| -> String {
        let off = off as usize;
        if off == 0 || off >= buf.len() {
            return String::new();
        }
        let end = buf[off..].iter().position(|&b| b == 0).map_or(buf.len(), |p| off + p);
        String::from_utf8_lossy(&buf[off..end]).trim().to_string()
    };
    Some((text(u32_at(buf, 12)?), text(u32_at(buf, 16)?), u32_at(buf, 28)?))
}

/// A plausible drive temperature in C, else `None` (0 and the "invalid" 0x8000 are what drives that do not report one answer).
fn plausible_c(t: f64) -> Option<f64> {
    (t.is_finite() && t != 0.0 && (-40.0..=150.0).contains(&t)).then_some(t)
}

/// `STORAGE_TEMPERATURE_DATA_DESCRIPTOR`: header 24 bytes (Version, Size, Critical, Warning, InfoCount, ...), then
/// `STORAGE_TEMPERATURE_INFO` entries of 16 bytes (Index u16, Temperature i16 in C, ...). Entry with Index 0 is the device
/// (composite) temperature; without one the first entry is taken.
pub fn parse_temperature_descriptor(buf: &[u8]) -> Option<f64> {
    let count = u16_at(buf, 12)? as usize;
    let mut first = None;
    for k in 0..count.min(16) {
        let o = 24 + 16 * k;
        let (index, temp) = (u16_at(buf, o)?, u16_at(buf, o + 2)? as i16);
        if index == 0 {
            return plausible_c(temp as f64);
        }
        first.get_or_insert(temp);
    }
    first.and_then(|t| plausible_c(t as f64))
}

/// What the NVMe SMART / health log says. Totals are `None` when the 128-bit counters do not fit (never a wrong number).
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct NvmeHealth {
    pub temp_c: Option<f64>,
    pub read_bytes: Option<f64>,
    pub write_bytes: Option<f64>,
}

/// The output of the protocol-specific query: STORAGE_PROTOCOL_DATA_DESCRIPTOR (Version, Size, then STORAGE_PROTOCOL_SPECIFIC_DATA
/// whose `ProtocolDataOffset` is relative to its own start), then the 512-byte health log: byte 1..3 composite temperature
/// (Kelvin), 32..48 Data Units Read, 48..64 Data Units Written.
pub fn parse_nvme_health(buf: &[u8]) -> Option<NvmeHealth> {
    let spec = 8usize;
    if u32_at(buf, spec)? != PROTOCOL_NVME || u32_at(buf, spec + 4)? != NVME_DATA_LOG_PAGE {
        return None;
    }
    let (off, len) = (u32_at(buf, spec + 16)? as usize, u32_at(buf, spec + 20)? as usize);
    if len < 64 || off < 36 {
        return None;
    }
    let log = buf.get(spec + off..spec + off + len.min(NVME_LOG_LEN))?;
    if log.len() < 64 {
        return None;
    }
    let kelvin = u16_at(log, 1)?;
    let temp_c = (kelvin != 0 && kelvin != u16::MAX).then(|| kelvin as f64 - 273.15).and_then(plausible_c).map(|t| (t * 100.0).round() / 100.0);
    let bytes = |units: u128| units.checked_mul(NVME_UNIT_BYTES).filter(|b| *b < (1u128 << 63)).map(|b| b as f64);
    Some(NvmeHealth { temp_c, read_bytes: bytes(u128_at(log, 32)?), write_bytes: bytes(u128_at(log, 48)?) })
}

/// The readings of one drive; `device` is the model when known. Nothing is invented: a missing value is a missing reading.
pub fn drive_readings(i: u32, model: Option<&str>, temp_c: Option<f64>, read_bytes: Option<f64>, write_bytes: Option<f64>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut push = |id: String, label: String, unit: &str, v: f64| {
        let mut r = json!({ "id": id, "label": label, "group": "drives", "unit": unit, "value": v });
        if let Some(m) = model {
            r["device"] = json!(m);
        }
        out.push(r);
    };
    if let Some(t) = temp_c {
        push(format!("drive.{i}.temp"), format!("Drive {i} temperature"), "C", t);
    }
    if let Some(b) = read_bytes {
        push(format!("drive.{i}.read_total"), format!("Drive {i} data read"), "bytes", b);
    }
    if let Some(b) = write_bytes {
        push(format!("drive.{i}.write_total"), format!("Drive {i} data written"), "bytes", b);
    }
    out
}

// =====================================================================================================================
// Windows I/O
// =====================================================================================================================

#[cfg(windows)]
pub use sys::WinDrives;

#[cfg(windows)]
mod sys {
    use super::*;
    use std::collections::BTreeMap;
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, StorageDeviceProperty, StorageDeviceProtocolSpecificProperty, StorageDeviceTemperatureProperty,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // The numbers above must be the SDK's.
    const _: () = assert!(PROP_DEVICE == StorageDeviceProperty as u32);
    const _: () = assert!(PROP_PROTOCOL_SPECIFIC == StorageDeviceProtocolSpecificProperty as u32);
    const _: () = assert!(PROP_DEVICE_TEMPERATURE == StorageDeviceTemperatureProperty as u32);

    const BUS_NVME: u32 = 17; // BusTypeNvme

    /// Zero-access handle on `\\.\PhysicalDrive<n>`, closed on drop.
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(n: u32) -> Option<Handle> {
        let path: Vec<u16> = format!(r"\\.\PhysicalDrive{n}").encode_utf16().chain(std::iter::once(0)).collect();
        // dwDesiredAccess = 0: may query properties, cannot read or write the disk
        let h = unsafe { CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut()) };
        (h != INVALID_HANDLE_VALUE).then_some(Handle(h))
    }

    /// The one IOCTL this module sends: IOCTL_STORAGE_QUERY_PROPERTY with a standard (read) query. Returns the bytes written.
    fn query(h: &Handle, input: &[u8], out_len: usize) -> Option<Vec<u8>> {
        let mut out = vec![0u8; out_len];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                IOCTL_STORAGE_QUERY_PROPERTY,
                input.as_ptr() as *const core::ffi::c_void,
                input.len() as u32,
                out.as_mut_ptr() as *mut core::ffi::c_void,
                out.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        out.truncate(returned as usize);
        Some(out)
    }

    #[derive(Default)]
    struct Known {
        model: Option<String>,
        model_tries: u32,
        nvme: bool,
        /// The NVMe health log did not answer once: do not ask again (the temperature property is tried instead).
        no_nvme_log: bool,
        no_temp_prop: bool,
    }

    /// Drive temperatures and totals. Keeps per-drive facts (model, which query works) so a poll is one or two IOCTLs per drive.
    #[derive(Default)]
    pub struct WinDrives {
        known: Mutex<BTreeMap<u32, Known>>,
    }

    const MODEL_ATTEMPTS: u32 = 5;

    impl WinDrives {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn readings(&self) -> Vec<Value> {
            let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            for n in 0..MAX_DRIVES {
                let Some(h) = open(n) else { continue };
                let k = known.entry(n).or_default();
                if k.model.is_none() && k.model_tries < MODEL_ATTEMPTS {
                    k.model_tries += 1;
                    if let Some((vendor, product, bus)) = query(&h, &device_query(), 1024).and_then(|b| parse_device_descriptor(&b)) {
                        k.model = crate::disk::device_label(&vendor, &product);
                        k.nvme = bus == BUS_NVME;
                    }
                }
                let (mut temp, mut read, mut write) = (None, None, None);
                if k.nvme && !k.no_nvme_log {
                    match query(&h, &nvme_health_query(), nvme_output_len()).and_then(|b| parse_nvme_health(&b)) {
                        Some(hl) => (temp, read, write) = (hl.temp_c, hl.read_bytes, hl.write_bytes),
                        None => k.no_nvme_log = true,
                    }
                }
                if temp.is_none() && !k.no_temp_prop {
                    temp = query(&h, &temperature_query(), 256).and_then(|b| parse_temperature_descriptor(&b));
                    if temp.is_none() && !k.nvme {
                        k.no_temp_prop = true; // SATA / USB that does not expose it: skip for good
                    }
                }
                out.extend(drive_readings(n, k.model.as_deref(), temp, read, write));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(b: &mut [u8], o: usize, bytes: &[u8]) {
        b[o..o + bytes.len()].copy_from_slice(bytes);
    }

    #[test]
    fn queries_have_the_sdk_layout() {
        assert_eq!(device_query(), [0; 12]);
        let t = temperature_query();
        assert_eq!(&t[..8], [52, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(t.len(), 12);
        let q = nvme_health_query();
        assert_eq!(q.len(), 8 + 40);
        assert_eq!(&q[..8], [50, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(u32_at(&q, 8), Some(3)); // ProtocolTypeNvme
        assert_eq!(u32_at(&q, 12), Some(2)); // NVMeDataTypeLogPage
        assert_eq!(u32_at(&q, 16), Some(2)); // health log
        assert_eq!(u32_at(&q, 24), Some(40)); // ProtocolDataOffset
        assert_eq!(u32_at(&q, 28), Some(512)); // ProtocolDataLength
        assert_eq!(nvme_output_len(), 8 + 40 + 512);
    }

    #[test]
    fn device_descriptor_strings_and_bus() {
        let mut b = vec![0u8; 128];
        put(&mut b, 4, &100u32.to_le_bytes());
        put(&mut b, 12, &40u32.to_le_bytes()); // vendor
        put(&mut b, 16, &48u32.to_le_bytes()); // product
        put(&mut b, 28, &17u32.to_le_bytes()); // NVMe
        put(&mut b, 40, b"NVMe\0");
        put(&mut b, 48, b"WD_BLACK SN850X 2000GB \0");
        assert_eq!(parse_device_descriptor(&b), Some(("NVMe".into(), "WD_BLACK SN850X 2000GB".into(), 17)));
        // no vendor string
        put(&mut b, 12, &0u32.to_le_bytes());
        assert_eq!(parse_device_descriptor(&b).unwrap().0, "");
        // offsets past the end do not panic
        put(&mut b, 16, &9999u32.to_le_bytes());
        assert_eq!(parse_device_descriptor(&b).unwrap().1, "");
        assert_eq!(parse_device_descriptor(&b[..20]), None);
    }

    fn temp_desc(infos: &[(u16, i16)]) -> Vec<u8> {
        let mut b = vec![0u8; 24 + 16 * infos.len()];
        put(&mut b, 12, &(infos.len() as u16).to_le_bytes());
        for (k, (idx, t)) in infos.iter().enumerate() {
            put(&mut b, 24 + 16 * k, &idx.to_le_bytes());
            put(&mut b, 26 + 16 * k, &t.to_le_bytes());
        }
        b
    }

    #[test]
    fn temperature_descriptor() {
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[(0, 41)])), Some(41.0));
        // the composite (index 0) wins over sensor 1 even when listed later
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[(1, 55), (0, 38)])), Some(38.0));
        // no index 0: the first entry
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[(2, 47), (3, 60)])), Some(47.0));
        // not reported / invalid / absurd -> no reading, never 0
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[(0, 0)])), None);
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[(0, i16::MIN)])), None);
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[(0, 900)])), None);
        assert_eq!(parse_temperature_descriptor(&temp_desc(&[])), None);
        // truncated buffer
        let mut b = temp_desc(&[(0, 41)]);
        b.truncate(27);
        assert_eq!(parse_temperature_descriptor(&b), None);
        assert_eq!(parse_temperature_descriptor(&[]), None);
    }

    fn health_out(kelvin: u16, read_units: u128, write_units: u128) -> Vec<u8> {
        let mut b = vec![0u8; nvme_output_len()];
        put(&mut b, 4, &48u32.to_le_bytes()); // descriptor Size
        put(&mut b, 8, &3u32.to_le_bytes()); // ProtocolTypeNvme
        put(&mut b, 12, &2u32.to_le_bytes()); // log page
        put(&mut b, 16, &2u32.to_le_bytes());
        put(&mut b, 24, &40u32.to_le_bytes()); // ProtocolDataOffset
        put(&mut b, 28, &512u32.to_le_bytes());
        let log = 8 + 40;
        put(&mut b, log + 1, &kelvin.to_le_bytes());
        put(&mut b, log + 32, &read_units.to_le_bytes());
        put(&mut b, log + 48, &write_units.to_le_bytes());
        b
    }

    #[test]
    fn nvme_health_log() {
        let h = parse_nvme_health(&health_out(312, 1_000_000, 51_364)).unwrap();
        assert_eq!(h.temp_c, Some(38.85));
        assert_eq!(h.read_bytes, Some(512_000_000_000.0));
        assert_eq!(h.write_bytes, Some(51_364.0 * 512_000.0));
        // an unreported temperature leaves the totals alone
        let h = parse_nvme_health(&health_out(0, 10, 20)).unwrap();
        assert_eq!((h.temp_c, h.read_bytes, h.write_bytes), (None, Some(5_120_000.0), Some(10_240_000.0)));
        let h = parse_nvme_health(&health_out(u16::MAX, 0, 0)).unwrap();
        assert_eq!(h.temp_c, None);
        // a counter that does not fit is dropped, not wrapped
        let h = parse_nvme_health(&health_out(300, u128::MAX, 7)).unwrap();
        assert_eq!((h.read_bytes, h.write_bytes), (None, Some(3_584_000.0)));
    }

    #[test]
    fn nvme_health_rejects_bad_buffers() {
        let good = health_out(310, 1, 1);
        assert!(parse_nvme_health(&good).is_some());
        assert_eq!(parse_nvme_health(&good[..100]), None); // short
        assert_eq!(parse_nvme_health(&[]), None);
        let mut ata = good.clone();
        put(&mut ata, 8, &2u32.to_le_bytes()); // ProtocolTypeAta
        assert_eq!(parse_nvme_health(&ata), None);
        let mut off = good.clone();
        put(&mut off, 24, &100_000u32.to_le_bytes()); // offset beyond the buffer
        assert_eq!(parse_nvme_health(&off), None);
        let mut len = good;
        put(&mut len, 28, &8u32.to_le_bytes()); // log too short to hold the counters
        assert_eq!(parse_nvme_health(&len), None);
    }

    #[test]
    fn readings_follow_the_contract() {
        let r = drive_readings(1, Some("WD_BLACK SN850X 2000GB"), Some(39.0), Some(1.0e12), Some(5.0e13));
        let ids: Vec<&str> = r.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["drive.1.temp", "drive.1.read_total", "drive.1.write_total"]);
        assert_eq!(r[0]["unit"], "C");
        assert_eq!(r[1]["unit"], "bytes");
        assert!(r.iter().all(|x| x["device"] == "WD_BLACK SN850X 2000GB" && x["group"] == "drives"));
        // nothing known -> nothing emitted; no model -> no device field
        assert!(drive_readings(0, Some("x"), None, None, None).is_empty());
        let r = drive_readings(0, None, Some(30.0), None, None);
        assert_eq!(r.len(), 1);
        assert!(r[0].get("device").is_none());
    }
}
