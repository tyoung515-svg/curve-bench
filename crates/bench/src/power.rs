//! Power facts for overnight soaks: keep the PC awake while a soak runs, and read the power plan's AC sleep timeout at the end.
//!
//! Behind a trait so the executor never talks to Windows directly (tests use `fakes::FakePower`):
//!
//! * [`Power::keep_awake`] returns an [`AwakeGuard`]. Dropping it lets go, so every way out of a run (finish, stop, abort, panic)
//!   releases the request. If benchd itself dies the OS drops the request with the process.
//! * Windows: `PowerCreateRequest` + `PowerSetRequest(PowerRequestSystemRequired)`. It works from a service (LocalSystem), unlike
//!   `SetThreadExecutionState`, which belongs to a thread. Only the SYSTEM request is made: the display may still turn off.
//! * [`Power::ac_sleep`] reads the active plan's "sleep after" on AC (`PowerReadACValueIndex`, 0 = never), and
//!   [`Power::user_idle_secs`] how long the console session has had no input (`WTSSessionInfo.LastInputTime`, which works from
//!   session 0, where `GetLastInputInfo` does not).
//! * Linux: not done (`NullPower`). TODO: a `systemd-inhibit --what=sleep` style inhibitor lock held for the run.
//!
//! The `low` core probe (contract "Core probe") also needs the plan's **maximum processor state** on AC power: [`Power::max_cpu_state`]
//! reads it, [`Power::set_max_cpu_state`] writes it (Windows: `PowerReadACValueIndex` / `PowerWriteACValueIndex` on the processor subgroup's
//! `PROCESSOR_THROTTLE_MAXIMUM`, then `PowerSetActiveScheme` so it takes effect). A write changes the user's power plan until it is put back,
//! so it only ever happens through [`CpuCap`]: it writes a crumb line with the original value BEFORE it changes anything, puts the value back
//! when it is dropped (every way out of a run, a panic included), and [`recover_cap`] puts it back at the next start when the process died
//! while the cap was on. Only the AC value is touched (this is a desktop tool); the DC value is never read or written.

use std::sync::Arc;

/// Held while a soak runs. Dropping it releases the request.
pub trait AwakeGuard: Send {}

/// The active power plan's sleep setting on AC power.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSleep {
    /// Friendly name of the plan ("Balanced"), when it could be read.
    pub plan: Option<String>,
    /// Seconds of idleness before the PC sleeps on AC power; 0 = never.
    pub ac_sleep_secs: u32,
}

/// The active power plan's "Maximum processor state" on AC power.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxCpuState {
    /// The plan (scheme) as a lower-case GUID text, `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, so it can be named in a crumb line and found again.
    pub plan: String,
    /// Percent (0..=100).
    pub ac_pct: u32,
}

pub trait Power: Send + Sync {
    /// Ask the OS not to put the PC to sleep (the display may still turn off). `Err` says why it could not.
    fn keep_awake(&self, reason: &str) -> Result<Box<dyn AwakeGuard>, String>;
    /// The active plan's AC sleep timeout. `None` when it cannot be read.
    fn ac_sleep(&self) -> Option<PlanSleep>;
    /// Seconds since the last keyboard or mouse input on the console session. `None` when not known.
    fn user_idle_secs(&self) -> Option<u64>;
    /// The AC "maximum processor state" of plan `plan` (a GUID text from [`MaxCpuState`]), or of the active plan when `plan` is `None`.
    /// `Err` says why it cannot be read (no power control, Linux).
    fn max_cpu_state(&self, _plan: Option<&str>) -> Result<MaxCpuState, String> {
        Err("reading the power plan's maximum processor state is not available here".into())
    }
    /// Set the AC "maximum processor state" of plan `plan` (a GUID text from [`MaxCpuState`]). It takes effect at once when `plan` is the
    /// active plan; a plan that is not active is only edited (it never makes another plan the active one). Callers go through [`CpuCap`],
    /// never call this directly: it changes the user's power plan.
    fn set_max_cpu_state(&self, _plan: &str, _ac_pct: u32) -> Result<(), String> {
        Err("setting the power plan's maximum processor state is not available here".into())
    }
}

