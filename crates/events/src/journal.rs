//! Linux event source, pure part: the kernel journal (`journalctl -o json`) to contract [`Event`]s.
//!
//! No extra daemon is needed: the kernel prints machine-check errors to the ring buffer and journald keeps them.
//!
//! * Machine checks (`whea_corrected` / `whea_fatal`, source `journal/kernel`). Two kernel formats are read:
//!   AMD's decoder (`[Hardware Error]: CPU:0 (19:21:0) MC1_STATUS[-|CE|MiscV|-|AddrV|-|-|-|-|-]: 0xdc2040000000011b`,
//!   with a `Corrected error, no action required.` header line before it and `Error Addr:` / `IPID:` / `cache level:`
//!   detail lines after it) and the generic x86 one (`mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 5: bea0...`,
//!   `Machine Check Exception` when it is an exception). Corrected or not is decided from the status register's own UC bit
//!   (bit 61), never from the wording alone. EDAC memory lines (`EDAC MC0: 1 CE ...`) become events too.
//! * Unclean shutdown: a previous boot whose journal ends without systemd's shutdown markers
//!   (`Reached target Shutdown.`, `Journal stopped`, ...). The event is stamped with the start of the NEXT boot (when it was
//!   found, like Windows' Kernel-Power 41) and counts with the boot that died.
//!
//! Everything here is a pure function over journal text so it is tested with sample lines. Running `journalctl`, polling
//! and the ledger live in `benchd` (`events_linux`). Alternatives, not read yet: `/sys/devices/system/edac` counters and
//! rasdaemon's database (`/var/lib/rasdaemon/ras-mc_event.db`), see [`alternative_sources`].

use crate::analyze::ProfileTag;
use crate::mca::{bank_name, McaStatus};
use cb_types::{Event, EventKind, Level};
use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use serde_json::Value;
use std::sync::Arc;

pub const SOURCE_KERNEL: &str = "journal/kernel";
pub const SOURCE_SYSTEMD: &str = "journal/systemd";

/// One journal record (the fields this crate reads from `journalctl -o json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// `__REALTIME_TIMESTAMP`, microseconds since the Unix epoch.
    pub realtime_us: i64,
    /// `__MONOTONIC_TIMESTAMP`, microseconds since that boot started.
    pub mono_us: u64,
    pub boot_id: String,
    pub ident: String,
    pub message: String,
    pub cursor: String,
}

impl JournalEntry {
    pub fn time(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(self.realtime_us).unwrap_or(DateTime::UNIX_EPOCH)
    }
}

fn field_str(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(s)) => s.clone(),
        // journald writes a non-UTF-8 field as an array of byte values
        Some(Value::Array(a)) => {
            let bytes: Vec<u8> = a.iter().filter_map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok())).collect();
            String::from_utf8_lossy(&bytes).into_owned()
        }
        _ => String::new(),
    }
}

/// Parse `journalctl -o json` output (one JSON object per line). Lines that are not records are skipped
/// (`-- No entries --`, `-- Boot ... --`), as are records without a timestamp.
pub fn parse_entries(text: &str) -> Vec<JournalEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Ok(realtime_us) = field_str(&v, "__REALTIME_TIMESTAMP").parse::<i64>() else { continue };
        out.push(JournalEntry {
            realtime_us,
            mono_us: field_str(&v, "__MONOTONIC_TIMESTAMP").parse().unwrap_or(0),
            boot_id: field_str(&v, "_BOOT_ID"),
            ident: field_str(&v, "SYSLOG_IDENTIFIER"),
            message: field_str(&v, "MESSAGE"),
            cursor: field_str(&v, "__CURSOR"),
        });
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------------
// Machine-check lines

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Corrected,
    Deferred,
    Uncorrected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MceLine {
    /// `Corrected error, no action required.` and friends (AMD prints it before the status line).
    Header(Severity),
    /// AMD decoder: `CPU:0 (19:21:0) MC1_STATUS[...]: 0x...`.
    AmdStatus { cpu: u32, bank: u32, status: u64 },
    /// Generic x86: `CPU 3: Machine Check[ Exception]: <mcgstatus> Bank 5: <status>`.
    Generic { cpu: u32, bank: u32, status: u64, mcg_status: u64, exception: bool },
    /// Any other `[Hardware Error]` line (address, IPID, decoded error code, TSC/MISC...).
    Detail(String),
    /// `EDAC MC0: 1 CE ...` / `UE`: a memory-controller error.
    Edac { mc: u32, count: u32, corrected: bool, text: String },
    /// `NVRM: Xid (PCI:0000:01:00): 79, pid=..., GPU has fallen off the bus.`: an NVIDIA driver fault (the Linux side of
    /// Windows' Display driver Event 4101).
    Xid { pci: String, code: u32, text: String },
}

