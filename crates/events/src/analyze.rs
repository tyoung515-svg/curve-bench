//! Turns event-log records into contract [`Event`]s.
//!
//! Single records are not enough: an unclean shutdown needs the 6008 that follows the Kernel-Power 41,
//! the resume before the crash, and the question "was this really a power-button press?". The
//! [`Analyzer`] therefore keeps a little state and works the same way for a batch (sorted records, then
//! [`Analyzer::flush`]) and for a live stream (records as they arrive, plus [`Analyzer::tick`]).
//!
//! Rules (from real incidents on this PC, see `docs/CONTRACTS.md`):
//! * unclean shutdown = Kernel-Power 41, normally with an EventLog 6008 a few seconds later; level `fail`
//! * a User32 1074 from winlogon on behalf of SYSTEM, then orderly 6006 / Kernel-Power 109, is a
//!   power-button press and produces NO event (it is recorded in the timeline only)
//! * when a crash follows an S3 resume, the detail says how many minutes after the resume it happened
//!   (the C8 freezes came 38 minutes after waking)
//! * WHEA twins (WHEA-Logger and Kernel-WHEA/Errors carry byte-identical CPER data) become one event
//! * decode only what the record contains: no guessing of cores from anything but the logical cpu/APIC

use crate::crumb::{CatchState, CrumbLog};
use crate::mca::{bank_name, McaStatus};
use crate::record::{hex_decode, parse_record, LogRecord, RecordError};
use crate::whea::{decode_cper, raw_fingerprint, CoreMap, Cper, CperSeverity};
use cb_types::{Event, EventKind, Level};
use chrono::{DateTime, Duration, FixedOffset, TimeZone, Utc};

pub const PROV_WHEA: &str = "Microsoft-Windows-WHEA-Logger";
pub const PROV_KWHEA: &str = "Microsoft-Windows-Kernel-WHEA";
pub const PROV_KPOWER: &str = "Microsoft-Windows-Kernel-Power";
pub const PROV_KGENERAL: &str = "Microsoft-Windows-Kernel-General";
pub const PROV_POWERTS: &str = "Microsoft-Windows-Power-Troubleshooter";
pub const PROV_EVENTLOG: &str = "EventLog";
pub const PROV_USER32: &str = "User32";

/// How the profile name is attached to events.
#[derive(Debug, Clone, Default)]
pub enum ProfileTag {
    #[default]
    None,
    /// Every event gets this name (the caller's "current profile").
    Fixed(String),
    /// `(effective from, name)`. An event gets the profile in effect at the time it describes; for an
    /// unclean shutdown that is the time the machine stopped, which is BEFORE the reboot that applied a new
    /// profile (the 20:13 C8 freeze is found on the boot that entered C9, and belongs to C8).
    Timeline(Vec<(DateTime<Utc>, String)>),
}

