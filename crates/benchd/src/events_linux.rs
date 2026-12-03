//! The Linux [`EventSource`]: machine-check errors and unclean shutdowns read from the systemd journal with `journalctl`.
//! The parsing is `cb_events::journal` (pure, tested on sample lines); this file runs `journalctl`, keeps the state and
//! fits the same contract as the Windows source in `events_real`:
//!
//! * `events.list`: a fresh read every call (kernel records of the wanted boots, plus the previous boots' endings).
//! * `events.new`: one thread polls `journalctl --after-cursor` every [`POLL`]. At start it reads the last
//!   [`STARTUP_LOOKBACK_DAYS`] days into the ledger (idempotent: event ids are stable per journal record) without
//!   announcing them; afterwards each event is stored and handed to the sink. Ids already announced are not repeated.
//! * Profile tag: the profile in effect at the event's time, from the ledger's profile rows (as on Windows).
//! * `boot`: `current` / `previous` come from `journalctl --list-boots`. An `unclean_shutdown` is stamped when it was found
//!   (the first record of the next boot) and counts with the boot that died, like on Windows.
//! * Not covered: a previous boot only exists in the journal when journald storage is persistent (`/var/log/journal`).
//!   With volatile storage there is no previous boot to judge, which is reported (not as "no crashes").
//!   rasdaemon's database and `/sys/devices/system/edac` are alternative sources that are only detected and logged.
//!
//! Reading the journal needs root or the `systemd-journal` group; benchd runs as root.

use crate::backends::*;
use crate::ledger_real::CbLedger;
use cb_events::analyze::ProfileTag;
use cb_events::journal::{self, BootEnd, BootRef, CoreOfCpu, JournalConfig, JournalEntry, MceAssembler};
use cb_types::Event;
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, Utc};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const STARTUP_LOOKBACK_DAYS: i64 = 14;
/// Seconds between live polls of the journal.
const POLL: Duration = Duration::from_secs(5);
const PROFILE_REFRESH: Duration = Duration::from_secs(5);
/// Previous boots examined for unclean endings in one list (the newest ones).
const MAX_BOOTS: usize = 30;
/// Records read from the end of a boot to judge how it ended (the shutdown markers are among the last few dozen).
const BOOT_TAIL: usize = 400;
const ANNOUNCED_MEMORY: usize = 4096;

/// Runs `journalctl` (or a test double). `args` excludes the program name; the runner adds `--no-pager`.
pub trait JournalRunner: Send + Sync {
    fn run(&self, args: &[String]) -> Result<String, String>;
}

pub struct Journalctl;