/// No power control (Linux for now, and the default of a runner nobody gave one): `keep_awake` says so.
pub struct NullPower;

impl Power for NullPower {
    fn keep_awake(&self, _reason: &str) -> Result<Box<dyn AwakeGuard>, String> {
        if cfg!(windows) {
            Err("no power control was given to the runner".into())
        } else {
            Err("keep-awake is not implemented on this OS yet (TODO: an inhibitor lock)".into())
        }
    }
    fn ac_sleep(&self) -> Option<PlanSleep> {
        None
    }
    fn user_idle_secs(&self) -> Option<u64> {
        None
    }
}

/// The power control of this machine: Windows APIs on Windows, `NullPower` elsewhere.
pub fn system_power() -> Arc<dyn Power> {
    #[cfg(windows)]
    {
        Arc::new(win::WindowsPower)
    }
    #[cfg(not(windows))]
    {
        Arc::new(NullPower)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// GUID text (pure: the Windows code and the tests share it)

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, lower case, no braces.
pub fn guid_text(g: u128) -> String {
    let h = format!("{g:032x}");
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// A GUID from its text, braces and upper case allowed. `None` for anything else.
pub fn parse_guid(s: &str) -> Option<u128> {
    let t = s.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() != 5 || [8, 4, 4, 4, 12].iter().zip(&parts).any(|(n, p)| p.len() != *n) {
        return None;
    }
    if !t.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(&parts.concat(), 16).ok()
}

// ---------------------------------------------------------------------------------------------------------------------
// The maximum-processor-state cap (the `low` core probe)

/// What happened when a cap was put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapRestore {
    /// The original value is back.
    Restored,
    /// Nothing had been changed (the plan was already at or under the cap), or it was already put back.
    Unchanged,
    /// The plan's value was no longer ours (somebody changed it while the cap was on): left as it is now.
    Left { now_pct: u32 },
}

/// Where a crumb line goes: it must be on disk (flushed) when this returns `Ok`. A cap is only ever applied after its line was written.
pub type CapNote<'a> = &'a mut dyn FnMut(&str) -> Result<(), String>;

/// The plan's maximum processor state, lowered for the length of a run.
///
/// Lifecycle: [`CpuCap::apply`] reads the plan's value, writes the crumb line `POWERCAP set plan=<guid> original_ac=<n> applied_ac=<n>`, only then
/// changes it, and reads it back. [`CpuCap::restore`] puts the original back (and writes `POWERCAP restored ...`). Dropping the guard restores
/// too, so a panic, an early return and every abort leave the plan as it was. A process that dies with the cap on is handled at the next
/// start by [`recover_cap`], from the crumb line.
pub struct CpuCap {
    power: Arc<dyn Power>,
    plan: String,
    original: u32,
    applied: Option<u32>,
    done: bool,
}

impl CpuCap {
    /// Cap the active plan's AC maximum processor state at `pct` (1..=99). A plan that is already at or under `pct` is left alone.
    pub fn apply(power: &Arc<dyn Power>, pct: u32, note: CapNote<'_>) -> Result<CpuCap, String> {
        if pct == 0 || pct >= 100 {
            return Err(format!("a processor state cap of {pct} % is not a cap (use 1 to 99)"));
        }
        let cur = power.max_cpu_state(None)?;
        if cur.ac_pct <= pct {
            note(&format!("POWERCAP none plan={} ac={} requested={pct} (already at or under it, nothing changed)", cur.plan, cur.ac_pct))?;
            return Ok(CpuCap { power: power.clone(), plan: cur.plan, original: cur.ac_pct, applied: None, done: true });
        }
        // the crumb first: if the process dies after the next line, the next start finds this one and puts the value back
        note(&format!("POWERCAP set plan={} original_ac={} applied_ac={pct}", cur.plan, cur.ac_pct))?;
        let mut cap = CpuCap { power: power.clone(), plan: cur.plan.clone(), original: cur.ac_pct, applied: Some(pct), done: false };
        if let Err(e) = power.set_max_cpu_state(&cur.plan, pct) {
            let _ = cap.restore(note); // a write can half-happen
            return Err(format!("could not set the maximum processor state to {pct} %: {e}"));
        }
        match power.max_cpu_state(Some(&cur.plan)) {
            Ok(s) if s.ac_pct == pct => Ok(cap),
            Ok(s) => {
                let _ = cap.restore(note);
                Err(format!("the maximum processor state reads {} % after setting it to {pct} %", s.ac_pct))
            }
            Err(e) => {
                let _ = cap.restore(note);
                Err(format!("could not read the maximum processor state back after setting it: {e}"))
            }
        }
    }

    /// The percent the cores really ran under: the cap, or the plan's own value when that was already lower.
    pub fn effective_pct(&self) -> u32 {
        self.applied.unwrap_or(self.original)
    }

    /// The value the plan had before the cap.
    pub fn original_pct(&self) -> u32 {
        self.original
    }

    /// Put the original value back. Safe to call again (a second call does nothing). On `Err` the value is still capped and `Drop` tries once more.
    pub fn restore(&mut self, note: CapNote<'_>) -> Result<CapRestore, String> {
        if self.done {
            return Ok(CapRestore::Unchanged);
        }
        let Some(applied) = self.applied else {
            self.done = true;
            return Ok(CapRestore::Unchanged);
        };
        // somebody else changed the value while the cap was on (the user in the power options): theirs wins
        if let Ok(now) = self.power.max_cpu_state(Some(&self.plan)) {
            if now.ac_pct != applied {
                self.done = true;
                let _ = note(&format!("POWERCAP left plan={} now_ac={} (changed by someone else while the cap was on; not touched)", self.plan, now.ac_pct));
                return Ok(CapRestore::Left { now_pct: now.ac_pct });
            }
        }
        match self.power.set_max_cpu_state(&self.plan, self.original) {
            Ok(()) => {
                self.done = true;
                let _ = note(&format!("POWERCAP restored plan={} ac={}", self.plan, self.original));
                Ok(CapRestore::Restored)
            }
            Err(e) => {
                let _ = note(&format!("POWERCAP restore_failed plan={} original_ac={} error={e}", self.plan, self.original));
                Err(format!("could not put the maximum processor state back to {} %: {e}", self.original))
            }
        }
    }
}

impl Drop for CpuCap {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.restore(&mut |_| Ok(()));
        }
    }
}