impl ProfileTag {
    pub fn at(&self, t: DateTime<Utc>) -> Option<String> {
        match self {
            ProfileTag::None => None,
            ProfileTag::Fixed(s) => Some(s.clone()),
            ProfileTag::Timeline(v) => v
                .iter()
                .filter(|(since, _)| *since <= t)
                .max_by_key(|(since, _)| *since)
                .map(|(_, n)| n.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnalyzerConfig {
    /// Offset used for `Event.ts` and ids (the PC's local offset; events are rendered in local time).
    pub utc_offset: FixedOffset,
    pub core_map: CoreMap,
    pub profile: ProfileTag,
    /// Catch-test crumb logs for correlation. `None` = not supplied (nothing is claimed either way);
    /// `Some(vec![])` = supplied and empty ("no catch test was running" may be said).
    pub crumbs: Option<Vec<CrumbLog>>,
    /// How far back from a crash to look for WHEA records.
    pub whea_lookback: Duration,
}

impl Default for AnalyzerConfig {
    fn default() -> Self {
        AnalyzerConfig {
            utc_offset: *chrono::Local::now().offset(),
            core_map: CoreMap::default(),
            profile: ProfileTag::None,
            crumbs: None,
            whea_lookback: Duration::minutes(30),
        }
    }
}

impl AnalyzerConfig {
    /// Fixed offset, no local-time lookup (what tests and servers want).
    pub fn with_offset_secs(secs: i32) -> Self {
        AnalyzerConfig {
            utc_offset: FixedOffset::east_opt(secs).expect("offset in range"),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineKind {
    Boot,
    Sleep,
    Resume,
    ShutdownRequested,
    ShutdownComplete,
}

/// Context that is not an [`Event`] (the contract has no kind for it) but explains the ones that are.
#[derive(Debug, Clone)]
pub struct TimelineItem {
    pub time: DateTime<Utc>,
    pub kind: TimelineKind,
    /// Only meaningful for shutdown items: winlogon/SYSTEM request (+ orderly completion for `ShutdownComplete`).
    pub power_button: bool,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub events: Vec<Event>,
    pub timeline: Vec<TimelineItem>,
    pub records: usize,
}

#[derive(Debug, Clone)]
struct ShutdownReq {
    time: DateTime<Utc>,
    power_button: bool,
    text: String,
}

#[derive(Debug, Clone, Default)]
struct BootCtx {
    boot_start: Option<DateTime<Utc>>,
    /// EventLog 6005 time: the Event Log service started (its 6008 heartbeat starts from here).
    eventlog_start: Option<DateTime<Utc>>,
    last_sleep: Option<DateTime<Utc>>,
    last_resume: Option<DateTime<Utc>>,
    shutdown_req: Option<ShutdownReq>,
    shutdown_done: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct PendingWhea {
    event: Event,
    fp: Option<u64>,
    core: Option<u32>,
    time: DateTime<Utc>,
    release_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct SeenWhea {
    fp: Option<u64>,
    time: DateTime<Utc>,
    core: Option<u32>,
}

#[derive(Debug, Clone)]
struct PendingUnclean {
    kp41: Option<LogRecord>,
    e6008: Option<LogRecord>,
    first: DateTime<Utc>,
    ctx: BootCtx,
}

const WHEA_TWIN_WINDOW: i64 = 10; // seconds: identical raw data this close is the same error
const WHEA_HOLD: i64 = 5; // seconds a Kernel-WHEA/Errors record waits for its WHEA-Logger twin
const UNCLEAN_HOLD: i64 = 120; // seconds a KP41 waits for its 6008 (observed gap: 8 s)
const MAX_KEEP: usize = 512;

pub struct Analyzer {
    cfg: AnalyzerConfig,
    cur: BootCtx,
    prev: BootCtx,
    first_time: Option<DateTime<Utc>>,
    whea_seen: Vec<SeenWhea>,
    pending_whea: Vec<PendingWhea>,
    pending_unclean: Vec<PendingUnclean>,
    timeline: Vec<TimelineItem>,
}

fn keep_last<T>(v: &mut Vec<T>) {
    if v.len() > MAX_KEEP {
        let drop = v.len() - MAX_KEEP;
        v.drain(0..drop);
    }
}

fn mins(d: Duration) -> i64 {
    (d.num_seconds() + 30).div_euclid(60)
}

/// `SYSTEMTIME` (16 bytes) as UTC.
fn systemtime_utc(b: &[u8]) -> Option<DateTime<Utc>> {
    let w = |i: usize| -> Option<u32> {
        Some(u32::from(u16::from_le_bytes(
            b.get(i * 2..i * 2 + 2)?.try_into().ok()?,
        )))
    };
    Utc.with_ymd_and_hms(w(0)? as i32, w(1)?, w(3)?, w(4)?, w(5)?, w(6)?)
        .single()
        .map(|t| t + Duration::milliseconds(i64::from(w(7).unwrap_or(0))))
}

impl Analyzer {
    pub fn new(cfg: AnalyzerConfig) -> Self {
        Analyzer {
            cfg,
            cur: BootCtx::default(),
            prev: BootCtx::default(),
            first_time: None,
            whea_seen: vec![],
            pending_whea: vec![],
            pending_unclean: vec![],
            timeline: vec![],
        }
    }

    pub fn config(&self) -> &AnalyzerConfig {
        &self.cfg
    }

    /// The caller's current profile changed (events from now on get the new name).
    pub fn set_profile(&mut self, p: ProfileTag) {
        self.cfg.profile = p;
    }

    pub fn timeline(&self) -> &[TimelineItem] {
        &self.timeline
    }

    fn ts(&self, t: DateTime<Utc>) -> String {
        t.with_timezone(&self.cfg.utc_offset)
            .format("%Y-%m-%dT%H:%M:%S%:z")
            .to_string()
    }

    fn hms(&self, t: DateTime<Utc>) -> String {
        t.with_timezone(&self.cfg.utc_offset)
            .format("%H:%M:%S")
            .to_string()
    }

    fn event_id(&self, t: DateTime<Utc>, tag: &str, record_id: u64) -> String {
        format!(
            "ev-{}-{}-{}",
            t.with_timezone(&self.cfg.utc_offset).format("%Y%m%d"),
            tag,
            record_id
        )
    }

    fn note(&mut self, time: DateTime<Utc>, kind: TimelineKind, power_button: bool, text: String) {
        self.timeline.push(TimelineItem {
            time,
            kind,
            power_button,
            text,
        });
        keep_last(&mut self.timeline);
    }

    /// Feed one record (any order within a few seconds; keep records roughly chronological).
    /// Returns events that are ready now.
    pub fn push(&mut self, rec: &LogRecord) -> Vec<Event> {
        let mut out = Vec::new();
        self.first_time = Some(self.first_time.map_or(rec.time, |f| f.min(rec.time)));
        self.release_due(rec.time, &mut out);

        let id = rec.event_id;
        match (rec.provider.as_str(), id) {
            (PROV_WHEA, _) | (PROV_KWHEA, 20) => self.on_whea(rec, &mut out),
            (PROV_KGENERAL, 12) => {
                let start = rec.named_time("StartTime").unwrap_or(rec.time);
                self.prev = std::mem::take(&mut self.cur);
                self.cur.boot_start = Some(start);
                let text = format!("Boot at {}", self.hms(start));
                self.note(start, TimelineKind::Boot, false, text);
            }
            (PROV_EVENTLOG, 6005) => self.cur.eventlog_start = Some(rec.time),
            (PROV_KPOWER, 42) => {
                self.cur.last_sleep = Some(rec.time);
                let text = format!("Entering sleep at {}", self.hms(rec.time));
                self.note(rec.time, TimelineKind::Sleep, false, text);
            }
            (PROV_POWERTS, 1) => {
                let wake = rec.named_time("WakeTime").unwrap_or(rec.time);
                self.cur.last_resume = Some(wake);
                let src = rec
                    .named("WakeSourceText")
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(" (wake source: {s})"))
                    .unwrap_or_default();
                let text = format!("Resumed from sleep at {}{}", self.hms(wake), src);
                self.note(wake, TimelineKind::Resume, false, text);
            }
            (PROV_KGENERAL, 1)
                // System time changed because of a resume (Reason 2). Power-Troubleshooter 1 gives the
                // exact wake time and wins if it shows up; this only fills in when it is missing.
                if rec.named_u64("Reason") == Some(2) && self.cur.last_sleep > self.cur.last_resume
                => {
                    self.cur.last_resume = rec.named_time("NewTime").or(Some(rec.time));
                }
            (PROV_USER32, 1074) => self.on_1074(rec),
            (PROV_EVENTLOG, 6006) | (PROV_KPOWER, 109) | (PROV_KGENERAL, 13) => {
                self.on_orderly(rec)
            }
            (PROV_KPOWER, 41) => self.on_unclean(rec, true, &mut out),
            (PROV_EVENTLOG, 6008) => self.on_unclean(rec, false, &mut out),
            _ => {}
        }
        out
    }

    /// Release anything that has waited long enough, using `now` as the clock (live use).
    pub fn tick(&mut self, now: DateTime<Utc>) -> Vec<Event> {
        let mut out = Vec::new();
        self.release_due(now, &mut out);
        out
    }

    /// Release everything still pending (end of a batch, or shutdown of the watcher).
    pub fn flush(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        self.release_due(DateTime::<Utc>::MAX_UTC, &mut out);
        out
    }

    fn release_due(&mut self, now: DateTime<Utc>, out: &mut Vec<Event>) {
        let (due, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_whea)
            .into_iter()
            .partition(|p| p.release_at <= now);
        self.pending_whea = keep;
        for p in due {
            self.whea_seen.push(SeenWhea {
                fp: p.fp,
                time: p.time,
                core: p.core,
            });
            keep_last(&mut self.whea_seen);
            out.push(p.event);
        }
        let (due, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_unclean)
            .into_iter()
            .partition(|p| p.first + Duration::seconds(UNCLEAN_HOLD) <= now);
        self.pending_unclean = keep;
        for p in due {
            let ev = self.build_unclean(&p);
            out.push(ev);
        }
    }

    // ---------- WHEA ----------

    fn on_whea(&mut self, rec: &LogRecord, out: &mut Vec<Event>) {
        let raw = rec.named("RawData").and_then(hex_decode);
        let fp = raw.as_deref().map(raw_fingerprint);
        let cper = raw.as_deref().map(decode_cper);
        let from_errors = rec.provider == PROV_KWHEA;
        let (event, core) = self.build_whea(rec, cper.as_ref());

        let twin = |s: &SeenWhea| {
            fp.is_some()
                && s.fp == fp
                && (s.time - rec.time).num_seconds().abs() <= WHEA_TWIN_WINDOW
        };
        if self.whea_seen.iter().any(twin) {
            return; // twin already reported
        }
        if from_errors {
            // wait briefly: the WHEA-Logger version carries the nicer title and arrives about a second later
            self.pending_whea.push(PendingWhea {
                event,
                fp,
                core,
                time: rec.time,
                release_at: rec.time + Duration::seconds(WHEA_HOLD),
            });
        } else {
            if let Some(i) = self.pending_whea.iter().position(|p| {
                fp.is_some()
                    && p.fp == fp
                    && (p.time - rec.time).num_seconds().abs() <= WHEA_TWIN_WINDOW
            }) {
                self.pending_whea.remove(i);
            }
            self.whea_seen.push(SeenWhea {
                fp,
                time: rec.time,
                core,
            });
            keep_last(&mut self.whea_seen);
            out.push(event);
        }
    }

    fn build_whea(
        &self,
        rec: &LogRecord,
        cper: Option<&Result<Cper, crate::whea::WheaError>>,
    ) -> (Event, Option<u32>) {
        let label = if rec.provider == PROV_KWHEA {
            "Kernel-WHEA"
        } else {
            "WHEA"
        };
        let decoded = cper.and_then(|c| c.as_ref().ok());
        let mca = decoded.and_then(|c| c.mca.as_ref());
        let status = mca.map(|m| McaStatus(m.status));

        let fatal_id = matches!(rec.event_id, 1 | 18);
        let uncorrected = status.is_some_and(|s| s.uncorrected());
        let sev = decoded.map(|c| c.severity);
        let (kind, level, wording) = if fatal_id || matches!(sev, Some(CperSeverity::Fatal)) {
            (EventKind::WheaFatal, Level::Fail, "Fatal")
        } else if matches!(sev, Some(CperSeverity::Recoverable)) || uncorrected {
            (EventKind::WheaFatal, Level::Fail, "Uncorrected")
        } else if matches!(sev, Some(CperSeverity::Informational)) {
            (EventKind::WheaCorrected, Level::Ok, "Informational")
        } else {
            (EventKind::WheaCorrected, Level::Warn, "Corrected")
        };
        let what = if mca.is_some() {
            "machine check"
        } else {
            "hardware error"
        };
        let title = format!("{wording} {what} ({label} {})", rec.event_id);

        let mut parts: Vec<String> = Vec::new();
        let mut core = None;
        let mut cpu = None;
        let mut bank = None;
        let mut bname = None;
        let mut status_txt = None;
        if let (Some(m), Some(s)) = (mca, status) {
            parts.push(s.describe());
            cpu = Some(m.cpu);
            bank = Some(m.bank);
            bname = bank_name(m.bank).map(str::to_string);
            status_txt = Some(format!("0x{:016X}", m.status));
            let c = self.cfg.core_map.core_of_cpu(m.cpu);
            core = Some(c);
            let mut loc = format!("Logical cpu {} = core {}", m.cpu, c);
            if let Some(a) = decoded.and_then(|d| d.apic_id) {
                loc.push_str(&format!(", APIC {a}"));
                let ac = self.cfg.core_map.core_of_apic(a);
                if ac != c {
                    loc.push_str(&format!(
                        " (APIC id maps to core {ac}, using the cpu number)"
                    ));
                }
            }
            parts.push(loc);
        } else {
            match cper {
                None => parts.push(
                    "No raw data in the record; classified from the event id only".to_string(),
                ),
                Some(Err(e)) => parts.push(format!(
                    "Raw data not decodable ({e}); classified from the event id only"
                )),
                Some(Ok(c)) if c.truncated => parts
                    .push("CPER record is truncated; no machine-check section found".to_string()),
                Some(Ok(_)) => parts
                    .push("No machine-check section in the record (not a core error)".to_string()),
            }
        }
        if let Some(b) = self
            .cur
            .boot_start
            .filter(|b| *b <= rec.time && rec.time - *b < Duration::hours(24))
        {
            parts.push(format!(
                "{} min after boot ({})",
                mins(rec.time - b),
                self.hms(b)
            ));
        }
        if let Some(r) = self
            .cur
            .last_resume
            .filter(|r| *r <= rec.time && rec.time - *r < Duration::hours(6))
        {
            if self.cur.boot_start.is_none_or(|b| r > b) {
                parts.push(format!(
                    "{} min after resume from sleep ({})",
                    mins(rec.time - r),
                    self.hms(r)
                ));
            }
        }
        let tag = if rec.provider == PROV_KWHEA {
            "kwhea"
        } else {
            "whea"
        };
        let source = if rec.channel.is_empty() {
            format!("System/{}", rec.short_provider())
        } else {
            format!("{}/{}", rec.channel, rec.short_provider())
        };
        let ev = Event {
            id: self.event_id(rec.time, tag, rec.record_id),
            ts: self.ts(rec.time),
            level,
            kind,
            title,
            core,
            cpu,
            bank,
            bank_name: bname,
            status: status_txt,
            detail: parts.join(". ") + ".",
            profile: self.cfg.profile.at(rec.time),
            source,
        };
        (ev, core)
    }

    // ---------- shutdowns ----------

    fn on_1074(&mut self, rec: &LogRecord) {
        let get = |n: &str, i: usize| {
            rec.named(n)
                .or_else(|| rec.nth(i))
                .unwrap_or("")
                .to_string()
        };
        let process = get("param1", 0);
        let action = get("param5", 4);
        let user = get("param7", 6);
        let winlogon_system = process.to_ascii_lowercase().contains("winlogon.exe")
            && user.eq_ignore_ascii_case("NT AUTHORITY\\SYSTEM")
            && action.eq_ignore_ascii_case("power off");
        let text = format!("Shutdown requested ({action}) by {process} for {user}");
        self.cur.shutdown_req = Some(ShutdownReq {
            time: rec.time,
            power_button: winlogon_system,
            text: text.clone(),
        });
        self.cur.shutdown_done = None;
        let mut text = text;
        if let Some(note) = self.catch_note(rec.time) {
            text.push_str(&format!(". {note}"));
        }
        self.note(
            rec.time,
            TimelineKind::ShutdownRequested,
            winlogon_system,
            text,
        );
    }

    fn on_orderly(&mut self, rec: &LogRecord) {
        if self.cur.shutdown_done.is_none() {
            self.cur.shutdown_done = Some(rec.time);
            let power_button = self
                .cur
                .shutdown_req
                .as_ref()
                .is_some_and(|r| r.power_button);
            let how = match (self.cur.shutdown_req.as_ref(), power_button) {
                (Some(_), true) => {
                    "power-button press (winlogon on behalf of SYSTEM), orderly".to_string()
                }
                (Some(r), false) => format!("orderly, {}", r.text),
                (None, _) => "orderly, no 1074 record seen".to_string(),
            };
            let text = format!(
                "Shutdown completed at {} ({}): {how}",
                self.hms(rec.time),
                rec.short_provider()
            );
            self.note(rec.time, TimelineKind::ShutdownComplete, power_button, text);
        }
    }

    /// If a catch test was mid-run at `t`, say which core was under test.
    fn catch_note(&self, t: DateTime<Utc>) -> Option<String> {
        let logs = self.cfg.crumbs.as_ref()?;
        logs.iter()
            .find_map(|l| match l.state_at(t, Duration::seconds(5)) {
                CatchState::Running(c) => Some(format!(
                    "Catch test (profile {}) was mid-run, last breadcrumb {} {}",
                    l.profile,
                    self.hms(c.time),
                    c.text.split(" vid=").next().unwrap_or(&c.text)
                )),
                CatchState::NotRunning => None,
            })
    }

    fn on_unclean(&mut self, rec: &LogRecord, is_kp41: bool, out: &mut Vec<Event>) {
        let window = UNCLEAN_HOLD;
        let slot_free = |p: &PendingUnclean| {
            (if is_kp41 {
                p.kp41.is_none()
            } else {
                p.e6008.is_none()
            }) && (rec.time - p.first).num_seconds().abs() <= window
        };
        if let Some(i) = self.pending_unclean.iter().position(slot_free) {
            let mut done = self.pending_unclean.remove(i);
            if is_kp41 {
                done.kp41 = Some(rec.clone());
            } else {
                done.e6008 = Some(rec.clone());
            }
            // both halves are in: nothing more to wait for
            let ev = self.build_unclean(&done);
            out.push(ev);
            return;
        }
        let (kp41, e6008) = if is_kp41 {
            (Some(rec.clone()), None)
        } else {
            (None, Some(rec.clone()))
        };
        self.pending_unclean.push(PendingUnclean {
            kp41,
            e6008,
            first: rec.time,
            ctx: self.prev.clone(),
        });
    }

    fn build_unclean(&self, p: &PendingUnclean) -> Event {
        let anchor = p
            .kp41
            .as_ref()
            .or(p.e6008.as_ref())
            .expect("pending has at least one record");
        let found_at = anchor.time;
        let prev_shutdown = p
            .e6008
            .as_ref()
            .and_then(|r| r.binary.as_deref())
            .and_then(|b| b.get(16..32))
            .and_then(systemtime_utc);
        // the moment the machine was last known alive; fall back to the record time
        let alive_at = prev_shutdown.unwrap_or(found_at);
        let ctx = &p.ctx;

        let mut parts: Vec<String> = Vec::new();
        match (p.e6008.as_ref(), prev_shutdown) {
            (Some(_), Some(t)) => parts.push(format!(
                "Previous shutdown {} unexpected (6008)",
                self.hms(t)
            )),
            (Some(_), None) => {
                parts.push("Previous shutdown unexpected (6008, time not readable)".to_string())
            }
            (None, _) => {
                parts.push("No 6008 record seen, so the last-alive time is unknown".to_string())
            }
        }
        let mut core = None;
        if let Some(k) = p.kp41.as_ref() {
            match k.named_u64("BugcheckCode") {
                Some(0) | None => parts.push("Bugcheck 0 (no stop code recorded)".to_string()),
                Some(c) => {
                    let ps: Vec<String> = (1..=4)
                        .filter_map(|i| {
                            k.named(&format!("BugcheckParameter{i}"))
                                .map(str::to_string)
                        })
                        .collect();
                    parts.push(format!("Bugcheck 0x{c:X} (parameters {})", ps.join(", ")));
                }
            }
            if k.named_u64("PowerButtonTimestamp").is_some_and(|v| v != 0) {
                parts.push("Power button was pressed (PowerButtonTimestamp set)".to_string());
            }
            if k.named("LongPowerButtonPressDetected")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                parts.push("Long power-button press detected (forced off)".to_string());
            }
            if k.named_u64("SleepInProgress").is_some_and(|v| v != 0) {
                parts.push("Crash happened during a sleep transition".to_string());
            }
        }
        if let Some(req) = ctx
            .shutdown_req
            .as_ref()
            .filter(|r| ctx.shutdown_done.is_none() && r.time <= alive_at + Duration::minutes(1))
        {
            parts.push(format!(
                "A shutdown had been requested at {} (1074) but never completed (no 6006)",
                self.hms(req.time)
            ));
        }
        // The 6008 time is the Event Log heartbeat. On the first C8 freeze it never moved after the service
        // started (13:03:15, the 6005 time), so it says nothing about when the machine really stopped.
        let stale = prev_shutdown
            .zip(ctx.eventlog_start)
            .is_some_and(|(a, b)| (a - b).num_seconds().abs() <= 5);
        let (whea_from, whea_to, crumb_lo, crumb_hi);
        if stale {
            parts.push(
                "The 6008 time is the moment the Event Log service started on that boot, not a last-alive time, so how long the machine ran before it stopped is not recorded"
                    .to_string(),
            );
            whea_from = ctx.boot_start.unwrap_or(found_at - self.cfg.whea_lookback);
            whea_to = found_at;
            crumb_lo = whea_from;
            crumb_hi = found_at;
        } else {
            // timing: after resume if the crash follows an S3 wake, else after boot
            let resume = ctx
                .last_resume
                .filter(|r| *r <= alive_at && ctx.boot_start.is_none_or(|b| *r > b));
            match (resume, ctx.boot_start.filter(|b| *b <= alive_at)) {
                (Some(r), _) => parts.push(format!(
                    "{} min after resume from sleep (resume at {})",
                    mins(alive_at - r),
                    self.hms(r)
                )),
                (None, Some(b)) => parts.push(format!(
                    "{} min after boot (boot at {})",
                    mins(alive_at - b),
                    self.hms(b)
                )),
                (None, None) => {}
            }
            whea_from = alive_at - self.cfg.whea_lookback;
            whea_to = alive_at + Duration::minutes(2);
            crumb_lo = alive_at - Duration::seconds(5);
            crumb_hi = alive_at;
        }
        // WHEA correlation, only as far as the supplied log window reaches
        let near: Vec<&SeenWhea> = self
            .whea_seen
            .iter()
            .filter(|w| w.time >= whea_from && w.time <= whea_to)
            .collect();
        let span = if stale {
            format!("since the boot at {}", self.hms(whea_from))
        } else {
            format!("in the {} min before", self.cfg.whea_lookback.num_minutes())
        };
        if !near.is_empty() {
            let mut cores: Vec<u32> = near.iter().filter_map(|w| w.core).collect();
            cores.sort_unstable();
            cores.dedup();
            let cores = if cores.is_empty() {
                String::new()
            } else {
                format!(
                    ", core {}",
                    cores
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join("/")
                )
            };
            parts.push(format!("{} WHEA record(s) {span}{cores}", near.len()));
        } else if self.first_time.is_some_and(|f| f > whea_from) {
            parts.push(format!(
                "No WHEA records seen (the log window only starts at {})",
                self.hms(self.first_time.unwrap())
            ));
        } else {
            parts.push(format!("No WHEA records {span}"));
        }
        // catch-test correlation
        if let Some(logs) = self.cfg.crumbs.as_ref() {
            let hit = logs
                .iter()
                .find(|l| l.unfinished_within(crumb_lo, crumb_hi));
            match hit.and_then(|l| l.last.as_ref().map(|c| (l, c))) {
                Some((l, c)) => {
                    core = c.core;
                    let who = c.core.map(|n| format!(", so core {n} was under test (one freeze is a hint, not a finding)")).unwrap_or_default();
                    parts.push(format!(
                        "Catch test (profile {}) was running: last breadcrumb {} {}{}",
                        l.profile,
                        self.hms(c.time),
                        c.text.split(" vid=").next().unwrap_or(&c.text),
                        who
                    ));
                }
                None => parts.push(format!(
                    "No catch test was running (checked {} crumb log(s))",
                    logs.len()
                )),
            }
        }

        let via = if p.kp41.is_some() {
            "Kernel-Power 41"
        } else {
            "EventLog 6008"
        };
        let (tag, rid) = match p.kp41.as_ref() {
            Some(k) => ("kp41", k.record_id),
            None => ("x6008", anchor.record_id),
        };
        Event {
            id: self.event_id(found_at, tag, rid),
            ts: self.ts(found_at),
            level: Level::Fail,
            kind: EventKind::UncleanShutdown,
            title: format!("Unclean shutdown found at boot ({via})"),
            core,
            cpu: None,
            bank: None,
            bank_name: None,
            status: None,
            detail: parts.join(". ") + ".",
            // the profile that was running when the machine stopped, not the one entered at this boot
            profile: self.cfg.profile.at(if stale { crumb_lo } else { alive_at }),
            source: format!("{}/{}", anchor.channel_or_system(), anchor.short_provider()),
        }
    }
}

impl LogRecord {
    fn channel_or_system(&self) -> &str {
        if self.channel.is_empty() {
            "System"
        } else {
            &self.channel
        }
    }
}

/// Parse and analyse a batch of event XML strings (any order). Unparsable records are returned in `errors`.
pub fn analyze_xml(cfg: AnalyzerConfig, xmls: &[&str]) -> (Analysis, Vec<RecordError>) {
    let mut errors = Vec::new();
    let mut recs: Vec<LogRecord> = Vec::new();
    for x in xmls {
        match parse_record(x) {
            Ok(r) => recs.push(r),
            Err(e) => errors.push(e),
        }
    }
    (analyze_records(cfg, recs), errors)
}

pub fn analyze_records(cfg: AnalyzerConfig, mut recs: Vec<LogRecord>) -> Analysis {
    recs.sort_by_key(|r| (r.time, r.record_id));
    let n = recs.len();
    let mut a = Analyzer::new(cfg);
    let mut events = Vec::new();
    for r in &recs {
        events.extend(a.push(r));
    }
    events.extend(a.flush());
    events.sort_by(|x, y| x.ts.cmp(&y.ts).then_with(|| x.id.cmp(&y.id)));
    Analysis {
        events,
        timeline: a.timeline().to_vec(),
        records: n,
    }
}

/// One record in, at most one event out, with default settings. WHEA records and a lone Kernel-Power 41
/// give an event; anything that needs context (resume, power button) or is not an error gives `None`.
pub fn parse_event_xml(xml: &str) -> Option<Event> {
    parse_event_xml_with(xml, AnalyzerConfig::default())
}

pub fn parse_event_xml_with(xml: &str, cfg: AnalyzerConfig) -> Option<Event> {
    let rec = parse_record(xml).ok()?;
    let mut a = Analyzer::new(cfg);
    let mut evs = a.push(&rec);
    evs.extend(a.flush());
    evs.into_iter().next()
}

#[cfg(test)]
#[path = "analyze_tests.rs"]
mod tests;
