//! Builds `SystemInfo`: CPU facts and probed capabilities from the bridge, BIOS capabilities and board facts from the BIOS reader.
//!
//! Rules (CONTRACTS): `caps` are PROBED at start. An SMU capability counts only when the bridge says its SMU status was OK;
//! nothing is inferred from a zero result. `*_write` and `fans_write` are false in v1 whatever the hardware could do.

use crate::backends::*;
use crate::daemon::{blocking, Daemon};
use cb_types::{BoardInfo, Caps, CpuInfo, SystemInfo, PROTOCOL_VERSION};
use serde_json::Value;
use std::time::Duration;

fn unknown_board() -> BoardInfo {
    BoardInfo { vendor: "unknown".into(), model: "unknown".into(), bios_version: "unknown".into(), bios_date: None }
}

pub fn os_name() -> &'static str {
    if cfg!(windows) { "windows" } else { "linux" }
}

/// Strict: only a JSON `true` counts.
fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(|b| b.as_bool()) == Some(true)
}

/// Apply the probe answer to the caps. The shaper read is additionally refused when its SMU status is present and not "OK"
/// (the public ZenStates call returns zeros on UNKNOWN_CMD; a zero table must never look like a capability).
pub fn apply_probe(caps: &mut Caps, probe: &Value) {
    caps.co_read = flag(probe, "co_read");
    caps.pbo_read = flag(probe, "pbo_read");
    caps.shaper_read = flag(probe, "shaper_read");
    if let Some(st) = probe.get("statuses").and_then(|s| s.get("GetAllCurveShaperMargins")).and_then(|s| s.as_str()) {
        if st != "OK" {
            caps.shaper_read = false;
        }
    }
    // v1 is read-only.
    caps.co_write = false;
    caps.pbo_write = false;
    caps.shaper_write = false;
    caps.fans_write = false;
}

/// The SMU status string behind a capability, for `*_reason` text. `None` when the probe did not list it.
pub fn shaper_status(probe: &Value) -> Option<String> {
    probe.get("statuses").and_then(|s| s.get("GetAllCurveShaperMargins")).and_then(|s| s.as_str()).map(|s| s.to_string())
}

/// Returns the info and whether it is complete enough to cache (the bridge answered hello, probe and sensors).
pub async fn build(d: &Daemon) -> (SystemInfo, bool) {
    let bios = d.backends.bios.clone();
    let (bios_caps, board) = match blocking(move || (bios.caps(), bios.board())).await {
        Ok(x) => x,
        Err(e) => {
            log_warn!("BIOS reader failed: {}", e.message);
            (BiosCaps::default(), None)
        }
    };
    #[cfg(windows)]
    let board = board.or_else(board_from_registry);
    let board = board.unwrap_or_else(unknown_board);

    let mut caps = Caps { nvram_read: bios_caps.nvram_read, ifr_layout: bios_caps.ifr_layout.clone(), ..Caps::default() };
    let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(0);
    let mut cpu = CpuInfo { name: "unknown".into(), codename: "unknown".into(), cores: 0, threads, ccds: 0 };
    let mut smu_version = None;
    let mut complete = true;

    if d.backends.bridge.status() == BridgeStatus::NotApplicable {
        #[cfg(target_os = "linux")]
        {
            cpu.name = linux_cpu_name().unwrap_or_else(|| "unknown".into());
            // Physical cores, not threads: the BIOS reader uses this to decide how many per-core CO slots are real.
            // 0 (unknown) when /proc/cpuinfo has no topology: better than a wrong count.
            cpu.cores = linux_cpu_cores().unwrap_or(0);
        }
    } else {
        match d.backends.bridge.call(BridgeCmd::Hello, serde_json::json!({})).await {
            Ok(h) => {
                cpu.name = h.get("cpu_name").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                cpu.codename = h.get("codename").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                cpu.cores = h.get("cores").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                cpu.ccds = h.get("ccds").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                smu_version = h.get("smu_version").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
                if let Some(p) = h.get("pawnio").and_then(|v| v.as_str()) {
                    if p != "ok" {
                        log_warn!("PawnIO is {p}: SMU reads will not work until the driver is installed");
                    }
                }
            }
            Err(e) => {
                log_warn!("system.info: bridge hello failed: {e}");
                complete = false;
            }
        }
        match d.backends.bridge.call(BridgeCmd::Probe, serde_json::json!({})).await {
            Ok(p) => {
                apply_probe(&mut caps, &p);
                *d.last_probe.lock().unwrap() = Some(p);
            }
            Err(e) => {
                log_warn!("system.info: bridge probe failed: {e}");
                complete = false;
            }
        }
        match d.sensors.snapshot(Duration::from_secs(5)).await {
            Ok(s) => {
                caps.sensors = !s.readings.is_empty();
                caps.dimm_temps = s.readings.iter().any(|r| r.id.starts_with("mem.dimm."));
                caps.fans_read = s.readings.iter().any(|r| r.id.starts_with("fan.") && r.id.ends_with(".rpm"));
            }
            Err(e) => {
                log_warn!("system.info: sensor probe failed: {e}");
                complete = false;
            }
        }
    }

    let info = SystemInfo {
        v: PROTOCOL_VERSION,
        cpu,
        board,
        smu_version,
        os: os_name().into(),
        caps,
        benchd_version: env!("CARGO_PKG_VERSION").into(),
        bridge: d.backends.bridge.status().as_str().into(),
    };
    (info, complete)
}

