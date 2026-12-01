//! Disk throughput and busy counters (0.2 monitor detail views): `disk.<n>.read_rate`, `disk.<n>.write_rate` (B/s) and
//! `disk.<n>.busy` (%), merged by [`crate::sensors::SensorService`] into the snapshot it builds from the bridge's readings.
//!
//! Windows reads the PhysicalDisk performance counters through PDH:
//!
//! | reading | PDH counter (English path, so it works on any UI language) | conversion |
//! |---|---|---|
//! | `disk.<n>.read_rate` | `\PhysicalDisk(*)\Disk Read Bytes/sec` | as is |
//! | `disk.<n>.write_rate` | `\PhysicalDisk(*)\Disk Write Bytes/sec` | as is |
//! | `disk.<n>.busy` | `\PhysicalDisk(*)\% Idle Time` | `100 - idle`, clamped to 0..100 |
//!
//! The PDH instance name is `<n> <drive letters>` (`0 C:`, `1 D: E:`, `2` for a disk with no letter); `<n>` is the disk number
//! and the whole instance name is the reading's `label`. The `_Total` instance is skipped, and so is any instance whose name
//! does not start with a disk number: benchd never invents a number. `group` is `drives`. `device` is the drive's own name from
//! `IOCTL_STORAGE_QUERY_PROPERTY` on `\\.\PhysicalDrive<n>` (opened with no access rights, a query only), so the app can join
//! `disk.<n>` to `drive.<i>` (LHM) by name: the two numberings are not guaranteed to match.
//!
//! A counter that has no valid value (the first sample after the query is opened, a status other than "valid data", PDH not
//! available at all) gives no reading for that sample. There is never a 0 for "unknown".
//!
//! TODO(linux): read `/proc/diskstats` (sectors read/written x 512 over the elapsed time, and `io_ticks` for busy), numbering
//! the disks by `sd*`/`nvme*n*` name order, and fill `device` from `/sys/block/<dev>/device/model`. Until then Linux has no
//! `disk.*` readings.

use cb_types::Reading;
use std::sync::Arc;

/// One PhysicalDisk instance at one sampling instant. `None` = that counter had no valid value this time.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskSample {
    /// The PDH instance name, e.g. `0 C:` or `_Total`.
    pub instance: String,
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    /// `% Idle Time`, 0..100.
    pub idle_pct: Option<f64>,
    /// The drive's own name, when the source could ask for it.
    pub device: Option<String>,
}

/// Where disk counters come from. `sample` is blocking and may be slow when the OS counters are unwell: the caller runs it on
/// the blocking pool under a timeout.
pub trait DiskSource: Send + Sync {
    /// The current samples. Empty when nothing is available yet (or ever).
    fn sample(&self) -> Vec<DiskSample>;
}