/// `NVRM: Xid (PCI:<addr>): <code>, <rest>` -> (pci, code, rest).
fn parse_xid(msg: &str) -> Option<MceLine> {
    let rest = &msg[msg.find("NVRM: Xid (PCI:")? + "NVRM: Xid (PCI:".len()..];
    let (pci, rest) = rest.split_once("):")?;
    let rest = rest.trim();
    let (code, text) = rest.split_once(',').unwrap_or((rest, ""));
    Some(MceLine::Xid { pci: pci.trim().to_string(), code: code.trim().parse().ok()?, text: text.trim().to_string() })
}

/// Xid code -> (is a driver/hardware failure rather than an application fault, short meaning). From NVIDIA's Xid catalog.
pub fn xid_meaning(code: u32) -> (bool, &'static str) {
    match code {
        13 => (false, "graphics engine exception"),
        31 => (false, "GPU memory page fault"),
        43 => (false, "GPU stopped processing (application fault)"),
        45 => (false, "preemptive cleanup (a GPU process was killed)"),
        69 => (false, "graphics engine class error"),
        48 => (true, "double-bit ECC error"),
        61 | 62 => (true, "internal micro-controller error"),
        63 | 64 => (true, "ECC page retirement / row remapping"),
        74 => (true, "NVLink error"),
        79 => (true, "GPU has fallen off the bus"),
        92 => (true, "high single-bit ECC error rate"),
        94 | 95 => (true, "contained / uncontained ECC error"),
        109 => (true, "context switch timeout"),
        119 | 120 => (true, "GSP firmware timeout / error"),
        154 => (true, "GPU recovery action required"),
        _ => (false, "NVIDIA driver error"),
    }
}

fn parse_hex(s: &str) -> Option<u64> {
    let s = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    if s.is_empty() {
        return None;
    }
    u64::from_str_radix(s, 16).ok()
}

/// The text after `[Hardware Error]: `, when the line has that tag (the kernel may prefix `mce: `).
fn hw_error_body(msg: &str) -> Option<&str> {
    const TAG: &str = "[Hardware Error]:";
    let i = msg.find(TAG)?;
    Some(msg[i + TAG.len()..].trim())
}

fn leading_u32(s: &str) -> Option<(u32, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    Some((s[..end].parse().ok()?, &s[end..]))
}

fn parse_amd_status(body: &str) -> Option<MceLine> {
    // CPU:0 (19:21:0) MC1_STATUS[...]: 0xdc20...
    let rest = body.strip_prefix("CPU:")?;
    let (cpu, rest) = leading_u32(rest)?;
    let i = rest.find("MC")?;
    let (bank, rest) = leading_u32(&rest[i + 2..])?;
    let rest = rest.strip_prefix("_STATUS")?;
    let close = rest.find("]:")?;
    let status = parse_hex(&rest[close + 2..])?;
    Some(MceLine::AmdStatus { cpu, bank, status })
}

fn parse_generic(body: &str) -> Option<MceLine> {
    // CPU 3: Machine Check: 0 Bank 5: bea0000000000108
    let rest = body.strip_prefix("CPU ")?;
    let (cpu, rest) = leading_u32(rest)?;
    let rest = rest.strip_prefix(": Machine Check")?;
    let (exception, rest) = match rest.strip_prefix(" Exception") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let rest = rest.strip_prefix(':')?.trim();
    let (mcg, rest) = rest.split_once(' ')?;
    let mcg_status = parse_hex(mcg)?;
    let rest = rest.trim().strip_prefix("Bank ")?;
    let (bank, rest) = leading_u32(rest)?;
    let status = parse_hex(rest.strip_prefix(':')?)?;
    Some(MceLine::Generic { cpu, bank, status, mcg_status, exception })
}

fn parse_edac(msg: &str) -> Option<MceLine> {
    // EDAC MC0: 1 CE on mc#0csrow#1channel#0 (csrow:1 channel:0 page:0x... offset:0x... grain:32 syndrome:0x0)
    let rest = msg.strip_prefix("EDAC MC")?;
    let (mc, rest) = leading_u32(rest)?;
    let rest = rest.strip_prefix(": ")?;
    let (count, rest) = leading_u32(rest)?;
    let rest = rest.trim_start();
    let corrected = if rest.starts_with("CE") {
        true
    } else if rest.starts_with("UE") {
        false
    } else {
        return None;
    };
    Some(MceLine::Edac { mc, count, corrected, text: msg.trim().to_string() })
}