#[cfg(target_os = "linux")]
fn linux_cpu_name() -> Option<String> {
    let t = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    t.lines().find_map(|l| l.strip_prefix("model name").and_then(|r| r.split(':').nth(1)).map(|s| s.trim().to_string()))
}

#[cfg(target_os = "linux")]
fn linux_cpu_cores() -> Option<u32> {
    physical_cores(&std::fs::read_to_string("/proc/cpuinfo").ok()?)
}

/// Physical cores from `/proc/cpuinfo` text: the number of distinct (`physical id`, `core id`) pairs, so SMT siblings
/// count once. `None` when the text carries no core ids (some virtual machines, other architectures).
pub fn physical_cores(cpuinfo: &str) -> Option<u32> {
    let mut cores = std::collections::BTreeSet::new();
    for block in cpuinfo.split("\n\n") {
        let field = |key: &str| block.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.split(':').nth(1)).map(|v| v.trim().to_string()));
        if let Some(core) = field("core id") {
            cores.insert((field("physical id").unwrap_or_default(), core));
        }
    }
    if cores.is_empty() { None } else { Some(cores.len() as u32) }
}

// ---------- Windows: board and BIOS facts from the registry ----------
// HKLM\HARDWARE\DESCRIPTION\System\BIOS holds what the firmware reported to Windows (SMBIOS). A registry read: no hardware access.
// Used only when the BIOS reader gives no board of its own.

#[cfg(windows)]
fn reg_sz(subkey: &str, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let (sub, nm) = (wide(subkey), wide(name));
    let mut size: u32 = 0;
    // SAFETY: valid NUL-terminated wide strings; the first call only asks for the size.
    let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, sub.as_ptr(), nm.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) };
    if rc != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u16; size as usize / 2 + 2];
    let mut size2 = (buf.len() * 2) as u32;
    // SAFETY: buf is large enough for `size2` bytes.
    let rc = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, sub.as_ptr(), nm.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut size2) };
    if rc != 0 {
        return None;
    }
    let len = (size2 as usize / 2).saturating_sub(1).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let s = s.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// `MM/DD/YYYY` (how SMBIOS dates show up in the registry) to `YYYY-MM-DD`; anything else is kept as is.
pub fn iso_bios_date(raw: &str) -> String {
    let p: Vec<&str> = raw.trim().split('/').collect();
    if let [m, d, y] = p.as_slice() {
        if let (Ok(m), Ok(d), Ok(y)) = (m.parse::<u32>(), d.parse::<u32>(), y.parse::<u32>()) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) && y > 1980 {
                return format!("{y:04}-{m:02}-{d:02}");
            }
        }
    }
    raw.trim().to_string()
}