/// The disk number at the start of a PDH instance name: `0 C:` -> 0, `12` -> 12. `_Total` and anything else -> `None`.
pub fn disk_number(instance: &str) -> Option<u32> {
    let digits: &str = instance.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("");
    if digits.is_empty() || digits.len() > 4 {
        return None;
    }
    // what follows the number must be the end or a space ("0 C:"), not more name ("0abc")
    let rest = &instance[digits.len()..];
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    digits.parse().ok()
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Turn samples into contract readings. Pure. Ordered by disk number, three readings per disk at most. A counter without a
/// valid value (`None`, NaN, infinite, a negative rate) gives no reading.
pub fn readings_from_samples(samples: &[DiskSample]) -> Vec<Reading> {
    let mut disks: Vec<(u32, &DiskSample)> = Vec::new();
    for s in samples {
        if let Some(n) = disk_number(&s.instance) {
            if !disks.iter().any(|(m, _)| *m == n) {
                disks.push((n, s));
            }
        }
    }
    disks.sort_by_key(|(n, _)| *n);
    let mut out = Vec::new();
    for (n, s) in disks {
        let mk = |suffix: &str, unit: &str, value: f64| {
            let mut r = Reading::new(format!("disk.{n}.{suffix}"), s.instance.clone(), "drives", unit, value);
            r.device = s.device.clone();
            r
        };
        let rate = |v: Option<f64>| v.filter(|x| x.is_finite() && *x >= 0.0);
        if let Some(v) = rate(s.read_bps) {
            out.push(mk("read_rate", "B/s", v));
        }
        if let Some(v) = rate(s.write_bps) {
            out.push(mk("write_rate", "B/s", v));
        }
        if let Some(idle) = s.idle_pct.filter(|x| x.is_finite()) {
            out.push(mk("busy", "%", round3(100.0 - idle.clamp(0.0, 100.0))));
        }
    }
    out
}

/// The drive's own name from the storage descriptor's vendor and product strings. NVMe and SATA drives put the whole model in the
/// product ("WD_BLACK SN850X 2000GB"); a generic bus word in the vendor field ("NVMe", "ATA") is not part of the name.
pub fn device_label(vendor: &str, product: &str) -> Option<String> {
    let (vendor, product) = (vendor.trim(), product.trim());
    if product.is_empty() {
        return None;
    }
    let generic = ["", "nvme", "ata", "scsi", "sata"].iter().any(|g| vendor.eq_ignore_ascii_case(g));
    if generic || product.to_ascii_lowercase().starts_with(&vendor.to_ascii_lowercase()) {
        Some(product.to_string())
    } else {
        Some(format!("{vendor} {product}"))
    }
}

/// The real source for this OS, or `None` when there is none yet (Linux: see the TODO at the top).
pub fn default_source() -> Option<Arc<dyn DiskSource>> {
    #[cfg(windows)]
    {
        Some(Arc::new(PdhDisks::new()))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

// =====================================================================================================================
// Windows: PDH
// =====================================================================================================================

/// PDH helpers shared with the GPU memory counters (`crate::gpumem`), which live next to this code on purpose: one place that knows
/// how to read a wildcard counter array.
#[cfg(windows)]
pub(crate) mod pdh {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Performance::{
        PdhGetFormattedCounterArrayW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER,
        PDH_MORE_DATA,
    };

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Every instance of a wildcard counter with its value (`None` when PDH did not call it valid data).
    pub fn counter_values(counter: PDH_HCOUNTER) -> Result<Vec<(String, Option<f64>)>, u32> {
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            let st = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, null_mut());
            if st != PDH_MORE_DATA {
                return Err(st);
            }
            // u64 elements: the items need 8-byte alignment
            let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8) + 1];
            let st = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W);
            if st != 0 {
                return Err(st);
            }
            let items = std::slice::from_raw_parts(buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W, count as usize);
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                if it.szName.is_null() {
                    continue;
                }
                let mut len = 0usize;
                while *it.szName.add(len) != 0 {
                    len += 1;
                }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, len));
                let st = it.FmtValue.CStatus;
                let v = if st == PDH_CSTATUS_VALID_DATA || st == PDH_CSTATUS_NEW_DATA { Some(it.FmtValue.Anonymous.doubleValue) } else { None };
                out.push((name, v));
            }
            Ok(out)
        }
    }
}

#[cfg(windows)]
pub use win::PdhDisks;

