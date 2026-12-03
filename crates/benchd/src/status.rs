//! The status lamps (docs/CONTRACTS.md, "Status components"): what benchd knows about each connection, as `StatusComponent`s.
//!
//! [`compute`] is pure (inputs in, components out) and carries every rule of the contract table, so the rules are unit tested
//! without a bridge or a clock. [`StatusBoard`] remembers the last answer, says whether anything changed, and stamps `since`.
//! The daemon gathers the inputs (`Daemon::gather_status`) and pushes changes to `status.subscribe` clients.
//!
//! `helper` (the app's own connection to benchd) is not here: only the app can know it.
//!
//! Nothing in this module acts on anything: it reads what the other modules already know. There is no "fix" or "restart" path.

use crate::backends::*;
use cb_types::{status_id, BridgeStatusReport, Caps, ComponentState, StatusComponent};
use std::sync::Mutex;
use std::time::Duration;

/// A bridge that came back from a death counts as `restarted` (a warning) for this long: the supervisor's own "healthy again" interval.
pub const RESTARTED_WARN_FOR: Duration = Duration::from_secs(600);

/// Why the bridge's `status` answer is missing.
#[derive(Debug, Clone, PartialEq)]
pub enum ReportGap {
    /// The bridge is not up (down, starting or restarting): nothing was asked.
    BridgeNotUp,
    /// The bridge answered `refused`: it predates the `status` command.
    TooOld,
    /// The answer did not have the contract shape.
    Unreadable(String),
}

pub struct StatusInputs {
    pub bridge: BridgeHealth,
    pub report: Result<BridgeStatusReport, ReportGap>,
    /// The probed capabilities (cached `system.info`); `None` = not probed yet.
    pub caps: Option<Caps>,
    pub smu_version: Option<String>,
    pub events: EventsHealth,
    pub bios: BiosHealth,
}

const L_BRIDGE: &str = "Sensor bridge";
const L_DRIVER: &str = "PawnIO driver";
const L_HWINFO: &str = "HWiNFO shared memory";
const L_EVENTS: &str = "Event log watch";
const L_BIOS: &str = "BIOS settings (NVRAM)";
const L_SMU: &str = "SMU access";

fn comp(id: &str, label: &str, state: ComponentState, detail: impl Into<String>, optional: bool) -> StatusComponent {
    StatusComponent { id: id.into(), label: label.into(), state, detail: detail.into(), since: None, optional }
}

/// `08:00` from `2026-12-01T08:00:02+07:00` (the time of day as the timestamp itself writes it).
pub fn clock_of(ts: &str) -> String {
    ts.get(11..16).filter(|t| t.as_bytes().get(2) == Some(&b':')).unwrap_or(ts).to_string()
}

/// "over a minute", "over 15 minutes", "over 3 hours": coarse on purpose, so the detail text does not change every second.
pub fn ago_bucket(secs: u64) -> String {
    match secs {
        0..=59 => "over 30 seconds".into(),
        60..=299 => "over a minute".into(),
        300..=899 => "over 5 minutes".into(),
        900..=1799 => "over 15 minutes".into(),
        1800..=3599 => "over 30 minutes".into(),
        3600..=7199 => "over an hour".into(),
        s => format!("over {} hours", s / 3600),
    }
}

fn with_detail(base: &str, detail: &Option<String>) -> String {
    match detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => format!("{base} ({d})"),
        None => base.to_string(),
    }
}

fn no_bridge(i: &StatusInputs) -> bool {
    i.bridge.status == BridgeStatus::NotApplicable
}

fn unknown_text(gap: &ReportGap) -> String {
    match gap {
        ReportGap::BridgeNotUp => "Unknown while the bridge is not answering.".into(),
        ReportGap::TooOld => "Unknown: this bridge is too old to report it.".into(),
        ReportGap::Unreadable(why) => format!("Unknown: the bridge's status answer was not readable ({why})."),
    }
}

/// The bridge said it is benchd's in-process Linux bridge (its `status` names the ryzen_smu driver). Lamp texts follow the
/// report, not the OS benchd was built for, so the Windows wording and its tests stay as they are.
fn linux_bridge(i: &StatusInputs) -> bool {
    matches!(&i.report, Ok(r) if r.driver.as_deref() == Some("ryzen_smu"))
}

fn bridge(i: &StatusInputs) -> StatusComponent {
    let b = &i.bridge;
    let name = if linux_bridge(i) {
        "The Linux sensor bridge (inside benchd)"
    } else if matches!(&i.report, Ok(r) if matches!(r.driver.as_deref(), Some("pawnio-native" | "pawnio-intel"))) {
        "The native Windows bridge (inside benchd)"
    } else {
        "cb-bridge"
    };
    if no_bridge(i) {
        return comp(status_id::BRIDGE, L_BRIDGE, ComponentState::Off, "No hardware bridge on this OS (it is Windows only).", true);
    }
    if b.gave_up {
        let why = with_detail("cb-bridge failed again after its one restart", &b.last_failure);
        return comp(status_id::BRIDGE, L_BRIDGE, ComponentState::Fail, format!("{why}. Sensor and tune reads are unavailable until benchd restarts."), false);
    }
    if b.status == BridgeStatus::Up {
        let at = b.restarted_at.as_deref().map(clock_of);
        return match (b.restarted_ago, at) {
            (Some(ago), Some(at)) if ago < RESTARTED_WARN_FOR => {
                comp(status_id::BRIDGE, L_BRIDGE, ComponentState::Warn, format!("cb-bridge exited and was restarted at {at}. Sensor and tune reads continue."), false)
            }
            (Some(_), Some(at)) => comp(status_id::BRIDGE, L_BRIDGE, ComponentState::Ok, format!("{name} is running (it was restarted at {at})."), false),
            _ => comp(status_id::BRIDGE, L_BRIDGE, ComponentState::Ok, format!("{name} is running."), false),
        };
    }
    let what = if b.ever_started { "cb-bridge is restarting." } else { "cb-bridge is starting." };
    comp(status_id::BRIDGE, L_BRIDGE, ComponentState::Warn, what, false)
}