impl JournalRunner for Journalctl {
    fn run(&self, args: &[String]) -> Result<String, String> {
        let out = std::process::Command::new("journalctl")
            .arg("--no-pager")
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    "journalctl was not found (the Linux event source needs systemd)".to_string()
                } else {
                    format!("cannot run journalctl: {e}")
                }
            })?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            let hint = if err.contains("ermission") || err.contains("not seeing messages") {
                " (reading the journal needs root or the systemd-journal group)"
            } else {
                ""
            };
            return Err(format!("journalctl {} failed ({}): {err}{hint}", args.join(" "), out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

fn a(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// What an unclean-shutdown check found for one boot, kept for the life of the process (a finished boot never changes).
#[derive(Clone)]
enum Ended {
    Clean,
    Unclean(Box<JournalEntry>),
    Unknown,
}

struct Inner {
    runner: Arc<dyn JournalRunner>,
    ledger: Option<Arc<CbLedger>>,
    core_of_cpu: CoreOfCpu,
    offset: Option<FixedOffset>,
    lookback: ChronoDuration,
    poll: Duration,
    stop: AtomicBool,
    ended: Mutex<HashMap<String, Ended>>,
    first_entry: Mutex<HashMap<String, JournalEntry>>,
    /// What the status lamp shows: set by the watch thread.
    health: Mutex<EventsHealth>,
}

impl Inner {
    fn set_health(&self, h: EventsHealth) {
        *self.health.lock().unwrap_or_else(|e| e.into_inner()) = h;
    }
}

impl Inner {
    fn profile_tag(&self) -> ProfileTag {
        let Some(ledger) = &self.ledger else { return ProfileTag::None };
        match ledger.profile_timeline() {
            Ok(t) if !t.is_empty() => ProfileTag::Timeline(t),
            Ok(_) => ProfileTag::None,
            Err(e) => {
                log_warn!("events: cannot read the profile timeline from the ledger, events get no profile tag: {e}");
                ProfileTag::None
            }
        }
    }

    fn config(&self) -> JournalConfig {
        JournalConfig {
            utc_offset: self.offset.unwrap_or_else(|| *chrono::Local::now().offset()),
            core_of_cpu: self.core_of_cpu.clone(),
            profile: self.profile_tag(),
        }
    }

    fn persist(&self, e: &Event) {
        if let Some(l) = &self.ledger {
            if let Err(err) = l.append_event_if_new(e) {
                log_warn!("events: could not store {} in the ledger: {err}", e.id);
            }
        }
    }

    fn sleep_unless_stopped(&self, d: Duration) {
        let end = Instant::now() + d;
        while !self.stop.load(Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50).min(d));
        }
    }

    fn boots(&self) -> Result<Vec<BootRef>, String> {
        Ok(journal::parse_list_boots(&self.runner.run(&a(&["--list-boots"]))?))
    }

    /// Kernel records, oldest first. `boot`: a boot id; `since`: unix seconds.
    fn kernel_entries(&self, boot: Option<&str>, since: Option<i64>) -> Result<Vec<JournalEntry>, String> {
        let mut args = a(&["-o", "json", "_TRANSPORT=kernel"]);
        if let Some(b) = boot {
            args.push(format!("--boot={b}"));
        }
        if let Some(s) = since {
            args.push(format!("--since=@{}", s.max(0)));
        }
        Ok(journal::parse_entries(&self.runner.run(&args)?))
    }

    /// The first record of a boot (cached).
    fn first_of(&self, boot_id: &str) -> Result<Option<JournalEntry>, String> {
        if let Some(e) = self.first_entry.lock().unwrap().get(boot_id) {
            return Ok(Some(e.clone()));
        }
        let out = self.runner.run(&a(&["-o", "json", &format!("--boot={boot_id}"), "--lines=+1"]))?;
        let e = journal::parse_entries(&out).into_iter().next();
        if let Some(e) = &e {
            self.first_entry.lock().unwrap().insert(boot_id.to_string(), e.clone());
        }
        Ok(e)
    }

    /// How a previous boot ended (cached).
    fn ended(&self, boot_id: &str) -> Ended {
        if let Some(e) = self.ended.lock().unwrap().get(boot_id) {
            return e.clone();
        }
        let r = self.runner.run(&a(&["-o", "json", &format!("--boot={boot_id}"), "--reverse", &format!("--lines={BOOT_TAIL}")]));
        let ended = match r {
            Ok(text) => match journal::classify_boot_end(&journal::parse_entries(&text)) {
                BootEnd::Clean => Ended::Clean,
                BootEnd::Unclean { last } => Ended::Unclean(Box::new(last)),
                BootEnd::Empty => Ended::Unknown,
            },
            Err(e) => {
                log_warn!("events: cannot read the end of boot {boot_id}: {e}");
                return Ended::Unknown; // not cached: try again next time
            }
        };
        self.ended.lock().unwrap().insert(boot_id.to_string(), ended.clone());
        ended
    }

    /// Unclean endings among `boots[idx]` (each one is found at `boots[idx + 1]`'s start).
    fn unclean_events(&self, boots: &[BootRef], idxs: std::ops::Range<usize>, cfg: &JournalConfig) -> Vec<Event> {
        let mut out = Vec::new();
        for i in idxs {
            if i + 1 >= boots.len() {
                continue;
            }
            let Ended::Unclean(last) = self.ended(&boots[i].boot_id) else { continue };
            match self.first_of(&boots[i + 1].boot_id) {
                Ok(Some(next)) => out.push(journal::unclean_event(cfg, &boots[i], &last, &next)),
                Ok(None) => {}
                Err(e) => log_warn!("events: cannot read the start of boot {}: {e}", boots[i + 1].boot_id),
            }
        }
        out
    }
}

pub struct LinuxEventSource {
    inner: Arc<Inner>,
    subscribed: AtomicBool,
}

fn parse_ts(ts: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.with_timezone(&Utc))
}