#[cfg(windows)]
mod win {
    use super::pdh::{counter_values, wide};
    use super::{device_label, disk_number, DiskSample, DiskSource};
    use std::collections::{BTreeMap, HashMap};
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, StorageDeviceProperty, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
    };
    use windows_sys::Win32::System::Performance::{PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW, PDH_HCOUNTER, PDH_HQUERY};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// After a failed open or collect, wait this long before trying again.
    const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(30);
    /// The query is closed and reopened this often so a disk plugged in later is picked up whatever PDH does with wildcards.
    const REOPEN_EVERY: Duration = Duration::from_secs(600);
    /// A drive whose name could not be read is asked this many times, then left unnamed.
    const NAME_ATTEMPTS: u8 = 3;

    /// An open PDH query with the three PhysicalDisk wildcard counters.
    struct Query {
        query: PDH_HQUERY,
        read: PDH_HCOUNTER,
        write: PDH_HCOUNTER,
        idle: PDH_HCOUNTER,
    }

    // The handles are opaque and only ever used under the Mutex in `PdhDisks`.
    unsafe impl Send for Query {}

    impl Drop for Query {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    impl Query {
        fn open() -> Result<Query, u32> {
            unsafe {
                let mut q: PDH_HQUERY = null_mut();
                let st = PdhOpenQueryW(null(), 0, &mut q);
                if st != 0 {
                    return Err(st);
                }
                let mut me = Query { query: q, read: null_mut(), write: null_mut(), idle: null_mut() };
                let paths = [
                    (r"\PhysicalDisk(*)\Disk Read Bytes/sec", 0usize),
                    (r"\PhysicalDisk(*)\Disk Write Bytes/sec", 1),
                    (r"\PhysicalDisk(*)\% Idle Time", 2),
                ];
                for (path, which) in paths {
                    let w = wide(path);
                    let slot = match which {
                        0 => &mut me.read,
                        1 => &mut me.write,
                        _ => &mut me.idle,
                    };
                    let st = PdhAddEnglishCounterW(q, w.as_ptr(), 0, slot);
                    if st != 0 {
                        return Err(st); // `me` is dropped and closes the query
                    }
                }
                Ok(me)
            }
        }

        fn collect(&self) -> Result<(), u32> {
            match unsafe { PdhCollectQueryData(self.query) } {
                0 => Ok(()),
                st => Err(st),
            }
        }

        /// Every instance of a wildcard counter with its value (`None` when PDH did not call it valid data).
        fn values(&self, counter: PDH_HCOUNTER) -> Result<Vec<(String, Option<f64>)>, u32> {
            counter_values(counter)
        }
    }

    struct State {
        query: Option<Query>,
        opened: Instant,
        /// The first collect after opening only primes the rate counters; it has no values.
        primed: bool,
        next_try: Instant,
        warned: bool,
        /// disk number -> (name, attempts so far)
        names: HashMap<u32, (Option<String>, u8)>,
    }

    /// PhysicalDisk counters through PDH. Cheap: three wildcard counters, one collect per call. `sample` never blocks behind a
    /// previous call that is still running (it returns nothing), so a hung counter cannot pile up threads.
    pub struct PdhDisks {
        state: Mutex<State>,
    }

    impl PdhDisks {
        pub fn new() -> Self {
            let now = Instant::now();
            PdhDisks { state: Mutex::new(State { query: None, opened: now, primed: false, next_try: now, warned: false, names: HashMap::new() }) }
        }
    }

    impl Default for PdhDisks {
        fn default() -> Self {
            Self::new()
        }
    }

    impl DiskSource for PdhDisks {
        fn sample(&self) -> Vec<DiskSample> {
            let Ok(mut g) = self.state.try_lock() else { return Vec::new() };
            let now = Instant::now();
            if g.query.is_some() && now.duration_since(g.opened) > REOPEN_EVERY {
                g.query = None;
                g.next_try = now;
                g.names.clear(); // a disk number may belong to another drive by now
            }
            if g.query.is_none() {
                if now < g.next_try {
                    return Vec::new();
                }
                match Query::open() {
                    Ok(q) => {
                        g.query = Some(q);
                        g.opened = now;
                        g.primed = false;
                    }
                    Err(code) => {
                        if !g.warned {
                            g.warned = true;
                            log_warn!("disk counters: PDH could not open the PhysicalDisk counters (status 0x{code:08X}); there will be no disk.* readings");
                        }
                        g.next_try = now + RETRY_AFTER_FAILURE;
                        return Vec::new();
                    }
                }
            }
            let collected = g.query.as_ref().map(|q| q.collect());
            if let Some(Err(code)) = collected {
                if !g.warned {
                    g.warned = true;
                    log_warn!("disk counters: PdhCollectQueryData failed (status 0x{code:08X}); trying again later");
                }
                g.query = None;
                g.next_try = now + RETRY_AFTER_FAILURE;
                return Vec::new();
            }
            if !g.primed {
                g.primed = true;
                return Vec::new();
            }
            let q = g.query.as_ref().expect("opened above");
            // A counter array that cannot be read this time (no valid interval yet, a counter in a bad state) is simply absent.
            let (r, w, i) = (q.values(q.read), q.values(q.write), q.values(q.idle));
            let mut by_instance: BTreeMap<String, DiskSample> = BTreeMap::new();
            for (list, which) in [(r, 0), (w, 1), (i, 2)] {
                let Ok(list) = list else { continue };
                for (name, v) in list {
                    let e = by_instance.entry(name.clone()).or_insert_with(|| DiskSample { instance: name, read_bps: None, write_bps: None, idle_pct: None, device: None });
                    match which {
                        0 => e.read_bps = v,
                        1 => e.write_bps = v,
                        _ => e.idle_pct = v,
                    }
                }
            }
            let mut out: Vec<DiskSample> = by_instance.into_values().collect();
            for s in out.iter_mut() {
                if let Some(n) = disk_number(&s.instance) {
                    let entry = g.names.entry(n).or_insert((None, 0));
                    if entry.0.is_none() && entry.1 < NAME_ATTEMPTS {
                        entry.1 += 1;
                        entry.0 = physical_drive_name(n);
                    }
                    s.device = entry.0.clone();
                }
            }
            out
        }
    }

    /// The drive's own name (`\\.\PhysicalDrive<n>`, storage device descriptor), or `None` when it cannot be asked.
    pub fn physical_drive_name(n: u32) -> Option<String> {
        unsafe {
            let path = wide(&format!(r"\\.\PhysicalDrive{n}"));
            // no access rights: enough to ask the driver for its descriptor, and no way to read or write the disk
            let h = CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
            let mut buf = vec![0u64; 128]; // 1 KiB, 8-byte aligned
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &query as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                (buf.len() * 8) as u32,
                &mut returned,
                null_mut(),
            );
            CloseHandle(h);
            if ok == 0 || (returned as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, returned as usize);
            let d = &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR);
            // the offsets are byte offsets from the start of the descriptor; 0 = no such string
            let text = |off: u32| -> String {
                let off = off as usize;
                if off == 0 || off >= bytes.len() {
                    return String::new();
                }
                let end = bytes[off..].iter().position(|&b| b == 0).map_or(bytes.len(), |p| off + p);
                String::from_utf8_lossy(&bytes[off..end]).to_string()
            };
            device_label(&text(d.VendorIdOffset), &text(d.ProductIdOffset))
        }
    }
}