#[cfg(windows)]
pub fn board_from_registry() -> Option<BoardInfo> {
    const K: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
    let vendor = reg_sz(K, "BaseBoardManufacturer")?;
    let model = reg_sz(K, "BaseBoardProduct")?;
    let bios_version = reg_sz(K, "BIOSVersion").unwrap_or_else(|| "unknown".into());
    let bios_date = reg_sz(K, "BIOSReleaseDate").map(|d| iso_bios_date(&d));
    Some(BoardInfo { vendor, model, bios_version, bios_date })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn probe_sets_read_caps_and_never_write_caps() {
        let mut c = Caps { co_write: true, pbo_write: true, shaper_write: true, fans_write: true, ..Caps::default() };
        apply_probe(&mut c, &json!({"co_read": true, "pbo_read": true, "shaper_read": true, "statuses": {}}));
        assert!(c.co_read && c.pbo_read && c.shaper_read);
        assert!(!c.co_write && !c.pbo_write && !c.shaper_write && !c.fans_write);
    }

    #[test]
    fn shaper_cap_needs_status_ok_when_the_status_is_known() {
        let mut c = Caps::default();
        // a bridge that wrongly says true while the SMU said UNKNOWN_CMD does not get the capability
        apply_probe(&mut c, &json!({"co_read": true, "pbo_read": true, "shaper_read": true, "statuses": {"GetAllCurveShaperMargins": "UNKNOWN_CMD"}}));
        assert!(!c.shaper_read);
        assert!(c.co_read);
        apply_probe(&mut c, &json!({"co_read": false, "pbo_read": true, "shaper_read": true, "statuses": {"GetAllCurveShaperMargins": "OK"}}));
        assert!(c.shaper_read && !c.co_read);
    }

    #[test]
    fn only_a_real_true_counts() {
        let mut c = Caps::default();
        apply_probe(&mut c, &json!({"co_read": "true", "pbo_read": 1, "shaper_read": null}));
        assert!(!c.co_read && !c.pbo_read && !c.shaper_read);
        apply_probe(&mut c, &json!({}));
        assert!(!c.co_read);
    }

    #[test]
    fn physical_cores_count_smt_siblings_once() {
        // 2 cores, 2 threads each, one package; processors are listed per thread
        let one = |n: u32, core: u32| format!("processor\t: {n}\nmodel name\t: X\nphysical id\t: 0\nsiblings\t: 4\ncore id\t\t: {core}\ncpu cores\t: 2\n");
        let text = [one(0, 0), one(1, 1), one(2, 0), one(3, 1)].join("\n");
        assert_eq!(physical_cores(&text), Some(2));
        // two packages with the same core ids are different cores
        let two = |n: u32, pkg: u32| format!("processor\t: {n}\nphysical id\t: {pkg}\ncore id\t\t: 0\n");
        assert_eq!(physical_cores(&[two(0, 0), two(1, 1)].join("\n")), Some(2));
        // no topology, no number
        assert_eq!(physical_cores("processor\t: 0\nmodel name\t: X\n"), None);
        assert_eq!(physical_cores(""), None);
    }

    #[test]
    fn bios_dates() {
        assert_eq!(iso_bios_date("11/12/2025"), "2025-11-12");
        assert_eq!(iso_bios_date("1/2/2026"), "2026-01-02");
        assert_eq!(iso_bios_date("2025-11-12"), "2025-11-12");
        assert_eq!(iso_bios_date("13/40/2025"), "13/40/2025");
    }

    #[cfg(windows)]
    #[test]
    fn registry_board_read_does_not_panic() {
        // Read-only registry access. The value depends on the machine, so only the shape is checked.
        let b = board_from_registry();
        println!("registry board: {b:?}");
        if let Some(b) = b {
            assert!(!b.vendor.is_empty() && !b.model.is_empty());
        }
    }
}