impl LinuxEventSource {
    /// `core_of_cpu`: logical CPU to the bench's core index. `ledger`: where events are stored and the profile tag comes from.
    pub fn new(runner: Arc<dyn JournalRunner>, core_of_cpu: CoreOfCpu, ledger: Option<Arc<CbLedger>>) -> Self {
        LinuxEventSource {
            inner: Arc::new(Inner {
                runner,
                ledger,
                core_of_cpu,
                offset: None,
                lookback: ChronoDuration::days(STARTUP_LOOKBACK_DAYS),
                poll: POLL,
                stop: AtomicBool::new(false),
                ended: Mutex::new(HashMap::new()),
                first_entry: Mutex::new(HashMap::new()),
                health: Mutex::new(EventsHealth::Stopped("the journal watch has not started yet".into())),
            }),
            subscribed: AtomicBool::new(false),
        }
    }

    pub fn with_offset_secs(mut self, secs: i32) -> Self {
        Arc::get_mut(&mut self.inner).expect("not shared yet").offset = FixedOffset::east_opt(secs);
        self
    }

    pub fn with_poll(mut self, d: Duration) -> Self {
        Arc::get_mut(&mut self.inner).expect("not shared yet").poll = d;
        self
    }

    pub fn with_lookback(mut self, d: ChronoDuration) -> Self {
        Arc::get_mut(&mut self.inner).expect("not shared yet").lookback = d;
        self
    }

    /// Check that the journal can be read at all; `Err` is the reason to show (journalctl missing, no permission).
    pub fn probe(runner: &dyn JournalRunner) -> Result<(), String> {
        runner.run(&a(&["-o", "json", "--lines=1"])).map(|_| ())
    }

    /// Log which alternative hardware-error sources exist on this machine (they are not read yet).
    pub fn log_alternatives() {
        let alt = journal::alternative_sources(std::path::Path::new("/sys/devices/system/edac"), std::path::Path::new("/var/lib/rasdaemon/ras-mc_event.db"));
        if !alt.is_empty() {
            log_info!("events: other hardware-error sources present (not read by benchd): {}", alt.join("; "));
        }
    }
}

impl Drop for LinuxEventSource {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
    }
}

fn list_impl(inner: &Inner, q: &EventQuery) -> Result<Vec<Event>, BackendError> {
    let since = match &q.since {
        Some(s) => Some(parse_ts(s).ok_or_else(|| BackendError::new(BackendErrorKind::Invalid, "since must be an RFC 3339 timestamp"))?),
        None => None,
    };
    let cfg = inner.config();
    let boots = inner.boots().map_err(|e| BackendError::other(format!("cannot read the journal: {e}")))?;
    if boots.is_empty() {
        return Err(BackendError::unsupported("journalctl --list-boots returned no boots, so the journal cannot be read here"));
    }
    let n = boots.len();
    let mut events: Vec<Event> = Vec::new();
    let since_secs = since.map(|t| t.timestamp());
    let map = |e: String| BackendError::other(format!("journal query failed: {e}"));
    match q.boot {
        Some(BootSel::Current) => {
            events.extend(journal::mce_events(cfg.clone(), &inner.kernel_entries(Some(&boots[n - 1].boot_id), since_secs).map_err(map)?));
        }
        Some(BootSel::Previous) => {
            if n < 2 {
                return Err(BackendError::unsupported(
                    "the journal holds no previous boot (journald storage is probably volatile: create /var/log/journal for persistent logs), so the current and the previous boot cannot be told apart",
                ));
            }
            events.extend(journal::mce_events(cfg.clone(), &inner.kernel_entries(Some(&boots[n - 2].boot_id), since_secs).map_err(map)?));
            // the previous boot's ending is found at the current boot's start but belongs to the previous boot
            events.extend(inner.unclean_events(&boots, n - 2..n - 1, &cfg));
        }
        None => {
            events.extend(journal::mce_events(cfg.clone(), &inner.kernel_entries(None, since_secs).map_err(map)?));
            let first = n.saturating_sub(MAX_BOOTS + 1);
            events.extend(inner.unclean_events(&boots, first..n - 1, &cfg));
        }
    }
    if let Some(s) = since {
        events.retain(|e| parse_ts(&e.ts).is_none_or(|t| t >= s));
    }
    events.sort_by(|a, b| parse_ts(&a.ts).cmp(&parse_ts(&b.ts)).then_with(|| a.id.cmp(&b.id)));
    events.dedup_by(|a, b| a.id == b.id);
    Ok(events)
}