// =====================================================================================================================
// Tests
// =====================================================================================================================

#[cfg(test)]
pub mod fakes {
    use super::*;
    use std::sync::Mutex;

    /// A disk source you can set. `calls` counts `sample()` calls.
    #[derive(Default)]
    pub struct FakeDisks {
        pub samples: Mutex<Vec<DiskSample>>,
        pub calls: std::sync::atomic::AtomicUsize,
    }

    impl FakeDisks {
        pub fn new(samples: Vec<DiskSample>) -> Self {
            FakeDisks { samples: Mutex::new(samples), calls: Default::default() }
        }
    }

    impl DiskSource for FakeDisks {
        fn sample(&self) -> Vec<DiskSample> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.samples.lock().unwrap().clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensors::reading_problem;

    fn s(instance: &str, read: Option<f64>, write: Option<f64>, idle: Option<f64>, device: Option<&str>) -> DiskSample {
        DiskSample { instance: instance.into(), read_bps: read, write_bps: write, idle_pct: idle, device: device.map(String::from) }
    }

    fn by_id<'a>(rs: &'a [Reading], id: &str) -> Option<&'a Reading> {
        rs.iter().find(|r| r.id == id)
    }

    #[test]
    fn instance_names_map_to_disk_numbers() {
        assert_eq!(disk_number("0 C:"), Some(0));
        assert_eq!(disk_number("1 D: E:"), Some(1));
        assert_eq!(disk_number("2"), Some(2));
        assert_eq!(disk_number("12 F:"), Some(12));
        for bad in ["_Total", "", "C:", "x 0", "0abc", " 0", "99999 C:", "-1 C:"] {
            assert_eq!(disk_number(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn counter_samples_become_contract_readings() {
        let samples = vec![
            s("0 C:", Some(1_048_576.0), Some(262_144.0), Some(96.5), Some("WD_BLACK SN850X 2000GB")),
            s("1 D: E:", Some(0.0), Some(0.0), Some(100.0), None),
            s("_Total", Some(9.0), Some(9.0), Some(50.0), None),
        ];
        let rs = readings_from_samples(&samples);
        // two disks x three readings; _Total is skipped
        assert_eq!(rs.len(), 6, "{:?}", rs.iter().map(|r| &r.id).collect::<Vec<_>>());
        assert!(rs.iter().all(|r| !r.id.contains("Total") && r.group == "drives"));
        let r = by_id(&rs, "disk.0.read_rate").unwrap();
        assert_eq!((r.value, r.unit.as_str(), r.label.as_str(), r.device.as_deref()), (1_048_576.0, "B/s", "0 C:", Some("WD_BLACK SN850X 2000GB")));
        assert_eq!(by_id(&rs, "disk.0.write_rate").unwrap().value, 262_144.0);
        // busy = 100 - idle, without float noise
        let b = by_id(&rs, "disk.0.busy").unwrap();
        assert_eq!((b.value, b.unit.as_str()), (3.5, "%"));
        // the second disk: label is the whole instance name, no device when the source could not name it, idle 100 = 0 % busy (a real 0)
        let b1 = by_id(&rs, "disk.1.busy").unwrap();
        assert_eq!((b1.value, b1.label.as_str(), b1.device.clone()), (0.0, "1 D: E:", None));
        assert_eq!(by_id(&rs, "disk.1.read_rate").unwrap().value, 0.0);
        // ordered by disk number, and every reading is acceptable to the id table
        let ids: Vec<&str> = rs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["disk.0.read_rate", "disk.0.write_rate", "disk.0.busy", "disk.1.read_rate", "disk.1.write_rate", "disk.1.busy"]);
        for r in &rs {
            assert_eq!(reading_problem(r), None, "{}", r.id);
        }
    }

    #[test]
    fn a_counter_without_a_valid_value_gives_no_reading_never_zero() {
        let rs = readings_from_samples(&[s("0 C:", None, Some(5.0), None, None)]);
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].id, "disk.0.write_rate");
        // not finite, or a negative rate, is "no value" too
        let rs = readings_from_samples(&[s("3 G:", Some(f64::NAN), Some(-1.0), Some(f64::INFINITY), None)]);
        assert!(rs.is_empty(), "{rs:?}");
        // nothing sampled (PDH unavailable, or the first sample after opening): no readings at all
        assert!(readings_from_samples(&[]).is_empty());
    }

    #[test]
    fn busy_is_clamped_to_the_percent_range() {
        let rs = readings_from_samples(&[s("0 C:", None, None, Some(100.7), None), s("1 D:", None, None, Some(-3.0), None)]);
        assert_eq!(by_id(&rs, "disk.0.busy").unwrap().value, 0.0);
        assert_eq!(by_id(&rs, "disk.1.busy").unwrap().value, 100.0);
        // a long float tail is rounded away
        let rs = readings_from_samples(&[s("0 C:", None, None, Some(99.87), None)]);
        assert_eq!(by_id(&rs, "disk.0.busy").unwrap().value, 0.13);
    }

    #[test]
    fn two_instances_with_one_disk_number_keep_the_first() {
        let rs = readings_from_samples(&[s("0 C:", Some(1.0), None, None, None), s("0 X:", Some(2.0), None, None, None)]);
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].value, 1.0);
    }

    #[test]
    fn drive_names_drop_generic_bus_vendors() {
        assert_eq!(device_label("NVMe", "WD_BLACK SN850X 2000GB").as_deref(), Some("WD_BLACK SN850X 2000GB"));
        assert_eq!(device_label("", "Samsung SSD 990 PRO 2TB").as_deref(), Some("Samsung SSD 990 PRO 2TB"));
        assert_eq!(device_label("ATA     ", "Samsung SSD 860 EVO 500GB ").as_deref(), Some("Samsung SSD 860 EVO 500GB"));
        assert_eq!(device_label("SanDisk", "Extreme").as_deref(), Some("SanDisk Extreme"));
        // the vendor is not repeated when the product already starts with it
        assert_eq!(device_label("Samsung", "Samsung SSD 970").as_deref(), Some("Samsung SSD 970"));
        assert_eq!(device_label("NVMe", "   "), None);
        assert_eq!(device_label("", ""), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_has_no_disk_source_yet() {
        assert!(default_source().is_none());
    }

    /// Read-only: asks this PC's PDH for the PhysicalDisk counters twice. Needs no rights and changes nothing. A machine whose
    /// counters are disabled gives no samples, which is a valid answer (the test then only checks that nothing was invented).
    #[cfg(windows)]
    #[test]
    fn pdh_on_this_machine_gives_sane_samples_or_none() {
        let src = PdhDisks::new();
        assert!(src.sample().is_empty(), "the first collect only primes the rate counters");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let samples = src.sample();
        eprintln!("pdh disks: {samples:?}");
        for x in &samples {
            for v in [x.read_bps, x.write_bps].into_iter().flatten() {
                assert!(v.is_finite() && v >= 0.0, "{x:?}");
            }
            if let Some(i) = x.idle_pct {
                assert!(i.is_finite() && (0.0..=100.0001).contains(&i), "{x:?}");
            }
        }
        let rs = readings_from_samples(&samples);
        for r in &rs {
            assert_eq!(reading_problem(r), None, "{}", r.id);
        }
        // the first PhysicalDrive (a real one on this PC) can be asked for its name without any rights
        if let Some(n) = super::win::physical_drive_name(0) {
            assert!(!n.trim().is_empty());
            eprintln!("PhysicalDrive0 is {n:?}");
        }
    }
}