fn driver(i: &StatusInputs) -> StatusComponent {
    if no_bridge(i) {
        return comp(status_id::DRIVER, L_DRIVER, ComponentState::Off, "The PawnIO driver is Windows only.", true);
    }
    let r = match &i.report {
        Ok(r) => r,
        Err(gap) => return comp(status_id::DRIVER, L_DRIVER, ComponentState::Off, unknown_text(gap), false),
    };
    // The report names its driver: PawnIO (cb-bridge, Windows; also when an older bridge omits the field) or ryzen_smu (Linux).
    let (label, name) = match r.driver.as_deref() {
        Some("ryzen_smu") => ("SMU driver (ryzen_smu)", "The ryzen_smu kernel module"),
        _ => (L_DRIVER, "PawnIO driver"),
    };
    match r.pawnio.as_str() {
        "ok" => comp(status_id::DRIVER, label, ComponentState::Ok, format!("{name} is loaded."), false),
        "missing" => comp(
            status_id::DRIVER,
            label,
            ComponentState::Fail,
            with_detail(&format!("{name} is not installed. SMU reads (Curve Optimizer, PBO limits) need it."), &r.pawnio_detail),
            false,
        ),
        "error" => comp(
            status_id::DRIVER,
            label,
            ComponentState::Fail,
            with_detail(&format!("{name} could not be used. SMU reads (Curve Optimizer, PBO limits) need it."), &r.pawnio_detail),
            false,
        ),
        other => comp(status_id::DRIVER, label, ComponentState::Off, format!("Unknown: the bridge reported the SMU driver state {other:?}."), false),
    }
}

/// HWiNFO is optional: `off` (grey) whenever it is simply not sharing. It is `warn` only when sharing STOPPED (it was live in this
/// bridge's lifetime, or its mapping is there but dead): that is the free version's 12 hour stop, and someone may want to act.
fn hwinfo(i: &StatusInputs) -> StatusComponent {
    const OFF_TEXT: &str = "Not sharing: memory timings and DIMM rails need HWiNFO with shared memory.";
    if no_bridge(i) {
        return comp(status_id::HWINFO, L_HWINFO, ComponentState::Off, "HWiNFO is Windows only.", true);
    }
    let h = match &i.report {
        Ok(r) => &r.hwinfo,
        Err(gap) => return comp(status_id::HWINFO, L_HWINFO, ComponentState::Off, unknown_text(gap), true),
    };
    match h.state.as_str() {
        "ok" => comp(status_id::HWINFO, L_HWINFO, ComponentState::Ok, "Sharing live data: memory timings and DIMM rails, and per-core VID where the helper cannot read it from the CPU.", true),
        // benchd's Linux bridge: HWiNFO does not exist there.
        "n/a" => comp(status_id::HWINFO, L_HWINFO, ComponentState::Off, "HWiNFO is Windows only.", true),
        "stale" => {
            let when = h.poll_age_s.map(ago_bucket).map_or(String::new(), |a| format!(" for {a}"));
            comp(
                status_id::HWINFO,
                L_HWINFO,
                ComponentState::Warn,
                format!("HWiNFO's shared memory has not updated{when}. The free version of HWiNFO stops sharing after 12 hours, or HWiNFO stopped polling."),
                true,
            )
        }
        "off" if h.running == Some(true) && h.was_ok => comp(
            status_id::HWINFO,
            L_HWINFO,
            ComponentState::Warn,
            "HWiNFO is running but stopped sharing. The free version stops after 12 hours; Shared Memory Support has to be switched on again.",
            true,
        ),
        "off" if h.running == Some(true) => comp(status_id::HWINFO, L_HWINFO, ComponentState::Off, format!("{OFF_TEXT} HWiNFO is running with Shared Memory Support off."), true),
        "off" => comp(status_id::HWINFO, L_HWINFO, ComponentState::Off, OFF_TEXT, true),
        other => comp(status_id::HWINFO, L_HWINFO, ComponentState::Off, format!("Unknown: the bridge reported the HWiNFO state {other:?}."), true),
    }
}