impl EventSource for LinuxEventSource {
    fn list(&self, q: &EventQuery) -> Result<Vec<Event>, BackendError> {
        list_impl(&self.inner, q)
    }

    fn subscribe(&self, sink: EventSink) {
        if self.subscribed.swap(true, Ordering::SeqCst) {
            return; // single sink, set once
        }
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new().name("benchd-events".into()).spawn(move || watch(inner, sink));
        if let Err(e) = spawned {
            log_error!("events: cannot start the event watch thread: {e}");
            self.inner.set_health(EventsHealth::Stopped(format!("the watch thread could not start ({e})")));
        }
    }

    fn health(&self) -> EventsHealth {
        self.inner.health.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Cursor of the newest record of the whole journal ("now"), the position live polling continues from.
fn newest_cursor(inner: &Inner) -> Option<String> {
    let out = inner.runner.run(&a(&["-o", "json", "--lines=1"])).ok()?;
    journal::parse_entries(&out).into_iter().last().map(|e| e.cursor).filter(|c| !c.is_empty())
}

fn watch(inner: Arc<Inner>, sink: EventSink) {
    inner.set_health(EventsHealth::Watching { error: None });
    // take the position first: a record written while the backlog is read is then seen by the live loop (ids dedupe the overlap)
    let start_cursor = newest_cursor(&inner);
    let mut announced: HashSet<String> = HashSet::new();
    let mut order: VecDeque<String> = VecDeque::new();

    let since = Utc::now() - inner.lookback;
    match list_impl(&inner, &EventQuery { since: Some(since.to_rfc3339()), boot: None }) {
        Ok(backlog) => {
            for e in &backlog {
                inner.persist(e);
            }
            log_info!("events: watching the kernel journal; {} event(s) in the last {} days stored in the ledger", backlog.len(), inner.lookback.num_days());
        }
        Err(e) => log_warn!("events: could not read the backlog: {e}"),
    }
    let Some(mut cursor_now) = start_cursor else {
        log_warn!("events: the journal has no readable record to continue from; the live event watch did not start (events.list still works)");
        return;
    };
    let mut assembler = MceAssembler::new(inner.config());
    let mut profile_read = Instant::now();
    let mut failing = false;
    while !inner.stop.load(Ordering::SeqCst) {
        inner.sleep_unless_stopped(inner.poll);
        if inner.stop.load(Ordering::SeqCst) {
            break;
        }
        if profile_read.elapsed() >= PROFILE_REFRESH {
            assembler.set_profile(inner.profile_tag());
            profile_read = Instant::now();
        }
        let args = a(&["-o", "json", "_TRANSPORT=kernel", &format!("--after-cursor={cursor_now}")]);
        match inner.runner.run(&args) {
            Ok(text) => {
                if failing {
                    log_info!("events: the journal is readable again");
                    failing = false;
                    inner.set_health(EventsHealth::Watching { error: None });
                }
                let entries = journal::parse_entries(&text);
                let mut found = Vec::new();
                for e in &entries {
                    found.extend(assembler.push(e));
                    if !e.cursor.is_empty() {
                        cursor_now = e.cursor.clone();
                    }
                }
                found.extend(assembler.flush());
                for e in found {
                    if announced.insert(e.id.clone()) {
                        order.push_back(e.id.clone());
                        if order.len() > ANNOUNCED_MEMORY {
                            if let Some(old) = order.pop_front() {
                                announced.remove(&old);
                            }
                        }
                        inner.persist(&e);
                        sink(e);
                    }
                }
            }
            Err(e) => {
                if !failing {
                    log_warn!("events: live journal read failed, retrying: {e}");
                    failing = true;
                }
                inner.set_health(EventsHealth::Watching { error: Some(format!("the kernel journal could not be read: {e}")) });
                // a rotated-away cursor never works again: continue from the newest record
                if e.contains("cursor") {
                    if let Some(c) = newest_cursor(&inner) {
                        cursor_now = c;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::{EventKind, LedgerRow};
    use serde_json::json;
    use std::path::Path;

    const OFFSET: i32 = 7 * 3600;
    const BOOT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const BOOT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const BOOT_C: &str = "cccccccccccccccccccccccccccccccc";
    const T0: i64 = 1_795_524_900_000_000;

    fn rec(boot: &str, us: i64, mono: u64, ident: &str, msg: &str, cursor: &str) -> String {
        json!({"__REALTIME_TIMESTAMP": us.to_string(), "__MONOTONIC_TIMESTAMP": mono.to_string(), "_BOOT_ID": boot, "SYSLOG_IDENTIFIER": ident, "MESSAGE": msg, "__CURSOR": cursor}).to_string()
    }

    const MCE: &str = "[Hardware Error]: CPU:2 (19:21:0) MC0_STATUS[-|CE|MiscV|-|AddrV|-|-|SyndV|-|-]: 0x9c204000000d0175";

    /// Three boots: A died (journal just stops), B shut down cleanly after logging a machine check, C is current.
    /// Answers by what the args ask for, like journalctl would.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        live: Mutex<VecDeque<String>>,
        fail: AtomicBool,
    }

    impl JournalRunner for Fake {
        fn run(&self, args: &[String]) -> Result<String, String> {
            let line = args.join(" ");
            self.calls.lock().unwrap().push(line.clone());
            if self.fail.load(Ordering::SeqCst) {
                return Err("boom".into());
            }
            let list = |boots: &[(&str, i64)]| boots.iter().map(|(b, i)| format!("{i} {b} Mon 2026-11-24 08:00:00 +07 Mon 2026-11-24 09:00:00 +07")).collect::<Vec<_>>().join("\n");
            if line == "--list-boots" {
                return Ok(list(&[(BOOT_A, -2), (BOOT_B, -1), (BOOT_C, 0)]));
            }
            if line.contains("--after-cursor") {
                return Ok(self.live.lock().unwrap().pop_front().unwrap_or_default());
            }
            let boot = if line.contains(BOOT_A) {
                BOOT_A
            } else if line.contains(BOOT_B) {
                BOOT_B
            } else if line.contains(BOOT_C) {
                BOOT_C
            } else {
                ""
            };
            let a_recs = vec![rec(BOOT_A, T0 - 600_000_000, 1, "kernel", "Linux version", "a1"), rec(BOOT_A, T0 - 500_000_000, 50, "kernel", "wlan0: associated", "a2")];
            let b_recs = vec![
                rec(BOOT_B, T0 - 400_000_000, 1, "kernel", "Linux version", "b1"),
                rec(BOOT_B, T0 - 300_000_000, 900, "kernel", MCE, "b2"),
                rec(BOOT_B, T0 - 200_000_000, 999, "systemd", "Reached target Shutdown.", "b3"),
            ];
            let c_recs = vec![rec(BOOT_C, T0 - 100_000_000, 1, "kernel", "Linux version", "c1"), rec(BOOT_C, T0, 5_000_000, "kernel", MCE, "c2")];
            let kernel_only = line.contains("_TRANSPORT=kernel");
            let pick = |v: &Vec<String>| -> Vec<String> { v.iter().filter(|r| !kernel_only || r.contains("\"kernel\"")).cloned().collect() };
            let mut recs: Vec<String> = match boot {
                BOOT_A => pick(&a_recs),
                BOOT_B => pick(&b_recs),
                BOOT_C => pick(&c_recs),
                _ => [pick(&a_recs), pick(&b_recs), pick(&c_recs)].concat(),
            };
            if line.contains("--reverse") {
                recs.reverse();
            }
            if line.contains("--lines=+1") {
                recs.truncate(1);
            } else if line.contains("--lines=1") {
                recs = recs.into_iter().last().into_iter().collect();
            }
            Ok(recs.join("\n"))
        }
    }

    fn core_of() -> CoreOfCpu {
        Arc::new(|c| Some(c % 16))
    }

    fn src(fake: Arc<Fake>, ledger: Option<Arc<CbLedger>>) -> LinuxEventSource {
        LinuxEventSource::new(fake, core_of(), ledger).with_offset_secs(OFFSET)
    }

    #[test]
    fn list_gives_machine_checks_and_the_unclean_ending_oldest_first() {
        let fake = Arc::new(Fake::default());
        let s = src(fake.clone(), None);
        let ev = s.list(&EventQuery::default()).unwrap();
        let kinds: Vec<EventKind> = ev.iter().map(|e| e.kind).collect();
        // A's journal stops mid-run: found at B's start (T0-400s); B's MCE; C's MCE
        assert_eq!(kinds, vec![EventKind::UncleanShutdown, EventKind::WheaCorrected, EventKind::WheaCorrected], "{ev:?}");
        assert!(ev.windows(2).all(|w| w[0].ts <= w[1].ts), "oldest first");
        assert_eq!(ev[1].core, Some(2));
        assert_eq!(ev[1].source, "journal/kernel");
        assert_eq!(ev[0].source, "journal/systemd");
        // B shut down cleanly: no unclean event for it, and listing twice gives the same answer
        assert_eq!(s.list(&EventQuery::default()).unwrap().len(), 3);
        // the finished boots were judged once, not on every list
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|c| c.contains("--reverse")).count(), 2, "{calls:?}");
    }

    #[test]
    fn since_and_boot_selection() {
        let s = src(Arc::new(Fake::default()), None);
        let all = s.list(&EventQuery::default()).unwrap();
        let some = s.list(&EventQuery { since: Some(all[2].ts.clone()), boot: None }).unwrap();
        assert_eq!(some.len(), 1);
        assert_eq!(some[0].id, all[2].id);
        let e = s.list(&EventQuery { since: Some("yesterday".into()), boot: None }).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Invalid);

        // current boot: C's machine check only (A's ending is found at B's start, not now)
        let cur = s.list(&EventQuery { since: None, boot: Some(BootSel::Current) }).unwrap();
        assert_eq!(cur.len(), 1);
        assert_eq!(cur[0].id, all[2].id);
        // previous boot (B): its machine check; B ended cleanly so no unclean event
        let prev = s.list(&EventQuery { since: None, boot: Some(BootSel::Previous) }).unwrap();
        assert_eq!(prev.len(), 1);
        assert_eq!(prev[0].id, all[1].id);
    }

    #[test]
    fn previous_boot_missing_is_an_honest_error() {
        struct One;
        impl JournalRunner for One {
            fn run(&self, args: &[String]) -> Result<String, String> {
                Ok(if args.join(" ") == "--list-boots" { format!("0 {BOOT_C} x y") } else { String::new() })
            }
        }
        let s = LinuxEventSource::new(Arc::new(One), core_of(), None);
        let e = s.list(&EventQuery { since: None, boot: Some(BootSel::Previous) }).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Unsupported);
        assert!(e.message.contains("no previous boot"), "{}", e.message);
        assert!(s.list(&EventQuery { since: None, boot: Some(BootSel::Current) }).unwrap().is_empty());
    }

    #[test]
    fn an_unreadable_journal_is_an_error() {
        let fake = Arc::new(Fake::default());
        fake.fail.store(true, Ordering::SeqCst);
        let e = src(fake, None).list(&EventQuery::default()).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Other);
        assert!(e.message.contains("boom"));
        assert!(LinuxEventSource::probe(&*Arc::new(Fake { fail: AtomicBool::new(true), ..Default::default() })).is_err());
    }

    #[test]
    fn events_get_the_profile_in_effect() {
        let d = tempfile::tempdir().unwrap();
        let l = Arc::new(CbLedger::open(&d.path().join("ledger.db")).unwrap());
        l.append(LedgerRow { id: "C3".into(), kind: "profile".into(), ts: "2020-01-01T00:00:00+07:00".into(), profile: Some("C3".into()), data: json!({"status": "ok"}) }).unwrap();
        let ev = src(Arc::new(Fake::default()), Some(l)).list(&EventQuery::default()).unwrap();
        assert!(ev.iter().all(|e| e.profile.as_deref() == Some("C3")), "{:?}", ev.iter().map(|e| &e.profile).collect::<Vec<_>>());
        let ev = src(Arc::new(Fake::default()), None).list(&EventQuery::default()).unwrap();
        assert!(ev.iter().all(|e| e.profile.is_none()));
    }

    #[test]
    fn the_live_watch_stores_each_event_once_and_hands_it_to_the_sink() {
        let d = tempfile::tempdir().unwrap();
        let ledger = Arc::new(CbLedger::open(&Path::new(d.path()).join("ledger.db")).unwrap());
        let fake = Arc::new(Fake::default());
        // two polls delivering the same record (overlap after a cursor reset): one event; backlog is stored, not announced
        let live = rec(BOOT_C, T0 + 30_000_000, 35_000_000, "kernel", MCE, "c3");
        fake.live.lock().unwrap().push_back(live.clone());
        fake.live.lock().unwrap().push_back(live);
        let s = LinuxEventSource::new(fake.clone(), core_of(), Some(ledger.clone())).with_offset_secs(OFFSET).with_poll(Duration::from_millis(60)).with_lookback(ChronoDuration::days(36500));
        let got: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(vec![]));
        let g2 = got.clone();
        s.subscribe(Arc::new(move |e| g2.lock().unwrap().push(e)));
        s.subscribe(Arc::new(|_| panic!("a second sink must be ignored")));
        let deadline = Instant::now() + Duration::from_secs(20);
        while got.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(30));
        }
        std::thread::sleep(Duration::from_millis(400));
        let seen = got.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].kind, EventKind::WheaCorrected);
        assert!(fake.calls.lock().unwrap().iter().any(|c| c.contains("--after-cursor=c2")), "polling continues from the newest record (c2)");
        let rows = ledger.query(&LedgerQuery { kind: Some("event".into()), limit: None }).unwrap();
        // backlog: unclean A + B's MCE + C's MCE, plus the live one
        assert_eq!(rows.len(), 4, "{:?}", rows.iter().map(|r| &r.id).collect::<Vec<_>>());
        assert!(rows.iter().any(|r| r.id == seen[0].id));
        drop(s);
    }

    #[test]
    fn the_live_watch_keeps_going_after_a_failed_read() {
        let fake = Arc::new(Fake::default());
        let s = LinuxEventSource::new(fake.clone(), core_of(), None).with_offset_secs(OFFSET).with_poll(Duration::from_millis(40));
        s.subscribe(Arc::new(|_| {}));
        std::thread::sleep(Duration::from_millis(200));
        fake.fail.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        fake.fail.store(false, Ordering::SeqCst);
        let before = fake.calls.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(250));
        assert!(fake.calls.lock().unwrap().len() > before, "still polling");
        drop(s);
    }

    /// Reads this machine's real journal (read-only). `cargo test -p benchd events_linux -- --ignored --nocapture`
    #[test]
    #[ignore = "reads the real systemd journal"]
    fn real_journal_smoke() {
        LinuxEventSource::probe(&Journalctl).expect("journal readable");
        let s = LinuxEventSource::new(Arc::new(Journalctl), core_of(), None);
        let ev = s.list(&EventQuery::default()).expect("list");
        println!("{} event(s)", ev.len());
        for e in &ev {
            println!("{} {:?} {}", e.ts, e.kind, e.title);
        }
        let cur = s.list(&EventQuery { since: None, boot: Some(BootSel::Current) }).expect("current boot");
        println!("current boot: {} event(s)", cur.len());
    }
}