/// A cap a crumb log says was set and never put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCap {
    pub plan: String,
    pub original: u32,
    pub applied: u32,
}

fn cap_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    Some(rest.split_whitespace().next().unwrap_or(""))
}

/// The cap a crumb log leaves on: the last `POWERCAP set` line with no `restored` / `left` / `recovered` / `recovery_left` line after it
/// (a `restore_failed` line does not count as putting it back). `None` when nothing is pending.
pub fn pending_cap_in_log(text: &str) -> Option<PendingCap> {
    let mut pending: Option<PendingCap> = None;
    for line in text.lines() {
        let Some(at) = line.find("POWERCAP ") else { continue };
        let rest = &line[at + "POWERCAP ".len()..];
        let word = rest.split_whitespace().next().unwrap_or("");
        match word {
            "set" => {
                let plan = cap_field(line, "plan");
                let original = cap_field(line, "original_ac").and_then(|v| v.parse().ok());
                let applied = cap_field(line, "applied_ac").and_then(|v| v.parse().ok());
                pending = match (plan, original, applied) {
                    (Some(p), Some(o), Some(a)) => Some(PendingCap { plan: p.to_string(), original: o, applied: a }),
                    _ => pending,
                };
            }
            "restored" | "left" | "recovered" | "recovery_left" | "none" => pending = None,
            _ => {}
        }
    }
    pending
}