fn events(i: &StatusInputs) -> StatusComponent {
    match &i.events {
        EventsHealth::Unsupported(why) => {
            let why = why.trim().trim_end_matches('.');
            let mut chars = why.chars();
            let text = match chars.next() {
                Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
                None => "No live event watch on this OS.".to_string(),
            };
            comp(status_id::EVENTS, L_EVENTS, ComponentState::Off, text, true)
        }
        EventsHealth::Stopped(why) => comp(
            status_id::EVENTS,
            L_EVENTS,
            ComponentState::Fail,
            format!("The event log watch did not start: {}. New events will not appear until benchd restarts.", why.trim().trim_end_matches('.')),
            false,
        ),
        EventsHealth::Watching { error: None } if linux_bridge(i) => comp(
            status_id::EVENTS,
            L_EVENTS,
            ComponentState::Ok,
            "Watching the kernel journal for machine checks, GPU driver (Xid) errors and unclean shutdowns.",
            false,
        ),
        EventsHealth::Watching { error: None } => comp(status_id::EVENTS, L_EVENTS, ComponentState::Ok, "Watching the Windows event log for WHEA and Kernel-Power events.", false),
        EventsHealth::Watching { error: Some(e) } => comp(
            status_id::EVENTS,
            L_EVENTS,
            ComponentState::Warn,
            format!("Live event reads are failing ({}); retrying every 5 s.", e.trim().trim_end_matches('.')),
            false,
        ),
    }
}

fn bios(i: &StatusInputs) -> StatusComponent {
    let b = &i.bios;
    let ver = b.bios_version.as_deref().map(|v| format!("BIOS {v}")).unwrap_or_else(|| "this BIOS".into());
    match (&b.layout, b.nvram_readable) {
        (Some(l), Some(true)) => comp(status_id::BIOS, L_BIOS, ComponentState::Ok, format!("BIOS settings read OK (layout {l})."), false),
        (Some(l), Some(false)) => comp(
            status_id::BIOS,
            L_BIOS,
            ComponentState::Fail,
            match b.problem.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => format!("Cannot read the BIOS settings (NVRAM): {}.", p.trim_end_matches('.')),
                None => format!("Cannot read the BIOS settings (NVRAM), although layout {l} matches {ver}."),
            },
            false,
        ),
        (Some(l), None) => comp(status_id::BIOS, L_BIOS, ComponentState::Off, format!("Not read yet (layout {l})."), false),
        (None, Some(true)) => comp(
            status_id::BIOS,
            L_BIOS,
            ComponentState::Warn,
            format!("The BIOS settings can be read, but there is no layout for {ver} yet, so they cannot be decoded."),
            false,
        ),
        (None, Some(false)) => comp(
            status_id::BIOS,
            L_BIOS,
            ComponentState::Off,
            format!("BIOS settings are not available on this board: no layout for {ver} and the settings variable cannot be read."),
            false,
        ),
        (None, None) => comp(status_id::BIOS, L_BIOS, ComponentState::Off, "BIOS settings are not available: no layout for this board or BIOS.", false),
    }
}