/// Classify one kernel message. `None` = not a hardware-error line.
pub fn classify_line(msg: &str) -> Option<MceLine> {
    if let Some(x) = parse_xid(msg) {
        return Some(x);
    }
    if let Some(e) = parse_edac(msg.trim()) {
        return Some(e);
    }
    let body = hw_error_body(msg)?;
    if body.is_empty() || body.starts_with("Machine check events logged") {
        return None; // pointer to mcelog/rasdaemon, carries no data
    }
    if let Some(l) = parse_amd_status(body).or_else(|| parse_generic(body)) {
        return Some(l);
    }
    let low = body.to_ascii_lowercase();
    if low.starts_with("corrected error") {
        return Some(MceLine::Header(Severity::Corrected));
    }
    if low.starts_with("deferred error") {
        return Some(MceLine::Header(Severity::Deferred));
    }
    if low.starts_with("uncorrected") || low.starts_with("fatal") {
        return Some(MceLine::Header(Severity::Uncorrected));
    }
    Some(MceLine::Detail(body.to_string()))
}

/// What the status register says: uncorrected (UC), deferred, or corrected.
pub fn severity_of(status: u64, hint: Option<Severity>) -> Severity {
    let m = McaStatus(status);
    if m.uncorrected() || hint == Some(Severity::Uncorrected) {
        Severity::Uncorrected
    } else if m.deferred() || hint == Some(Severity::Deferred) {
        Severity::Deferred
    } else {
        Severity::Corrected
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Event building

pub type CoreOfCpu = Arc<dyn Fn(u32) -> Option<u32> + Send + Sync>;

#[derive(Clone)]
pub struct JournalConfig {
    pub utc_offset: FixedOffset,
    /// Logical CPU number to physical core index (the bench's numbering); `None` = unknown.
    pub core_of_cpu: CoreOfCpu,
    pub profile: ProfileTag,
}

impl Default for JournalConfig {
    fn default() -> Self {
        JournalConfig { utc_offset: *chrono::Local::now().offset(), core_of_cpu: Arc::new(|_| None), profile: ProfileTag::None }
    }
}

impl JournalConfig {
    fn ts(&self, t: DateTime<Utc>) -> String {
        t.with_timezone(&self.utc_offset).format("%Y-%m-%dT%H:%M:%S%:z").to_string()
    }

    fn id(&self, t: DateTime<Utc>, tag: &str, entry: &JournalEntry) -> String {
        let boot: String = entry.boot_id.chars().take(8).collect();
        format!("ev-{}-{}-{}-{}", t.with_timezone(&self.utc_offset).format("%Y%m%d"), tag, boot, entry.mono_us)
    }
}

struct Pending {
    at: JournalEntry,
    line: MceLine,
    sev: Severity,
    extra: Vec<String>,
}

const MAX_EXTRA_LINES: usize = 8;

/// Turns a stream of kernel journal entries (oldest first) into events. Lines of one machine check arrive as consecutive
/// entries, so an event is held until the next record that is not part of it (or [`MceAssembler::flush`]).
pub struct MceAssembler {
    cfg: JournalConfig,
    hint: Option<Severity>,
    pending: Option<Pending>,
}

impl MceAssembler {
    pub fn new(cfg: JournalConfig) -> Self {
        MceAssembler { cfg, hint: None, pending: None }
    }

    pub fn set_profile(&mut self, p: ProfileTag) {
        self.cfg.profile = p;
    }

    pub fn push(&mut self, e: &JournalEntry) -> Vec<Event> {
        let mut out = Vec::new();
        match classify_line(&e.message) {
            None => {
                out.extend(self.finish());
                self.hint = None;
            }
            Some(MceLine::Header(s)) => {
                out.extend(self.finish());
                self.hint = Some(s);
            }
            Some(l @ (MceLine::AmdStatus { .. } | MceLine::Generic { .. })) => {
                out.extend(self.finish());
                let status = match &l {
                    MceLine::AmdStatus { status, .. } | MceLine::Generic { status, .. } => *status,
                    _ => 0,
                };
                let sev = severity_of(status, self.hint.take());
                self.pending = Some(Pending { at: e.clone(), line: l, sev, extra: vec![] });
            }
            Some(MceLine::Detail(t)) => {
                if let Some(p) = self.pending.as_mut() {
                    if p.extra.len() < MAX_EXTRA_LINES {
                        p.extra.push(t);
                    }
                }
            }
            Some(MceLine::Edac { mc, count, corrected, text }) => {
                out.extend(self.finish());
                self.hint = None;
                out.push(self.edac_event(e, mc, count, corrected, &text));
            }
            Some(MceLine::Xid { pci, code, text }) => {
                out.extend(self.finish());
                self.hint = None;
                out.push(self.xid_event(e, &pci, code, &text));
            }
        }
        out
    }

    /// Release the event still being assembled (call when no more lines are ready).
    pub fn flush(&mut self) -> Vec<Event> {
        self.hint = None;
        self.finish().into_iter().collect()
    }

    fn finish(&mut self) -> Option<Event> {
        let p = self.pending.take()?;
        Some(self.mce_event(p))
    }

    fn mce_event(&self, p: Pending) -> Event {
        let (cpu, bank, status, amd) = match p.line {
            MceLine::AmdStatus { cpu, bank, status } => (cpu, bank, status, true),
            MceLine::Generic { cpu, bank, status, .. } => (cpu, bank, status, false),
            _ => unreachable!("only status lines are pending"),
        };
        let core = (self.cfg.core_of_cpu)(cpu);
        // the AMD bank names are Zen's; the generic line carries no vendor, so it gets no name rather than a wrong one
        let bname = if amd { bank_name(bank).map(str::to_string) } else { None };
        let (kind, level, word) = match p.sev {
            Severity::Uncorrected => (EventKind::WheaFatal, Level::Fail, "Uncorrected"),
            Severity::Deferred => (EventKind::WheaCorrected, Level::Warn, "Deferred"),
            Severity::Corrected => (EventKind::WheaCorrected, Level::Warn, "Corrected"),
        };
        let place = match (core, &bname) {
            (Some(c), Some(n)) => format!("core {c}, bank {bank} {n}"),
            (Some(c), None) => format!("core {c}, bank {bank}"),
            (None, _) => format!("CPU {cpu}, bank {bank}"),
        };
        let mut parts = vec![McaStatus(status).describe()];
        parts.push(format!("Logical CPU {cpu}"));
        parts.extend(p.extra.iter().map(|x| x.trim_end_matches('.').to_string()));
        let t = p.at.time();
        Event {
            id: self.cfg.id(t, "jmce", &p.at),
            ts: self.cfg.ts(t),
            level,
            kind,
            title: format!("{word} machine check ({place})"),
            core,
            cpu: Some(cpu),
            bank: Some(bank),
            bank_name: bname,
            status: Some(format!("0x{status:016X}")),
            detail: parts.join(". ") + ".",
            profile: self.cfg.profile.at(t),
            source: SOURCE_KERNEL.into(),
        }
    }

    fn xid_event(&self, e: &JournalEntry, pci: &str, code: u32, text: &str) -> Event {
        let t = e.time();
        let (hard, meaning) = xid_meaning(code);
        Event {
            id: self.cfg.id(t, "jxid", e),
            ts: self.cfg.ts(t),
            level: if hard { Level::Fail } else { Level::Warn },
            kind: EventKind::GpuXid,
            title: format!("GPU driver error Xid {code} ({meaning})"),
            core: None,
            cpu: None,
            bank: None,
            bank_name: None,
            status: None,
            detail: format!("PCI {pci}. {}", if text.is_empty() { meaning } else { text }).trim_end_matches('.').to_string() + ".",
            profile: self.cfg.profile.at(t),
            source: SOURCE_KERNEL.into(),
        }
    }

    fn edac_event(&self, e: &JournalEntry, mc: u32, count: u32, corrected: bool, text: &str) -> Event {
        let t = e.time();
        let (kind, level, word) = if corrected { (EventKind::WheaCorrected, Level::Warn, "Corrected") } else { (EventKind::WheaFatal, Level::Fail, "Uncorrected") };
        Event {
            id: self.cfg.id(t, "jedac", e),
            ts: self.cfg.ts(t),
            level,
            kind,
            title: format!("{word} memory error (EDAC MC{mc}, {count}x)"),
            core: None,
            cpu: None,
            bank: None,
            bank_name: None,
            status: None,
            detail: format!("{text}."),
            profile: self.cfg.profile.at(t),
            source: SOURCE_KERNEL.into(),
        }
    }
}

/// Run a whole batch (oldest first) through a fresh assembler.
pub fn mce_events(cfg: JournalConfig, entries: &[JournalEntry]) -> Vec<Event> {
    let mut a = MceAssembler::new(cfg);
    let mut out = Vec::new();
    for e in entries {
        out.extend(a.push(e));
    }
    out.extend(a.flush());
    out
}

// ---------------------------------------------------------------------------------------------------------------------
// Boots and unclean shutdown

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootRef {
    /// 0 = current boot, -1 = the one before, ...
    pub index: i64,
    pub boot_id: String,
}

/// Parse `journalctl --list-boots` (text). Oldest first. Accepts the IDX / BOOT ID columns of every systemd version
/// (the date columns are ignored: timestamps are read from the entries themselves).
pub fn parse_list_boots(text: &str) -> Vec<BootRef> {
    let mut v: Vec<BootRef> = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(a), Some(b)) = (it.next(), it.next()) else { continue };
        let (Ok(index), true) = (a.parse::<i64>(), b.len() == 32 && b.chars().all(|c| c.is_ascii_hexdigit())) else { continue };
        v.push(BootRef { index, boot_id: b.to_ascii_lowercase() });
    }
    v.sort_by_key(|b| b.index);
    v
}