/// Crash recovery: put back a cap a dead process left on. Only when the plan's value is still the one the cap set (somebody who changed it
/// since has the last word). Returns what it did and the crumb line to append to the log.
pub fn recover_cap(power: &dyn Power, pending: &PendingCap) -> (Result<CapRestore, String>, String) {
    match power.max_cpu_state(Some(&pending.plan)) {
        Ok(now) if now.ac_pct != pending.applied => (
            Ok(CapRestore::Left { now_pct: now.ac_pct }),
            format!("POWERCAP recovery_left plan={} now_ac={} (not the cap's value any more; not touched)", pending.plan, now.ac_pct),
        ),
        Ok(_) | Err(_) => match power.set_max_cpu_state(&pending.plan, pending.original) {
            Ok(()) => (Ok(CapRestore::Restored), format!("POWERCAP recovered plan={} ac={} (put back at the next start)", pending.plan, pending.original)),
            Err(e) => (Err(format!("could not put the maximum processor state back to {} %: {e}", pending.original)), format!("POWERCAP recovery_failed plan={} original_ac={} error={e}", pending.plan, pending.original)),
        },
    }
}

#[cfg(windows)]
pub use win::WindowsPower;

#[cfg(windows)]
mod win {
    use super::{guid_text, parse_guid, AwakeGuard, MaxCpuState, PlanSleep, Power};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Power::{
        PowerClearRequest, PowerCreateRequest, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadFriendlyName, PowerRequestSystemRequired,
        PowerSetActiveScheme, PowerSetRequest, PowerWriteACValueIndex,
    };
    use windows_sys::Win32::System::RemoteDesktop::{WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSINFOW, WTSSessionInfo};
    use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};

    /// GUID_SLEEP_SUBGROUP and GUID_STANDBY_TIMEOUT ("Sleep after").
    const SLEEP_SUBGROUP: GUID = GUID::from_u128(0x238C9FA8_0AAD_41ED_83F4_97BE242C8F20);
    const STANDBY_TIMEOUT: GUID = GUID::from_u128(0x29F6C1DB_86DA_48C5_9FDB_F2B67B1F44DA);
    /// GUID_PROCESSOR_SETTINGS_SUBGROUP and PROCESSOR_THROTTLE_MAXIMUM ("Maximum processor state").
    const PROCESSOR_SUBGROUP: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
    const THROTTLE_MAXIMUM: GUID = GUID::from_u128(0xbc5038f7_23e0_4960_96da_33abaf5935ec);

    fn guid_to_u128(g: &GUID) -> u128 {
        (g.data1 as u128) << 96 | (g.data2 as u128) << 80 | (g.data3 as u128) << 64 | u64::from_be_bytes(g.data4) as u128
    }

    /// The active scheme's GUID.
    unsafe fn active_scheme() -> Option<GUID> {
        let mut p: *mut GUID = null_mut();
        if PowerGetActiveScheme(null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let scheme = *p;
        LocalFree(p as *mut c_void);
        Some(scheme)
    }

    pub struct WindowsPower;

    struct Request(HANDLE);
    // A power request handle is not tied to a thread.
    unsafe impl Send for Request {}
    impl AwakeGuard for Request {}
    impl Drop for Request {
        fn drop(&mut self) {
            unsafe {
                PowerClearRequest(self.0, PowerRequestSystemRequired);
                CloseHandle(self.0);
            }
        }
    }

    impl Power for WindowsPower {
        fn keep_awake(&self, reason: &str) -> Result<Box<dyn AwakeGuard>, String> {
            let mut text: Vec<u16> = reason.encode_utf16().chain(std::iter::once(0)).collect();
            let ctx = REASON_CONTEXT { Version: 0, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: text.as_mut_ptr() } };
            unsafe {
                let h = PowerCreateRequest(&ctx);
                if h.is_null() || h == INVALID_HANDLE_VALUE {
                    return Err(format!("PowerCreateRequest failed (error {})", GetLastError()));
                }
                if PowerSetRequest(h, PowerRequestSystemRequired) == 0 {
                    let e = GetLastError();
                    CloseHandle(h);
                    return Err(format!("PowerSetRequest failed (error {e})"));
                }
                Ok(Box::new(Request(h)))
            }
        }

        fn ac_sleep(&self) -> Option<PlanSleep> {
            unsafe {
                let mut p: *mut GUID = null_mut();
                if PowerGetActiveScheme(null_mut(), &mut p) != 0 || p.is_null() {
                    return None;
                }
                let scheme = *p;
                LocalFree(p as *mut c_void);
                let mut secs: u32 = 0;
                if PowerReadACValueIndex(null_mut(), &scheme, &SLEEP_SUBGROUP, &STANDBY_TIMEOUT, &mut secs) != 0 {
                    return None;
                }
                Some(PlanSleep { plan: friendly_name(&scheme), ac_sleep_secs: secs })
            }
        }

        fn max_cpu_state(&self, plan: Option<&str>) -> Result<MaxCpuState, String> {
            unsafe {
                let scheme = match plan {
                    Some(t) => GUID::from_u128(parse_guid(t).ok_or_else(|| format!("{t} is not a power plan GUID"))?),
                    None => active_scheme().ok_or("the active power plan could not be read")?,
                };
                let mut pct: u32 = 0;
                let rc = PowerReadACValueIndex(null_mut(), &scheme, &PROCESSOR_SUBGROUP, &THROTTLE_MAXIMUM, &mut pct);
                if rc != 0 {
                    return Err(format!("PowerReadACValueIndex failed (error {rc})"));
                }
                Ok(MaxCpuState { plan: guid_text(guid_to_u128(&scheme)), ac_pct: pct })
            }
        }

        fn set_max_cpu_state(&self, plan: &str, ac_pct: u32) -> Result<(), String> {
            if ac_pct > 100 {
                return Err(format!("{ac_pct} % is not a processor state"));
            }
            unsafe {
                let wanted = parse_guid(plan).ok_or_else(|| format!("{plan} is not a power plan GUID"))?;
                let scheme = GUID::from_u128(wanted);
                let rc = PowerWriteACValueIndex(null_mut(), &scheme, &PROCESSOR_SUBGROUP, &THROTTLE_MAXIMUM, ac_pct);
                if rc != 0 {
                    return Err(format!("PowerWriteACValueIndex failed (error {rc})"));
                }
                // a value written to the plan in use only counts once the plan is activated again; a plan that is not in use is just edited
                if active_scheme().map(|a| guid_to_u128(&a)) == Some(wanted) {
                    let rc = PowerSetActiveScheme(null_mut(), &scheme);
                    if rc != 0 {
                        return Err(format!("PowerSetActiveScheme failed (error {rc})"));
                    }
                }
                Ok(())
            }
        }

        fn user_idle_secs(&self) -> Option<u64> {
            unsafe {
                let session = WTSGetActiveConsoleSessionId();
                if session == 0xFFFF_FFFF {
                    return None;
                }
                let mut buf: *mut u16 = null_mut();
                let mut len: u32 = 0;
                if WTSQuerySessionInformationW(null_mut(), session, WTSSessionInfo, &mut buf, &mut len) == 0 || buf.is_null() {
                    return None;
                }
                let idle = if (len as usize) >= std::mem::size_of::<WTSINFOW>() {
                    let info = std::ptr::read_unaligned(buf as *const WTSINFOW);
                    // FILETIME ticks (100 ns). A session that never had input reports 0.
                    (info.LastInputTime > 0 && info.CurrentTime >= info.LastInputTime).then(|| ((info.CurrentTime - info.LastInputTime) / 10_000_000) as u64)
                } else {
                    None
                };
                WTSFreeMemory(buf as *mut c_void);
                idle
            }
        }
    }

    unsafe fn friendly_name(scheme: &GUID) -> Option<String> {
        let mut size: u32 = 0;
        // first call: how many bytes
        PowerReadFriendlyName(null_mut(), scheme, null(), null(), null_mut(), &mut size);
        if size < 2 || size > 4096 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if PowerReadFriendlyName(null_mut(), scheme, null(), null(), buf.as_mut_ptr(), &mut size) != 0 {
            return None;
        }
        let wide: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        let name = String::from_utf16_lossy(&wide);
        (!name.trim().is_empty()).then_some(name)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Harmless: a power request in this test process for a few milliseconds, and read-only questions about the power plan.
        /// Nothing is elevated and nothing outside this process changes.
        #[test]
        fn the_real_calls_work_and_let_go() {
            let p = WindowsPower;
            match p.keep_awake("Curve Bench unit test (released at once)") {
                Ok(guard) => drop(guard),
                Err(e) => eprintln!("keep_awake not available in this environment: {e}"),
            }
            match p.ac_sleep() {
                Some(s) => {
                    assert!(s.ac_sleep_secs < 7 * 24 * 3600, "{s:?}");
                    if let Some(n) = &s.plan {
                        assert!(!n.trim().is_empty());
                    }
                }
                None => eprintln!("power plan not readable in this environment"),
            }
            if let Some(i) = p.user_idle_secs() {
                assert!(i < 3650 * 24 * 3600);
            }
            // READ ONLY: the power plan is never written by a test (the write path is exercised through a fake)
            match p.max_cpu_state(None) {
                Ok(s) => {
                    assert!(s.ac_pct <= 100, "{s:?}");
                    assert_eq!(super::super::parse_guid(&s.plan).map(super::super::guid_text), Some(s.plan.clone()));
                    assert_eq!(p.max_cpu_state(Some(&s.plan)).unwrap(), s, "reading the plan by its GUID gives the same answer as the active-plan read");
                }
                Err(e) => eprintln!("maximum processor state not readable in this environment: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;
    use crate::fakes::{FakePower, FAKE_PLAN};
    use std::cell::RefCell;

    fn fake(pct: u32) -> (Arc<FakePower>, Arc<dyn Power>) {
        let f = Arc::new(FakePower::new());
        f.set_cpu_pct(pct);
        let p: Arc<dyn Power> = f.clone();
        (f, p)
    }

    #[test]
    fn guid_text_round_trips_and_rejects_rubbish() {
        let g = 0xbc5038f7_23e0_4960_96da_33abaf5935ecu128;
        assert_eq!(guid_text(g), "bc5038f7-23e0-4960-96da-33abaf5935ec");
        assert_eq!(parse_guid("bc5038f7-23e0-4960-96da-33abaf5935ec"), Some(g));
        assert_eq!(parse_guid("{BC5038F7-23E0-4960-96DA-33ABAF5935EC}"), Some(g));
        assert_eq!(guid_text(0), "00000000-0000-0000-0000-000000000000");
        for bad in ["", "x", "bc5038f7-23e0-4960-96da-33abaf5935e", "bc5038f7-23e0-4960-96da-33abaf5935ecc", "gc5038f7-23e0-4960-96da-33abaf5935ec", "bc5038f723e0496096da33abaf5935ec"] {
            assert_eq!(parse_guid(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_cap_writes_its_crumb_before_it_changes_anything_and_the_original_comes_back() {
        let (f, p) = fake(100);
        let lines = RefCell::new(Vec::<String>::new());
        let mut note = |l: &str| -> Result<(), String> {
            // at the moment the line is written the plan must still hold the original value
            if l.starts_with("POWERCAP set") {
                assert_eq!(f.cpu_pct(), Some(100), "the crumb comes first");
            }
            lines.borrow_mut().push(l.to_string());
            Ok(())
        };
        let mut cap = CpuCap::apply(&p, 50, &mut note).unwrap();
        assert_eq!(f.cpu_pct(), Some(50));
        assert_eq!((cap.original_pct(), cap.effective_pct()), (100, 50));
        assert_eq!(cap.restore(&mut note).unwrap(), CapRestore::Restored);
        assert_eq!(f.cpu_pct(), Some(100));
        assert_eq!(cap.restore(&mut note).unwrap(), CapRestore::Unchanged, "a second restore does nothing");
        let l = lines.borrow().clone();
        assert_eq!(l, vec![format!("POWERCAP set plan={FAKE_PLAN} original_ac=100 applied_ac=50"), format!("POWERCAP restored plan={FAKE_PLAN} ac=100")]);
        assert_eq!(f.cap_writes(), vec![format!("cap set {FAKE_PLAN} 50"), format!("cap set {FAKE_PLAN} 100")]);
        drop(cap);
        assert_eq!(f.cap_writes().len(), 2, "a guard that already restored does not write again");
    }

    #[test]
    fn dropping_the_guard_restores_even_without_an_explicit_restore() {
        let (f, p) = fake(100);
        {
            let _cap = CpuCap::apply(&p, 50, &mut |_| Ok(())).unwrap();
            assert_eq!(f.cpu_pct(), Some(50));
        }
        assert_eq!(f.cpu_pct(), Some(100));
        // and through a panic: unwinding drops the guard
        let (f, p) = fake(100);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cap = CpuCap::apply(&p, 40, &mut |_| Ok(())).unwrap();
            assert_eq!(f.cpu_pct(), Some(40));
            panic!("the run blew up");
        }));
        assert!(r.is_err());
        assert_eq!(f.cpu_pct(), Some(100), "the panic path puts it back");
    }

    #[test]
    fn nothing_is_changed_when_the_crumb_cannot_be_written() {
        let (f, p) = fake(100);
        let r = CpuCap::apply(&p, 50, &mut |_| Err("disk full".to_string()));
        assert!(r.is_err());
        assert_eq!(f.cpu_pct(), Some(100));
        assert!(f.cap_writes().is_empty(), "no write without a crumb line on disk first");
    }

    #[test]
    fn a_plan_already_at_or_under_the_cap_is_left_alone() {
        let (f, p) = fake(40);
        let lines = RefCell::new(Vec::<String>::new());
        let mut note = |l: &str| -> Result<(), String> {
            lines.borrow_mut().push(l.to_string());
            Ok(())
        };
        let mut cap = CpuCap::apply(&p, 50, &mut note).unwrap();
        assert_eq!((cap.original_pct(), cap.effective_pct()), (40, 40), "the cores ran under what the plan already said");
        assert!(f.cap_writes().is_empty());
        assert_eq!(cap.restore(&mut note).unwrap(), CapRestore::Unchanged);
        assert!(lines.borrow()[0].starts_with("POWERCAP none "));
        assert_eq!(pending_cap_in_log(&lines.borrow().join("\n")), None);
    }

    #[test]
    fn a_value_somebody_else_changed_is_not_overwritten() {
        let (f, p) = fake(100);
        let mut cap = CpuCap::apply(&p, 50, &mut |_| Ok(())).unwrap();
        f.set_cpu_pct(70); // the user opens the power options while the probe runs
        assert_eq!(cap.restore(&mut |_| Ok(())).unwrap(), CapRestore::Left { now_pct: 70 });
        assert_eq!(f.cpu_pct(), Some(70), "theirs wins");
        drop(cap);
        assert_eq!(f.cpu_pct(), Some(70));
    }

    #[test]
    fn a_failed_write_puts_the_original_back_and_says_so() {
        let (f, p) = fake(100);
        f.fail_cpu_writes("access denied");
        let e = CpuCap::apply(&p, 50, &mut |_| Ok(())).err().unwrap();
        assert!(e.contains("access denied") && e.contains("50 %"), "{e}");
        assert_eq!(f.cpu_pct(), Some(100));
    }

    #[test]
    fn a_restore_that_cannot_write_leaves_a_failure_line_and_stays_pending() {
        let (f, p) = fake(100);
        let lines = RefCell::new(Vec::<String>::new());
        let mut note = |l: &str| -> Result<(), String> {
            lines.borrow_mut().push(l.to_string());
            Ok(())
        };
        f.fail_cpu_writes_after(1); // the cap goes on, nothing after that is accepted
        let mut cap = CpuCap::apply(&p, 50, &mut note).unwrap();
        assert!(cap.restore(&mut note).is_err());
        assert_eq!(f.cpu_pct(), Some(50), "still capped: the crumb has to carry it to the next start");
        let log = lines.borrow().join("\n");
        assert!(log.contains("POWERCAP restore_failed"), "{log}");
        assert_eq!(pending_cap_in_log(&log), Some(PendingCap { plan: FAKE_PLAN.into(), original: 100, applied: 50 }), "a failed restore is still pending");
        // dropping tries once more (and fails again): no panic
        drop(cap);
    }

    #[test]
    fn the_crumb_log_says_what_is_pending() {
        let set = format!("14:41:02.100 POWERCAP set plan={FAKE_PLAN} original_ac=100 applied_ac=50");
        let text = format!("14:41:00.000 START test=probe profile=C10 cores=0,1 sensors=True\r\n{set}\r\n14:41:03.000 core=0 phase=load sec=1\r\n");
        assert_eq!(pending_cap_in_log(&text), Some(PendingCap { plan: FAKE_PLAN.into(), original: 100, applied: 50 }));
        for done in ["POWERCAP restored plan=x ac=100", "POWERCAP left plan=x now_ac=70", "POWERCAP recovered plan=x ac=100", "POWERCAP recovery_left plan=x now_ac=70"] {
            let t = format!("{text}14:50:00.000 {done}\r\n");
            assert_eq!(pending_cap_in_log(&t), None, "{done}");
        }
        assert!(pending_cap_in_log(&format!("{text}14:50:00.000 POWERCAP restore_failed plan=x original_ac=100 error=nope\r\n")).is_some());
        assert_eq!(pending_cap_in_log("14:41:00.000 START test=probe\r\n"), None);
        assert_eq!(pending_cap_in_log("14:41:02.100 POWERCAP set plan= original_ac=x applied_ac=50"), None, "a mangled line is not acted on");
    }

    #[test]
    fn recovery_puts_the_original_back_only_while_the_value_is_still_the_caps() {
        let pending = PendingCap { plan: FAKE_PLAN.into(), original: 100, applied: 50 };
        // the machine died with the cap on
        let (f, p) = fake(50);
        let (r, line) = recover_cap(&*p, &pending);
        assert_eq!(r.unwrap(), CapRestore::Restored);
        assert_eq!(f.cpu_pct(), Some(100));
        assert!(line.starts_with("POWERCAP recovered "), "{line}");
        // the user has set 80 since: not touched
        let (f, p) = fake(80);
        let (r, line) = recover_cap(&*p, &pending);
        assert_eq!(r.unwrap(), CapRestore::Left { now_pct: 80 });
        assert_eq!(f.cpu_pct(), Some(80));
        assert!(line.starts_with("POWERCAP recovery_left "));
        // the plan is not the active one any more: it is read and restored by its GUID, and the active plan is left alone
        let (f, p) = fake(100);
        let other = "11111111-2222-3333-4444-555555555555";
        f.add_other_plan(other, 50);
        let (r, _) = recover_cap(&*p, &PendingCap { plan: other.into(), original: 100, applied: 50 });
        assert_eq!(r.unwrap(), CapRestore::Restored);
        assert_eq!((f.plan_pct(other), f.cpu_pct()), (Some(100), Some(100)));
        // a failing write is reported, with a line
        let (f, p) = fake(50);
        f.fail_cpu_writes("busy");
        let (r, line) = recover_cap(&*p, &pending);
        assert!(r.is_err() && line.starts_with("POWERCAP recovery_failed "), "{line}");
        let again = format!("x POWERCAP set plan={FAKE_PLAN} original_ac=100 applied_ac=50\n{line}");
        assert_eq!(pending_cap_in_log(&again), Some(pending.clone()), "still pending after a failed recovery");
    }

    #[test]
    fn no_power_control_says_so() {
        assert!(NullPower.max_cpu_state(None).is_err());
        assert!(NullPower.set_max_cpu_state(FAKE_PLAN, 50).is_err());
        let f = Arc::new(FakePower::new());
        f.no_cpu_control();
        let p: Arc<dyn Power> = f;
        assert!(CpuCap::apply(&p, 50, &mut |_| Ok(())).is_err());
        assert!(CpuCap::apply(&p, 100, &mut |_| Ok(())).is_err(), "100 % is not a cap");
        assert!(CpuCap::apply(&p, 0, &mut |_| Ok(())).is_err());
    }
}