fn join_and(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => (*a).to_string(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn smu(i: &StatusInputs) -> StatusComponent {
    if matches!(&i.report, Ok(r) if r.driver.as_deref() == Some("pawnio-intel")) {
        return comp(status_id::SMU, L_SMU, ComponentState::Off, "Intel CPU: there is no AMD SMU, so Curve Optimizer, PBO and Curve Shaper do not apply.", true);
    }
    if no_bridge(i) {
        return comp(status_id::SMU, L_SMU, ComponentState::Off, "SMU access is Windows only.", true);
    }
    if i.bridge.status != BridgeStatus::Up {
        return comp(status_id::SMU, L_SMU, ComponentState::Off, unknown_text(&ReportGap::BridgeNotUp), false);
    }
    let Some(c) = &i.caps else {
        return comp(status_id::SMU, L_SMU, ComponentState::Off, "Not probed yet.", false);
    };
    let ver = i.smu_version.as_deref().unwrap_or("an unknown version");
    // Curve Shaper the SMU cannot read is still there when the BIOS settings (NVRAM) provide it (the owner's SMU 98.82 / BIOS 1804):
    // that is not a fault, the Shaper values come from `tune.bios` instead of `tune.live`.
    let shaper_from_bios = !c.shaper_read && i.bios.shaper;
    let mut works: Vec<&str> = Vec::new();
    let mut missing: Vec<&str> = Vec::new();
    if c.co_read { works.push("CO read") } else { missing.push("CO read") }
    if c.pbo_read { works.push("PBO limits read") } else { missing.push("PBO limits read") }
    if c.shaper_read {
        works.push("Curve Shaper read")
    } else if shaper_from_bios {
        works.push("Curve Shaper (from the BIOS settings)")
    } else {
        missing.push("Curve Shaper read")
    }
    if missing.is_empty() && shaper_from_bios {
        comp(status_id::SMU, L_SMU, ComponentState::Ok, format!("CO from SMU, Shaper from BIOS (SMU {ver})."), false)
    } else if missing.is_empty() {
        comp(status_id::SMU, L_SMU, ComponentState::Ok, format!("CO, PBO limits and Curve Shaper reads work (SMU {ver})."), false)
    } else if !c.co_read && !c.pbo_read && !c.shaper_read {
        comp(
            status_id::SMU,
            L_SMU,
            ComponentState::Fail,
            format!(
                "No SMU access: the SMU answered none of the CO, PBO limits or Curve Shaper reads (SMU {ver}). {} or the helper's rights are the usual cause.",
                if linux_bridge(i) { "The ryzen_smu module (benchd must run as root)" } else { "The PawnIO driver" }
            ),
            false,
        )
    } else {
        let verb = if works.len() == 1 { "works" } else { "work" };
        let be = if missing.len() == 1 { "is" } else { "are" };
        // Shaper missing from the SMU AND not provided by the BIOS settings: say so, so the user knows the BIOS lamp is the place to look
        let bios_note = if missing.contains(&"Curve Shaper read") { " The BIOS settings do not provide it either." } else { "" };
        comp(
            status_id::SMU,
            L_SMU,
            ComponentState::Warn,
            format!("{} {verb}; {} {be} not supported on SMU {ver}.{bios_note}", join_and(&works), join_and(&missing)),
            false,
        )
    }
}

/// Every component benchd reports, in display order, `since` left empty (the board stamps it).
pub fn compute(i: &StatusInputs) -> Vec<StatusComponent> {
    vec![bridge(i), driver(i), hwinfo(i), events(i), bios(i), smu(i)]
}

// ====================================================================================================
// The board
// ====================================================================================================

/// The last answer, and what changed since the one before.
#[derive(Default)]
pub struct StatusBoard {
    last: Mutex<Vec<StatusComponent>>,
}

fn same_content(a: &StatusComponent, b: &StatusComponent) -> bool {
    a.id == b.id && a.label == b.label && a.state == b.state && a.detail == b.detail && a.optional == b.optional
}

impl StatusBoard {
    pub fn new() -> Self {
        Self::default()
    }

    /// The last answer (empty before the first check).
    pub fn get(&self) -> Vec<StatusComponent> {
        self.last.lock().unwrap().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.last.lock().unwrap().is_empty()
    }

    /// Store `fresh` as the new answer. A component whose state did not change keeps its `since`; one that changed (or is new) gets
    /// `now`. Returns the stamped list and whether anything differs from the previous answer (state, detail, label, optional, or the list itself).
    pub fn update(&self, mut fresh: Vec<StatusComponent>, now: &str) -> (Vec<StatusComponent>, bool) {
        let mut last = self.last.lock().unwrap();
        for c in fresh.iter_mut() {
            c.since = match last.iter().find(|p| p.id == c.id) {
                Some(p) if p.state == c.state && p.since.is_some() => p.since.clone(),
                _ => Some(now.to_string()),
            };
        }
        let changed = last.len() != fresh.len() || last.iter().zip(fresh.iter()).any(|(a, b)| !same_content(a, b));
        *last = fresh.clone();
        (fresh, changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::{HwinfoShmReport, StatusResult};

    fn hw(state: &str, age: Option<u64>, running: Option<bool>, was_ok: bool) -> HwinfoShmReport {
        HwinfoShmReport { state: state.into(), poll_age_s: age, running, was_ok, reason: None }
    }
    fn report(pawnio: &str, h: HwinfoShmReport) -> BridgeStatusReport {
        BridgeStatusReport { pawnio: pawnio.into(), pawnio_detail: None, hwinfo: h, driver: None }
    }
    fn caps(co: bool, pbo: bool, sh: bool) -> Caps {
        Caps { co_read: co, pbo_read: pbo, shaper_read: sh, ..Caps::default() }
    }
    fn up() -> BridgeHealth {
        BridgeHealth { ever_started: true, ..BridgeHealth::from_status(BridgeStatus::Up) }
    }
    /// The owner's machine: everything works, HWiNFO shares, Curve Shaper is not readable from SMU 98.82.0 but comes from the BIOS (1804).
    fn owner() -> StatusInputs {
        StatusInputs {
            bridge: up(),
            report: Ok(report("ok", hw("ok", Some(1), None, true))),
            caps: Some(caps(true, true, false)),
            smu_version: Some("98.82.0".into()),
            events: EventsHealth::Watching { error: None },
            bios: BiosHealth { layout: Some("asus-ocmr/1804".into()), nvram_readable: Some(true), bios_version: Some("1804".into()), problem: None, shaper: true },
        }
    }
    fn get<'a>(v: &'a [StatusComponent], id: &str) -> &'a StatusComponent {
        v.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no component {id}"))
    }
    fn state(i: &StatusInputs, id: &str) -> ComponentState {
        get(&compute(i), id).state
    }

    #[test]
    fn the_owners_machine_is_the_fixture() {
        let fixture: StatusResult = serde_json::from_str(include_str!("../../../fixtures/json/status.json")).unwrap();
        let mine = compute(&owner());
        assert_eq!(mine.len(), fixture.components.len());
        for (m, f) in mine.iter().zip(fixture.components.iter()) {
            assert_eq!((&m.id, &m.label, m.state, &m.detail, m.optional), (&f.id, &f.label, f.state, &f.detail, f.optional), "{}", f.id);
        }
    }

    #[test]
    fn components_come_in_display_order_and_never_include_the_helper() {
        let ids: Vec<String> = compute(&owner()).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["bridge", "driver", "hwinfo", "events", "bios", "smu"]);
        assert!(!ids.iter().any(|i| i == status_id::HELPER));
        assert!(ids.iter().all(|i| status_id::ALL.contains(&i.as_str())));
    }

    #[test]
    fn bridge_up_restarted_starting_down_and_absent() {
        let mut i = owner();
        assert_eq!(get(&compute(&i), "bridge").state, ComponentState::Ok);
        // died and came back 2 minutes ago: a warning that says when
        i.bridge.restarts = 1;
        i.bridge.restarted_ago = Some(Duration::from_secs(120));
        i.bridge.restarted_at = Some("2026-12-01T09:41:07+07:00".into());
        let b = compute(&i).remove(0);
        assert_eq!(b.state, ComponentState::Warn);
        assert!(b.detail.contains("restarted at 09:41"), "{}", b.detail);
        // healthy for ten minutes: back to ok, still mentions it
        i.bridge.restarted_ago = Some(RESTARTED_WARN_FOR);
        let b = compute(&i).remove(0);
        assert_eq!(b.state, ComponentState::Ok);
        assert!(b.detail.contains("restarted at 09:41"));
        // not up, budget left: starting (never ran) or restarting (ran before); a warning, not a fault
        let mut s = owner();
        s.bridge = BridgeHealth::from_status(BridgeStatus::Down);
        let b = compute(&s).remove(0);
        assert_eq!((b.state, b.detail.as_str()), (ComponentState::Warn, "cb-bridge is starting."));
        s.bridge.ever_started = true;
        assert_eq!(compute(&s).remove(0).detail, "cb-bridge is restarting.");
        // gave up: a fault, with the reason
        s.bridge.gave_up = true;
        s.bridge.last_failure = Some("no answer to sensors within 10s".into());
        let b = compute(&s).remove(0);
        assert_eq!(b.state, ComponentState::Fail);
        assert!(b.detail.contains("no answer to sensors") && b.detail.contains("until benchd restarts"), "{}", b.detail);
        assert!(!b.optional);
        // no bridge on this OS: grey and optional
        s.bridge = BridgeHealth::from_status(BridgeStatus::NotApplicable);
        let b = compute(&s).remove(0);
        assert_eq!((b.state, b.optional), (ComponentState::Off, true));
    }

    #[test]
    fn driver_follows_the_bridge_report() {
        let mut i = owner();
        assert_eq!(state(&i, "driver"), ComponentState::Ok);
        for (p, detail) in [("missing", None), ("error", Some("process is not elevated"))] {
            i.report = Ok(BridgeStatusReport { pawnio: p.into(), pawnio_detail: detail.map(String::from), hwinfo: hw("off", None, None, false), driver: None });
            let d = get(&compute(&i), "driver").clone();
            assert_eq!(d.state, ComponentState::Fail, "{p}");
            assert!(d.detail.contains("PawnIO") && d.detail.contains("SMU reads"), "{}", d.detail);
            if let Some(x) = detail {
                assert!(d.detail.contains(x), "{}", d.detail);
            }
        }
        i.report = Ok(report("fresh", hw("off", None, None, false)));
        assert_eq!(state(&i, "driver"), ComponentState::Off, "a state the contract does not know is unknown, not ok");
        // bridge not answering / too old: unknown, grey, not a PawnIO fault
        for gap in [ReportGap::BridgeNotUp, ReportGap::TooOld, ReportGap::Unreadable("bad".into())] {
            i.report = Err(gap);
            let c = compute(&i);
            assert_eq!(get(&c, "driver").state, ComponentState::Off);
            assert!(get(&c, "driver").detail.starts_with("Unknown"), "{}", get(&c, "driver").detail);
        }
    }

    #[test]
    fn linux_bridge_names_ryzen_smu_and_hides_hwinfo() {
        let mut i = owner();
        let linux = |p: &str, detail: Option<&str>| {
            let mut r = report(p, hw("n/a", None, None, false));
            r.driver = Some("ryzen_smu".into());
            r.pawnio_detail = detail.map(String::from);
            r
        };
        i.report = Ok(linux("ok", None));
        let c = compute(&i);
        assert_eq!(get(&c, "driver").state, ComponentState::Ok);
        assert_eq!(get(&c, "driver").label, "SMU driver (ryzen_smu)");
        assert!(get(&c, "driver").detail.contains("ryzen_smu") && !get(&c, "driver").detail.contains("PawnIO"));
        assert_eq!(get(&c, "hwinfo").state, ComponentState::Off);
        assert_eq!(get(&c, "hwinfo").detail, "HWiNFO is Windows only.");
        i.report = Ok(linux("error", Some("benchd is not running as root")));
        let d = get(&compute(&i), "driver").clone();
        assert_eq!(d.state, ComponentState::Fail);
        assert!(d.detail.contains("ryzen_smu") && d.detail.contains("not running as root"), "{}", d.detail);
    }

    #[test]
    fn hwinfo_ok_stale_stopped_and_off() {
        let mut i = owner();
        let c = compute(&i);
        let h = get(&c, "hwinfo");
        assert_eq!((h.state, h.optional), (ComponentState::Ok, true));
        // present but stale: warn, says the free version stops after 12 hours or HWiNFO stopped polling
        i.report = Ok(report("ok", hw("stale", Some(3000), Some(true), true)));
        let c = compute(&i);
        let h = get(&c, "hwinfo");
        assert_eq!(h.state, ComponentState::Warn);
        assert!(h.detail.contains("12 hours") && h.detail.contains("stopped polling") && h.detail.contains("over 30 minutes"), "{}", h.detail);
        // never running, never shared: grey, not a fault, the contract's sentence
        i.report = Ok(report("ok", hw("off", None, Some(false), false)));
        let c = compute(&i);
        let h = get(&c, "hwinfo");
        assert_eq!(h.state, ComponentState::Off);
        assert!(h.detail.contains("memory timings and DIMM rails need HWiNFO with shared memory"), "{}", h.detail);
        // closed by the user after it had shared: still grey (nothing is wrong, HWiNFO is just not there)
        i.report = Ok(report("ok", hw("off", None, Some(false), true)));
        assert_eq!(state(&i, "hwinfo"), ComponentState::Off);
        // HWiNFO runs with the option off: grey, and says so
        i.report = Ok(report("ok", hw("off", None, Some(true), false)));
        let c = compute(&i);
        let h = get(&c, "hwinfo");
        assert_eq!(h.state, ComponentState::Off);
        assert!(h.detail.contains("Shared Memory Support off"), "{}", h.detail);
        // it WAS sharing, HWiNFO is still running and the map is gone: sharing stopped (the 12 hour case) -> warn
        i.report = Ok(report("ok", hw("off", None, Some(true), true)));
        let c = compute(&i);
        let h = get(&c, "hwinfo");
        assert_eq!(h.state, ComponentState::Warn);
        assert!(h.detail.contains("stopped sharing") && h.detail.contains("12 hours"), "{}", h.detail);
        // the process lookup failed (running unknown): cannot claim it stopped, so grey
        i.report = Ok(report("ok", hw("off", None, None, true)));
        assert_eq!(state(&i, "hwinfo"), ComponentState::Off);
        // an unknown state string is unknown, not ok
        i.report = Ok(report("ok", hw("weird", None, None, false)));
        assert_eq!(state(&i, "hwinfo"), ComponentState::Off);
    }

    #[test]
    fn an_absent_optional_component_is_never_amber_or_red() {
        // every report HWiNFO can give: it is `fail` never, and `warn` only when sharing stopped or went stale
        let mut i = owner();
        for st in ["ok", "stale", "off", "unknown"] {
            for running in [None, Some(false), Some(true)] {
                for was_ok in [false, true] {
                    i.report = Ok(report("ok", hw(st, if st == "stale" { Some(100) } else { None }, running, was_ok)));
                    let c = compute(&i);
                    let h = get(&c, "hwinfo");
                    assert!(h.optional);
                    assert_ne!(h.state, ComponentState::Fail, "{st} {running:?} {was_ok}");
                    if st == "off" && !(running == Some(true) && was_ok) {
                        assert_eq!(h.state, ComponentState::Off, "off must stay grey: {st} {running:?} {was_ok}");
                    }
                }
            }
        }
        // and the things that cannot exist on this OS are off AND optional
        i.bridge = BridgeHealth::from_status(BridgeStatus::NotApplicable);
        i.events = EventsHealth::Unsupported("the event source is Windows only (no Linux event source exists yet)".into());
        for id in ["bridge", "driver", "hwinfo", "events", "smu"] {
            let c = compute(&i);
            let x = get(&c, id);
            assert_eq!((x.state, x.optional), (ComponentState::Off, true), "{id}");
        }
    }

    #[test]
    fn events_watching_failing_stopped_and_unsupported() {
        let mut i = owner();
        assert_eq!(state(&i, "events"), ComponentState::Ok);
        i.events = EventsHealth::Watching { error: Some("event log query failed: RPC server unavailable.".into()) };
        let e = compute(&i).remove(3);
        assert_eq!(e.state, ComponentState::Warn);
        assert!(e.detail.contains("RPC server unavailable") && e.detail.contains("retrying"), "{}", e.detail);
        i.events = EventsHealth::Stopped("cannot open the Windows event log: access denied".into());
        let e = compute(&i).remove(3);
        assert_eq!((e.state, e.optional), (ComponentState::Fail, false));
        assert!(e.detail.contains("access denied") && e.detail.contains("did not start"), "{}", e.detail);
        i.events = EventsHealth::Unsupported("no event log here".into());
        let e = compute(&i).remove(3);
        assert_eq!((e.state, e.optional, e.detail.as_str()), (ComponentState::Off, true, "No event log here."));
    }

    #[test]
    fn bios_layout_matched_unmapped_unreadable_and_unavailable() {
        let mut i = owner();
        let b = compute(&i).remove(4);
        assert_eq!(b.state, ComponentState::Ok);
        assert!(b.detail.contains("asus-ocmr/1804"));
        // a layout matched, the read fails: fail, with the reason
        i.bios = BiosHealth { layout: Some("asus-ocmr/1804".into()), nvram_readable: Some(false), bios_version: Some("1804".into()), problem: Some("cannot read VARSTORE_OCMR_SETTINGS_NAME: permission denied".into()), shaper: false };
        let b = compute(&i).remove(4);
        assert_eq!(b.state, ComponentState::Fail);
        assert!(b.detail.contains("permission denied"), "{}", b.detail);
        // no layout for this BIOS but the variable reads: warn (a BIOS update outran the layouts)
        i.bios = BiosHealth { layout: None, nvram_readable: Some(true), bios_version: Some("1805".into()), problem: None, shaper: false };
        let b = compute(&i).remove(4);
        assert_eq!(b.state, ComponentState::Warn);
        assert!(b.detail.contains("BIOS 1805") && b.detail.contains("no layout"), "{}", b.detail);
        // no layout and not readable: not available on this board (grey)
        i.bios = BiosHealth { layout: None, nvram_readable: Some(false), bios_version: None, problem: None, shaper: false };
        let b = compute(&i).remove(4);
        assert_eq!(b.state, ComponentState::Off);
        assert!(b.detail.contains("not available"), "{}", b.detail);
        i.bios = BiosHealth::default();
        assert_eq!(compute(&i).remove(4).state, ComponentState::Off);
    }

    #[test]
    fn smu_full_partial_none_and_unknown() {
        let mut i = owner();
        i.caps = Some(caps(true, true, true));
        let s = compute(&i).remove(5);
        assert_eq!(s.state, ComponentState::Ok);
        assert!(s.detail.contains("98.82.0"));
        assert!(s.detail.starts_with("CO, PBO limits and Curve Shaper reads work"), "{}", s.detail);
        // the SMU reads Shaper, so the BIOS does not matter
        i.bios.shaper = false;
        assert_eq!(compute(&i).remove(5).state, ComponentState::Ok);
        // one thing works, two do not
        i.caps = Some(caps(true, false, false));
        let s = compute(&i).remove(5);
        assert_eq!(s.state, ComponentState::Warn);
        assert!(s.detail.starts_with("CO read works;") && s.detail.contains("PBO limits read and Curve Shaper read are not supported"), "{}", s.detail);
        // nothing reads: no access
        i.caps = Some(caps(false, false, false));
        let s = compute(&i).remove(5);
        assert_eq!(s.state, ComponentState::Fail);
        assert!(s.detail.contains("No SMU access"), "{}", s.detail);
        // not probed yet, and the bridge being down are unknown (grey), not "no access"
        i.caps = None;
        assert_eq!(state(&i, "smu"), ComponentState::Off);
        i.caps = Some(caps(false, false, false));
        i.bridge = BridgeHealth::from_status(BridgeStatus::Down);
        assert_eq!(state(&i, "smu"), ComponentState::Off);
        // no version known
        i.bridge = up();
        i.smu_version = None;
        i.caps = Some(caps(true, true, true));
        assert!(compute(&i).remove(5).detail.contains("an unknown version"));
    }

    #[test]
    fn smu_lamp_is_green_when_the_bios_supplies_the_shaper_the_smu_cannot_read() {
        // the owner's PC: SMU 98.82 reads CO and PBO limits, not Curve Shaper; the BIOS settings (NVRAM, layout 1804) hold the Shaper
        let i = owner();
        assert_eq!(i.caps.as_ref().map(|c| (c.co_read, c.pbo_read, c.shaper_read)), Some((true, true, false)));
        assert!(i.bios.shaper);
        let s = compute(&i).remove(5);
        assert_eq!(s.id, "smu");
        assert_eq!(s.state, ComponentState::Ok, "{}", s.detail);
        assert_eq!(s.detail, "CO from SMU, Shaper from BIOS (SMU 98.82.0).");

        // no SMU Shaper and the BIOS cannot supply it either way: amber, and the text says the BIOS does not provide it
        let mut j = owner();
        j.bios.shaper = false; // layout matched but without a Shaper grid, or the variable is unreadable, or no layout
        let s = compute(&j).remove(5);
        assert_eq!(s.state, ComponentState::Warn);
        assert_eq!(s.detail, "CO read and PBO limits read work; Curve Shaper read is not supported on SMU 98.82.0. The BIOS settings do not provide it either.");
        j.bios = BiosHealth { layout: Some("asus-ocmr/1804".into()), nvram_readable: Some(false), bios_version: Some("1804".into()), problem: Some("access denied".into()), shaper: false };
        assert_eq!(compute(&j).remove(5).state, ComponentState::Warn, "NVRAM unreadable: Shaper is nowhere");
        j.bios = BiosHealth::default();
        assert_eq!(compute(&j).remove(5).state, ComponentState::Warn, "no layout: Shaper is nowhere");

        // CO not readable (partial) stays amber even though the BIOS supplies the Shaper
        let mut k = owner();
        k.caps = Some(caps(false, true, false));
        let s = compute(&k).remove(5);
        assert_eq!(s.state, ComponentState::Warn);
        assert!(s.detail.contains("CO read is not supported"), "{}", s.detail);
        // PBO limits not readable stays amber
        k.caps = Some(caps(true, false, false));
        assert_eq!(compute(&k).remove(5).state, ComponentState::Warn);
        // nothing from the SMU is a fault, whatever the BIOS says
        k.caps = Some(caps(false, false, false));
        assert_eq!(compute(&k).remove(5).state, ComponentState::Fail);

        // the BIOS lamp and the SMU lamp are separate: an unreadable NVRAM does not turn the SMU lamp red
        assert_eq!(compute(&j).remove(4).id, "bios");
        // the owner's whole board is green: no warning left
        assert!(compute(&owner()).iter().all(|c| c.state == ComponentState::Ok), "{:?}", compute(&owner()).iter().map(|c| (&c.id, c.state)).collect::<Vec<_>>());
    }

    #[test]
    fn a_bridge_that_is_down_makes_the_dependent_lamps_unknown_not_red() {
        let mut i = owner();
        i.bridge = BridgeHealth { gave_up: true, ..BridgeHealth::from_status(BridgeStatus::Down) };
        i.report = Err(ReportGap::BridgeNotUp);
        let c = compute(&i);
        assert_eq!(get(&c, "bridge").state, ComponentState::Fail);
        for id in ["driver", "hwinfo", "smu"] {
            assert_eq!(get(&c, id).state, ComponentState::Off, "{id}: the bridge lamp carries the fault");
        }
        // the events watch and the BIOS read do not go through the bridge
        assert_eq!(get(&c, "events").state, ComponentState::Ok);
        assert_eq!(get(&c, "bios").state, ComponentState::Ok);
    }

    #[test]
    fn details_have_no_volatile_numbers() {
        // the same inputs give the same text; and the age text only changes in coarse steps
        assert_eq!(ago_bucket(31), "over 30 seconds");
        assert_eq!(ago_bucket(59), "over 30 seconds");
        assert_eq!(ago_bucket(61), "over a minute");
        assert_eq!(ago_bucket(299), "over a minute");
        assert_eq!(ago_bucket(300), "over 5 minutes");
        assert_eq!(ago_bucket(1000), "over 15 minutes");
        assert_eq!(ago_bucket(2000), "over 30 minutes");
        assert_eq!(ago_bucket(3600), "over an hour");
        assert_eq!(ago_bucket(7300), "over 2 hours");
        assert_eq!(ago_bucket(13 * 3600 + 5), "over 13 hours");
        let mut i = owner();
        i.report = Ok(report("ok", hw("stale", Some(310), Some(true), true)));
        let a = compute(&i);
        i.report = Ok(report("ok", hw("stale", Some(340), Some(true), true)));
        assert_eq!(a, compute(&i));
    }

    #[test]
    fn clock_of_takes_the_time_of_day() {
        assert_eq!(clock_of("2026-12-01T08:00:02+07:00"), "08:00");
        assert_eq!(clock_of("2026-12-01T23:59:59Z"), "23:59");
        assert_eq!(clock_of("garbage"), "garbage");
        assert_eq!(clock_of(""), "");
    }

    // ---------------- the board ----------------

    #[test]
    fn the_board_stamps_since_and_keeps_it_while_the_state_holds() {
        let board = StatusBoard::new();
        assert!(board.is_empty());
        let (first, changed) = board.update(compute(&owner()), "2026-12-01T08:00:00+07:00");
        assert!(changed, "the first answer is a change");
        assert!(first.iter().all(|c| c.since.as_deref() == Some("2026-12-01T08:00:00+07:00")));
        // nothing changed: no change, `since` stays
        let (second, changed) = board.update(compute(&owner()), "2026-12-01T08:00:02+07:00");
        assert!(!changed);
        assert_eq!(second, first);
        // HWiNFO goes stale: only its `since` moves, and it is a change
        let mut i = owner();
        i.report = Ok(report("ok", hw("stale", Some(40), Some(true), true)));
        let (third, changed) = board.update(compute(&i), "2026-12-01T20:00:00+07:00");
        assert!(changed);
        assert_eq!(get(&third, "hwinfo").since.as_deref(), Some("2026-12-01T20:00:00+07:00"));
        assert_eq!(get(&third, "bridge").since.as_deref(), Some("2026-12-01T08:00:00+07:00"));
        assert_eq!(board.get(), third);
    }

    #[test]
    fn a_new_detail_without_a_new_state_is_a_change_that_keeps_since() {
        let board = StatusBoard::new();
        let mut i = owner();
        i.report = Ok(report("ok", hw("stale", Some(100), Some(true), true)));
        board.update(compute(&i), "2026-12-01T08:00:00+07:00");
        i.report = Ok(report("ok", hw("stale", Some(4000), Some(true), true)));
        let (now, changed) = board.update(compute(&i), "2026-12-01T09:00:00+07:00");
        assert!(changed, "the age text moved from 'over a minute' to 'over an hour'");
        assert_eq!(get(&now, "hwinfo").since.as_deref(), Some("2026-12-01T08:00:00+07:00"), "the state did not change, so neither does since");
    }

    #[test]
    fn a_list_that_gains_or_loses_a_component_is_a_change() {
        let board = StatusBoard::new();
        let full = compute(&owner());
        board.update(full.clone(), "t0");
        let mut fewer = full.clone();
        fewer.pop();
        assert!(board.update(fewer, "t1").1);
        assert!(board.update(full, "t2").1);
        let (list, changed) = board.update(compute(&owner()), "t3");
        assert!(!changed);
        assert_eq!(get(&list, "smu").since.as_deref(), Some("t2"), "a component that came back is new again");
    }
}