/// True when this record is one systemd writes while shutting down in an orderly way.
pub fn is_clean_shutdown_marker(e: &JournalEntry) -> bool {
    let m = e.message.trim();
    match e.ident.as_str() {
        "systemd" => {
            if let Some(t) = m.strip_prefix("Reached target ") {
                return ["Shutdown", "Power-Off", "Power Off", "Reboot", "Halt", "Final Step", "Kexec"].iter().any(|k| t.contains(k));
            }
            matches!(m, "Shutting down." | "Starting System Power Off..." | "Starting System Reboot...")
        }
        "systemd-shutdown" => true,
        "systemd-journald" => m.starts_with("Journal stopped"),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootEnd {
    /// An orderly shutdown marker was found.
    Clean,
    /// No marker; the newest record of that boot.
    Unclean { last: JournalEntry },
    /// The boot has no records at all (nothing to judge).
    Empty,
}

/// Judge how a (previous) boot ended from the LAST records of its journal, in any order.
pub fn classify_boot_end(tail: &[JournalEntry]) -> BootEnd {
    if tail.is_empty() {
        return BootEnd::Empty;
    }
    if tail.iter().any(is_clean_shutdown_marker) {
        return BootEnd::Clean;
    }
    let last = tail.iter().max_by_key(|e| (e.realtime_us, e.mono_us)).expect("non-empty").clone();
    BootEnd::Unclean { last }
}

fn human_gap(secs: i64) -> String {
    if secs < 120 {
        format!("{secs} s")
    } else if secs < 7200 {
        format!("{} min", secs / 60)
    } else {
        format!("{:.1} h", secs as f64 / 3600.0)
    }
}

/// The `unclean_shutdown` event for a boot that died: `last` is its newest record, `next_boot_start` the first record of
/// the boot after it (when the problem was found; the event's time).
pub fn unclean_event(cfg: &JournalConfig, boot: &BootRef, last: &JournalEntry, next_boot_start: &JournalEntry) -> Event {
    let found = next_boot_start.time();
    let died = last.time();
    let gap = (found - died).num_seconds().max(0);
    let msg: String = last.message.chars().take(120).collect();
    let id8: String = boot.boot_id.chars().take(8).collect();
    let local = died.with_timezone(&cfg.utc_offset).format("%H:%M:%S");
    Event {
        id: format!("ev-{}-junclean-{}", found.with_timezone(&cfg.utc_offset).format("%Y%m%d"), id8),
        ts: cfg.ts(found),
        level: Level::Fail,
        kind: EventKind::UncleanShutdown,
        title: "Unclean shutdown found at boot (journal ends without a shutdown)".into(),
        core: None,
        cpu: None,
        bank: None,
        bank_name: None,
        status: None,
        detail: format!(
            "Boot {id8} ended without systemd's shutdown sequence (no Reached target Shutdown / Journal stopped). Its last journal record is at {local} ({} before the next boot began): {msg:?}. A freeze, power loss, reset or hard power-off all look like this",
            human_gap(gap)
        ) + ".",
        profile: cfg.profile.at(died),
        source: SOURCE_SYSTEMD.into(),
    }
}

/// Where else hardware errors could be read from on this machine (informational; benchd does not read them yet).
pub fn alternative_sources(edac_dir: &std::path::Path, rasdaemon_db: &std::path::Path) -> Vec<String> {
    let mut v = Vec::new();
    if edac_dir.join("mc").is_dir() {
        v.push(format!("EDAC counters under {}/mc (ce_count/ue_count)", edac_dir.display()));
    }
    if rasdaemon_db.is_file() {
        v.push(format!("rasdaemon database {}", rasdaemon_db.display()));
    }
    v
}

/// Unix seconds to UTC (for `journalctl --since @secs` arithmetic).
pub fn utc_from_secs(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(secs, 0).single().unwrap_or(DateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(us: i64, mono: u64, msg: &str) -> JournalEntry {
        JournalEntry { realtime_us: us, mono_us: mono, boot_id: "6f2ba8b942ff408e87c45b8cc4258962".into(), ident: "kernel".into(), message: msg.into(), cursor: format!("c{mono}") }
    }

    fn cfg() -> JournalConfig {
        JournalConfig {
            utc_offset: FixedOffset::east_opt(7 * 3600).unwrap(),
            // CPUs 0..15 are cores 0..15, 16..31 their SMT siblings
            core_of_cpu: Arc::new(|c| Some(c % 16)),
            profile: ProfileTag::None,
        }
    }

    const T0: i64 = 1_795_524_900_000_000; // 2026-11-24 19:55:00 +07 (12:55:00 UTC)

    #[test]
    fn parses_journal_json_including_byte_array_messages() {
        let text = concat!(
            "-- No entries --\n",
            "{\"__REALTIME_TIMESTAMP\":\"1795524900000000\",\"__MONOTONIC_TIMESTAMP\":\"123\",\"_BOOT_ID\":\"abc\",\"SYSLOG_IDENTIFIER\":\"kernel\",\"MESSAGE\":\"hello\",\"__CURSOR\":\"s=1\"}\n",
            "{\"__REALTIME_TIMESTAMP\":\"1795524900000001\",\"MESSAGE\":[104,105,255]}\n",
            "{\"MESSAGE\":\"no timestamp\"}\n",
            "not json\n"
        );
        let v = parse_entries(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].message, "hello");
        assert_eq!(v[0].mono_us, 123);
        assert_eq!(v[0].cursor, "s=1");
        assert!(v[1].message.starts_with("hi"));
    }

    #[test]
    fn classifies_amd_status_line() {
        let l = classify_line("[Hardware Error]: CPU:2 (19:21:0) MC0_STATUS[-|CE|MiscV|-|AddrV|-|-|SyndV|-|-]: 0x9c204000000d0175").unwrap();
        assert_eq!(l, MceLine::AmdStatus { cpu: 2, bank: 0, status: 0x9c20_4000_000d_0175 });
        // with the mce: prefix some kernels add
        assert!(matches!(classify_line("mce: [Hardware Error]: CPU:11 (17:31:0) MC12_STATUS[Over|UE|MiscV|AddrV|PCC]: 0xbe00000000800400"), Some(MceLine::AmdStatus { cpu: 11, bank: 12, .. })));
    }

    #[test]
    fn classifies_generic_lines_and_headers() {
        assert_eq!(
            classify_line("mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 5: bea0000000000108"),
            Some(MceLine::Generic { cpu: 3, bank: 5, status: 0xbea0_0000_0000_0108, mcg_status: 0, exception: false })
        );
        assert_eq!(
            classify_line("mce: [Hardware Error]: CPU 0: Machine Check Exception: 4 Bank 0: be00000000800400"),
            Some(MceLine::Generic { cpu: 0, bank: 0, status: 0xbe00_0000_0080_0400, mcg_status: 4, exception: true })
        );
        assert_eq!(classify_line("[Hardware Error]: Corrected error, no action required."), Some(MceLine::Header(Severity::Corrected)));
        assert_eq!(classify_line("[Hardware Error]: Uncorrected, software restartable error."), Some(MceLine::Header(Severity::Uncorrected)));
        assert_eq!(classify_line("[Hardware Error]: Deferred error, no action required."), Some(MceLine::Header(Severity::Deferred)));
        assert_eq!(classify_line("[Hardware Error]: Error Addr: 0x000000012345678"), Some(MceLine::Detail("Error Addr: 0x000000012345678".into())));
        assert_eq!(classify_line("mce: [Hardware Error]: Machine check events logged"), None);
        assert_eq!(classify_line("nct6775: Found NCT6796D-S/NCT6799D-R or compatible chip at 0x2e:0x290"), None);
        assert!(matches!(classify_line("EDAC MC0: 2 CE on mc#0csrow#1channel#0 (csrow:1 channel:0 page:0x1)"), Some(MceLine::Edac { mc: 0, count: 2, corrected: true, .. })));
        assert!(matches!(classify_line("EDAC MC1: 1 UE memory read error on DIMM_A1"), Some(MceLine::Edac { corrected: false, .. })));
        assert_eq!(classify_line("EDAC MC: Ver: 3.0.0"), None);
        assert!(matches!(
            classify_line("NVRM: Xid (PCI:0000:01:00): 79, pid=1234, name=llama-server, GPU has fallen off the bus."),
            Some(MceLine::Xid { code: 79, ref pci, .. }) if pci == "0000:01:00"
        ));
        assert!(matches!(classify_line("NVRM: Xid (PCI:0000:01:00): 13, pid='<unknown>', name=<unknown>, Graphics Exception"), Some(MceLine::Xid { code: 13, .. })));
        assert_eq!(xid_meaning(79), (true, "GPU has fallen off the bus"));
        assert!(!xid_meaning(13).0, "Xid 13 is an application fault, a warning");
    }

    #[test]
    fn amd_corrected_machine_check_becomes_a_whea_corrected_event() {
        let lines = [
            "[Hardware Error]: Corrected error, no action required.",
            "[Hardware Error]: CPU:2 (19:21:0) MC0_STATUS[-|CE|MiscV|-|AddrV|-|-|SyndV|-|-]: 0x9c204000000d0175",
            "[Hardware Error]: Error Addr: 0x00000001234567c0",
            "[Hardware Error]: IPID: 0x001000b000000000",
            "[Hardware Error]: Load Store Unit Ext. Error Code: 0",
            "[Hardware Error]: cache level: L1, tx: DATA, mem-tx: DRD",
            "usb 1-2: new high-speed USB device number 9",
        ];
        let entries: Vec<JournalEntry> = lines.iter().enumerate().map(|(i, m)| entry(T0 + i as i64 * 10, 5_000_000 + i as u64, m)).collect();
        let ev = mce_events(cfg(), &entries);
        assert_eq!(ev.len(), 1, "{ev:?}");
        let e = &ev[0];
        assert_eq!(e.kind, EventKind::WheaCorrected);
        assert_eq!(e.level, Level::Warn);
        assert_eq!((e.cpu, e.core, e.bank), (Some(2), Some(2), Some(0)));
        assert_eq!(e.bank_name.as_deref(), Some("LS (load/store)"));
        assert_eq!(e.status.as_deref(), Some("0x9C204000000D0175"));
        assert_eq!(e.source, "journal/kernel");
        assert_eq!(e.ts, "2026-11-24T19:55:00+07:00");
        assert!(e.title.starts_with("Corrected machine check (core 2, bank 0 LS"), "{}", e.title);
        assert!(e.detail.contains("Error Addr: 0x00000001234567c0") && e.detail.contains("cache level: L1"), "{}", e.detail);
        assert!(e.id.starts_with("ev-20261124-jmce-6f2ba8b9-5000001"), "{}", e.id);
    }

    #[test]
    fn uncorrected_is_decided_by_the_status_uc_bit() {
        // UC (bit 61) set, header says nothing: fatal
        let e = mce_events(cfg(), &[entry(T0, 1, "[Hardware Error]: CPU:11 (17:31:0) MC12_STATUS[Over|UE|MiscV|AddrV|PCC]: 0xbe00000000800400")]);
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].kind, e[0].level), (EventKind::WheaFatal, Level::Fail));
        assert_eq!(e[0].core, Some(11));
        assert!(e[0].title.starts_with("Uncorrected machine check"));
        // a corrected-looking status with an "Uncorrected" header is still fatal (header is a second opinion)
        let e = mce_events(cfg(), &[entry(T0, 1, "[Hardware Error]: Uncorrected, software restartable error."), entry(T0, 2, "[Hardware Error]: CPU:1 (19:21:0) MC1_STATUS[-|CE|-|-|-|-|-|-|-|-]: 0x9c20400000000011")]);
        assert_eq!(e[0].kind, EventKind::WheaFatal);
        // generic Intel line, corrected (UC=0)
        let e = mce_events(cfg(), &[entry(T0, 1, "mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 5: 9020000000000108"), entry(T0, 2, "mce: [Hardware Error]: TSC 0 ADDR 1234 MISC 0")]);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].kind, EventKind::WheaCorrected);
        assert_eq!(e[0].bank_name, None, "generic lines carry no vendor, so no AMD bank name");
        assert!(e[0].detail.contains("TSC 0 ADDR 1234"));
    }

    #[test]
    fn a_header_does_not_leak_onto_a_later_unrelated_status() {
        let ev = mce_events(
            cfg(),
            &[
                entry(T0, 1, "[Hardware Error]: Uncorrected, software restartable error."),
                entry(T0, 2, "some other kernel line"),
                entry(T0, 3, "[Hardware Error]: CPU:1 (19:21:0) MC1_STATUS[-|CE|-|-|-|-|-|-|-|-]: 0x9c20400000000011"),
            ],
        );
        assert_eq!(ev[0].kind, EventKind::WheaCorrected);
    }

    #[test]
    fn two_machine_checks_back_to_back_are_two_events_and_edac_is_its_own_event() {
        let ev = mce_events(
            cfg(),
            &[
                entry(T0, 1, "[Hardware Error]: CPU:2 (19:21:0) MC0_STATUS[-|CE|-|-|-|-|-|-|-|-]: 0x9c20400000000011"),
                entry(T0, 2, "[Hardware Error]: CPU:3 (19:21:0) MC1_STATUS[-|CE|-|-|-|-|-|-|-|-]: 0x9c20400000000012"),
                entry(T0, 3, "EDAC MC0: 1 CE on mc#0csrow#1channel#0 (csrow:1 channel:0 page:0x1)"),
            ],
        );
        assert_eq!(ev.len(), 3);
        assert_eq!(ev[0].cpu, Some(2));
        assert_eq!(ev[1].cpu, Some(3));
        assert_eq!(ev[2].kind, EventKind::WheaCorrected);
        assert!(ev[2].title.contains("EDAC MC0"));
        let ids: std::collections::HashSet<_> = ev.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids.len(), 3, "ids are distinct");
    }

    #[test]
    fn serialised_event_matches_the_contract_shape() {
        let ev = mce_events(cfg(), &[entry(T0, 1, "[Hardware Error]: CPU:2 (19:21:0) MC0_STATUS[-|CE|-|-|-|-|-|-|-|-]: 0x9c20400000000011")]);
        let v = serde_json::to_value(&ev[0]).unwrap();
        assert_eq!(v["kind"], "whea_corrected");
        assert_eq!(v["level"], "warn");
        assert!(v.get("profile").is_some_and(|p| p.is_null()));
    }

    #[test]
    fn list_boots_text_is_parsed_oldest_first() {
        let t = "IDX BOOT ID                          FIRST ENTRY                 LAST ENTRY\n\
                 -2 ff9cc8b017b44181b8d53b7c8c746f9d Fri 2026-11-20 23:58:15 +07 Sat 2026-11-21 00:26:51 +07\n\
                 -1 a7ec03b61ff34921a90a79e88d8abe16 Tue 2026-11-24 08:58:25 +07 Tue 2026-11-24 19:55:32 +07\n\
                  0 6f2ba8b942ff408e87c45b8cc4258962 Thu 2026-12-03 19:33:09 +07 Thu 2026-12-03 15:02:35 +07\n";
        let b = parse_list_boots(t);
        assert_eq!(b.iter().map(|b| b.index).collect::<Vec<_>>(), vec![-2, -1, 0]);
        assert_eq!(b[1].boot_id, "a7ec03b61ff34921a90a79e88d8abe16");
        assert!(parse_list_boots("-- No entries --\n").is_empty());
    }

    fn sd(ident: &str, us: i64, msg: &str) -> JournalEntry {
        JournalEntry { ident: ident.into(), ..entry(us, 1, msg) }
    }

    #[test]
    fn clean_and_unclean_boot_ends() {
        let clean = [sd("systemd", T0, "Unmounted /tmp."), sd("systemd", T0 + 5, "Reached target Shutdown."), sd("systemd", T0 + 9, "Stopped Record System Boot/Shutdown in UTMP.")];
        assert_eq!(classify_boot_end(&clean), BootEnd::Clean);
        assert_eq!(classify_boot_end(&[sd("systemd-journald", T0, "Journal stopped")]), BootEnd::Clean);
        assert_eq!(classify_boot_end(&[sd("systemd", T0, "Reached target Reboot.")]), BootEnd::Clean);
        // a service that merely mentions shutdown is not a marker
        let freeze = [sd("dockerd", T0 + 20, "Daemon shutdown complete"), sd("systemd", T0 + 3, "Started Cleanup of Temporary Directories."), sd("kernel", T0 + 40, "wlan0: associated")];
        match classify_boot_end(&freeze) {
            BootEnd::Unclean { last } => assert_eq!(last.message, "wlan0: associated"),
            other => panic!("{other:?}"),
        }
        assert_eq!(classify_boot_end(&[]), BootEnd::Empty);
    }

    #[test]
    fn unclean_event_is_stamped_at_the_next_boot_and_names_the_last_record() {
        let boot = BootRef { index: -1, boot_id: "a7ec03b61ff34921a90a79e88d8abe16".into() };
        let last = sd("kernel", T0, "wlan0: associated");
        let next = sd("kernel", T0 + 95_000_000, "Linux version 6.18.65");
        let e = unclean_event(&cfg(), &boot, &last, &next);
        assert_eq!(e.kind, EventKind::UncleanShutdown);
        assert_eq!(e.level, Level::Fail);
        assert_eq!(e.ts, "2026-11-24T19:56:35+07:00");
        assert_eq!(e.id, "ev-20261124-junclean-a7ec03b6");
        assert_eq!(e.source, "journal/systemd");
        assert!(e.detail.contains("19:55:00") && e.detail.contains("95 s") && e.detail.contains("wlan0: associated"), "{}", e.detail);
    }

    #[test]
    fn alternative_sources_are_reported_only_when_present() {
        let d = std::env::temp_dir().join(format!("cb-edac-{}", std::process::id()));
        std::fs::create_dir_all(d.join("mc")).unwrap();
        let none = d.join("nodb");
        let v = alternative_sources(&d, &none);
        assert_eq!(v.len(), 1);
        assert!(v[0].contains("EDAC"));
        std::fs::remove_dir_all(&d).unwrap();
        assert!(alternative_sources(&d, &none).is_empty());
    }
}
