//! The real [`EventSource`]: `cb-events` over the Windows event log (`WindowsLog`), analysed by `Analyzer` / `Watcher`.
//!
//! * `events.list`: a fresh read of the log every call (a `Watcher` remembers the records it has seen, so one
//!   shared watcher could not answer twice). Read-only, no elevation needed for the System channel.
//! * `events.new`: one background thread owns a live `Watcher`. At start it reads the last [`STARTUP_LOOKBACK_DAYS`]
//!   days (to learn boots, resumes and anything benchd missed while it was not running) and stores those events; afterwards
//!   every event it finds is stored in the ledger (idempotent: event ids are stable per log record) and handed to the sink.
//! * Profile tag: the profile in effect when the event happened, from the ledger's profile rows (`ProfileTag::Timeline`,
//!   refreshed from the ledger every few seconds). For an event at "now" that is the ledger's latest profile; with no
//!   profile row the tag is null. A crash found on the boot that entered C9 still belongs to C8 (the events crate's rule).
//! * `boot`: `current` / `previous` are cut with the Kernel-General 12 boot records. An `unclean_shutdown` is
//!   logged at the NEXT boot but describes the end of the one before, so it is counted with that earlier boot.

use crate::backends::*;
use crate::ledger_real::CbLedger;
use cb_events::analyze::TimelineKind;
use cb_events::{AnalyzerConfig, LogSource, ProfileTag, SourceError, Watcher};
use cb_types::{Event, EventKind};
use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How far back the live watcher reads when benchd starts.
pub const STARTUP_LOOKBACK_DAYS: i64 = 14;
/// One live poll. The Windows source waits on a signal for this long; the loop also checks the stop flag this often.
const POLL: Duration = Duration::from_secs(2);
/// How often the profile timeline is re-read from the ledger by the live watcher.
const PROFILE_REFRESH: Duration = Duration::from_secs(5);

/// Opens a log source. Called once per `events.list` and once by the live thread; the source never crosses threads.
pub type LogFactory = Arc<dyn Fn() -> Result<Box<dyn LogSource>, SourceError> + Send + Sync>;

/// `Watcher` is generic over its source; this lets one type carry whatever the factory made.
struct DynLog(Box<dyn LogSource>);

impl LogSource for DynLog {
    fn query(&mut self, since: Option<DateTime<Utc>>) -> Result<Vec<String>, SourceError> {
        self.0.query(since)
    }
    fn poll(&mut self, timeout: Duration) -> Result<Vec<String>, SourceError> {
        self.0.poll(timeout)
    }
}

/// The Windows event log (System and Microsoft-Windows-Kernel-WHEA/Errors).
#[cfg(windows)]
pub fn windows_log_factory() -> LogFactory {
    Arc::new(|| cb_events::winlog::WindowsLog::new().map(|l| Box::new(l) as Box<dyn LogSource>))
}

struct Inner {
    make_log: LogFactory,
    ledger: Option<Arc<CbLedger>>,
    /// `None`: the machine's local offset.
    offset: Option<FixedOffset>,
    lookback: ChronoDuration,
    stop: AtomicBool,
    /// What the live watch is doing, for the status lamp.
    health: Mutex<EventsHealth>,
}

impl Inner {
    fn set_health(&self, h: EventsHealth) {
        *self.health.lock().unwrap_or_else(|e| e.into_inner()) = h;
    }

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

    fn analyzer_config(&self) -> AnalyzerConfig {
        let mut cfg = AnalyzerConfig::default();
        if let Some(o) = self.offset {
            cfg.utc_offset = o;
        }
        cfg.profile = self.profile_tag();
        cfg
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
}

pub struct CbEventSource {
    inner: Arc<Inner>,
    subscribed: AtomicBool,
}

impl CbEventSource {
    /// `ledger`: where events are stored and the profile tag comes from. `None` = no storage and no tag.
    pub fn new(make_log: LogFactory, ledger: Option<Arc<CbLedger>>) -> Self {
        CbEventSource {
            inner: Arc::new(Inner {
                make_log,
                ledger,
                offset: None,
                lookback: ChronoDuration::days(STARTUP_LOOKBACK_DAYS),
                stop: AtomicBool::new(false),
                health: Mutex::new(EventsHealth::Unsupported("the live event watch has not been started".into())),
            }),
            subscribed: AtomicBool::new(false),
        }
    }

    /// Render event times in a fixed offset instead of the machine's (tests; a service should use the machine's).
    pub fn with_offset_secs(mut self, secs: i32) -> Self {
        let inner = Arc::get_mut(&mut self.inner).expect("not shared yet");
        inner.offset = FixedOffset::east_opt(secs);
        self
    }

    pub fn with_lookback(mut self, d: ChronoDuration) -> Self {
        Arc::get_mut(&mut self.inner).expect("not shared yet").lookback = d;
        self
    }
}

impl Drop for CbEventSource {
    fn drop(&mut self) {
        // The watch thread notices within one poll and ends; it is not joined (shutdown must not wait for the OS).
        self.inner.stop.store(true, Ordering::SeqCst);
    }
}

fn parse_ts(ts: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.with_timezone(&Utc))
}

/// Which boot an event belongs to: how many boot starts are at or before it, minus one (so -1 = before the first boot
/// the log shows). An unclean shutdown counts with the boot it ended, the one before the boot that logged it.
fn boot_index(boots: &[DateTime<Utc>], e: &Event) -> Option<i64> {
    let t = parse_ts(&e.ts)?;
    let idx = boots.iter().filter(|b| **b <= t).count() as i64 - 1;
    Some(if e.kind == EventKind::UncleanShutdown { idx - 1 } else { idx })
}

fn filter_boot(events: Vec<Event>, boots: &[DateTime<Utc>], sel: BootSel) -> Result<Vec<Event>, BackendError> {
    if boots.is_empty() {
        return Err(BackendError::unsupported("the event log holds no boot record (Kernel-General 12), so the current and the previous boot cannot be told apart"));
    }
    let current = boots.len() as i64 - 1;
    let want = match sel {
        BootSel::Current => current,
        BootSel::Previous => current - 1,
    };
    Ok(events.into_iter().filter(|e| boot_index(boots, e) == Some(want)).collect())
}

impl EventSource for CbEventSource {
    fn list(&self, q: &EventQuery) -> Result<Vec<Event>, BackendError> {
        let since = match &q.since {
            Some(s) => Some(parse_ts(s).ok_or_else(|| BackendError::new(BackendErrorKind::Invalid, "since must be an RFC 3339 timestamp"))?),
            None => None,
        };
        let log = (self.inner.make_log)().map_err(|e| BackendError::other(format!("cannot open the Windows event log: {e}")))?;
        let mut w = Watcher::new(DynLog(log), self.inner.analyzer_config());
        // Telling boots apart needs the boot records, which can be older than `since`: read everything, cut afterwards.
        let query_since = if q.boot.is_some() { None } else { since };
        let mut events = w.start(query_since, Utc::now()).map_err(|e| BackendError::other(format!("event log query failed: {e}")))?;
        // A list is "everything up to now": release records still waiting for a partner (the analyzer would otherwise hold them).
        events.extend(w.analyzer_mut().flush());
        if let Some(s) = since {
            events.retain(|e| parse_ts(&e.ts).is_none_or(|t| t >= s));
        }
        if let Some(sel) = q.boot {
            let mut boots: Vec<DateTime<Utc>> = w.analyzer().timeline().iter().filter(|t| t.kind == TimelineKind::Boot).map(|t| t.time).collect();
            boots.sort();
            boots.dedup();
            events = filter_boot(events, &boots, sel)?;
        }
        events.sort_by(|a, b| parse_ts(&a.ts).cmp(&parse_ts(&b.ts)).then_with(|| a.id.cmp(&b.id)));
        events.dedup_by(|a, b| a.id == b.id);
        Ok(events)
    }

    fn subscribe(&self, sink: EventSink) {
        if self.subscribed.swap(true, Ordering::SeqCst) {
            return; // single sink, set once
        }
        let inner = self.inner.clone();
        let for_error = self.inner.clone();
        let spawned = std::thread::Builder::new().name("benchd-events".into()).spawn(move || watch(inner, sink));
        if let Err(e) = spawned {
            log_error!("events: cannot start the event watch thread: {e}");
            for_error.set_health(EventsHealth::Stopped(format!("the watch thread could not start ({e})")));
        }
    }

    fn health(&self) -> EventsHealth {
        self.inner.health.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The live thread.
fn watch(inner: Arc<Inner>, sink: EventSink) {
    let log = match (inner.make_log)() {
        Ok(l) => l,
        Err(e) => {
            log_warn!("events: the live event watch did not start (cannot open the event log: {e}); events.list still works");
            inner.set_health(EventsHealth::Stopped(format!("cannot open the Windows event log: {e}")));
            return;
        }
    };
    let mut w = Watcher::new(DynLog(log), inner.analyzer_config());
    let now = Utc::now();
    match w.start(Some(now - inner.lookback), now) {
        Ok(backlog) => {
            // Found while benchd was not running (or at boot): kept in the ledger, not announced as new.
            for e in &backlog {
                inner.persist(e);
            }
            log_info!("events: watching; {} event(s) in the last {} days stored in the ledger", backlog.len(), inner.lookback.num_days());
        }
        Err(e) => {
            log_warn!("events: could not read the backlog: {e}");
            inner.set_health(EventsHealth::Watching { error: Some(format!("could not read the backlog: {e}")) });
        }
    }
    if matches!(*inner.health.lock().unwrap_or_else(|e| e.into_inner()), EventsHealth::Unsupported(_)) {
        inner.set_health(EventsHealth::Watching { error: None });
    }
    let mut profile_read = Instant::now();
    let mut failing = false;
    while !inner.stop.load(Ordering::SeqCst) {
        if profile_read.elapsed() >= PROFILE_REFRESH {
            w.analyzer_mut().set_profile(inner.profile_tag());
            profile_read = Instant::now();
        }
        let started = Instant::now();
        match w.step(POLL, Utc::now()) {
            Ok(events) => {
                inner.set_health(EventsHealth::Watching { error: None });
                if failing {
                    log_info!("events: the event log is readable again");
                    failing = false;
                }
                for e in events {
                    inner.persist(&e);
                    sink(e);
                }
            }
            Err(e) => {
                inner.set_health(EventsHealth::Watching { error: Some(format!("{e}")) });
                if !failing {
                    log_warn!("events: live read failed, retrying every 5 s: {e}");
                    failing = true;
                }
                inner.sleep_unless_stopped(Duration::from_secs(5));
                continue;
            }
        }
        // A source that answers at once with nothing (a test double) must not spin the CPU.
        if started.elapsed() < Duration::from_millis(100) {
            inner.sleep_unless_stopped(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_events::FakeSource;
    use cb_types::LedgerRow;
    use serde_json::json;
    use std::path::Path;
    use std::sync::Mutex;

    const OFFSET: i32 = 7 * 3600;

    fn data(name: &str) -> String {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("events").join("tests").join("data").join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    fn files(names: &[&str]) -> String {
        names.iter().map(|n| data(n)).collect::<Vec<_>>().join("\n")
    }

    fn factory(text: String) -> LogFactory {
        Arc::new(move || Ok(Box::new(FakeSource::from_xml_text(&text)) as Box<dyn LogSource>))
    }

    fn ledger_with_profile(dir: &Path, profile: Option<(&str, &str)>) -> Arc<CbLedger> {
        let l = Arc::new(CbLedger::open(&dir.join("ledger.db")).unwrap());
        if let Some((name, ts)) = profile {
            l.append(LedgerRow { id: name.into(), kind: "profile".into(), ts: ts.into(), profile: Some(name.into()), data: json!({"status": "ok"}) }).unwrap();
        }
        l
    }

    fn src(text: String, ledger: Option<Arc<CbLedger>>) -> CbEventSource {
        CbEventSource::new(factory(text), ledger).with_offset_secs(OFFSET)
    }

    #[test]
    fn list_gives_contract_events_from_real_records() {
        let s = src(data("whea47_core1.xml"), None);
        let ev = s.list(&EventQuery::default()).unwrap();
        assert_eq!(ev.len(), 10);
        assert!(ev.iter().all(|e| e.kind == EventKind::WheaCorrected && e.core == Some(1) && e.source == "System/WHEA-Logger"));
        assert!(ev.windows(2).all(|w| w[0].ts <= w[1].ts), "oldest first");
        // listing twice gives the same answer (a shared watcher would remember the records and answer nothing)
        assert_eq!(s.list(&EventQuery::default()).unwrap().len(), 10);
    }

    #[test]
    fn events_get_the_profile_in_effect_or_null_when_the_ledger_has_none() {
        let d = tempfile::tempdir().unwrap();
        // no ledger at all, and a ledger without profile rows: null
        for ledger in [None, Some(ledger_with_profile(d.path(), None))] {
            let ev = src(data("whea47_core1.xml"), ledger).list(&EventQuery::default()).unwrap();
            assert!(ev.iter().all(|e| e.profile.is_none()));
            assert!(serde_json::to_value(&ev[0]).unwrap().get("profile").is_none_or(|p| p.is_null()));
        }
        // one profile row, in effect since before the first WHEA record (11-29 18:40 +07:00): every event carries it
        let d2 = tempfile::tempdir().unwrap();
        let l = ledger_with_profile(d2.path(), Some(("C3", "2026-11-29T18:36:12+07:00")));
        let ev = src(data("whea47_core1.xml"), Some(l)).list(&EventQuery::default()).unwrap();
        assert_eq!(ev.len(), 10);
        assert!(ev.iter().all(|e| e.profile.as_deref() == Some("C3")), "{:?}", ev.iter().map(|e| &e.profile).collect::<Vec<_>>());
        // a profile that took effect later does not apply to earlier events
        let d3 = tempfile::tempdir().unwrap();
        let l = ledger_with_profile(d3.path(), Some(("C9", "2026-11-30T20:13:00+07:00")));
        let ev = src(data("whea47_core1.xml"), Some(l)).list(&EventQuery::default()).unwrap();
        assert!(ev.iter().all(|e| e.profile.is_none()));
    }

    #[test]
    fn since_filters_on_the_event_time() {
        let s = src(data("whea47_core1.xml"), None);
        let all = s.list(&EventQuery::default()).unwrap();
        let cut = all[5].ts.clone();
        let some = s.list(&EventQuery { since: Some(cut.clone()), boot: None }).unwrap();
        assert_eq!(some.len(), 5);
        assert!(some.iter().all(|e| parse_ts(&e.ts) >= parse_ts(&cut)));
        let e = s.list(&EventQuery { since: Some("yesterday".into()), boot: None }).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Invalid);
    }

    #[test]
    fn current_and_previous_boot() {
        // boots at 06:03:05, 06:16:30, 07:04:31 and 13:13:52 UTC; the freezes show up as Kernel-Power 41 at the next boot
        let all = files(&["kp41_c8_freeze_1315.xml", "kp41_c8_freeze_2001.xml", "clean_boot.xml", "whea47_core1.xml"]);
        let s = src(all, None);
        let every = s.list(&EventQuery::default()).unwrap();
        let kp41: Vec<&Event> = every.iter().filter(|e| e.kind == EventKind::UncleanShutdown).collect();
        assert_eq!(kp41.len(), 2);
        // the 20:01 freeze (found at the 13:13 UTC boot) ended the 07:04 boot, which is the previous one
        let prev = s.list(&EventQuery { since: None, boot: Some(BootSel::Previous) }).unwrap();
        assert_eq!(prev.len(), 1, "{prev:?}");
        assert_eq!(prev[0].id, kp41[1].id);
        // the current boot has produced nothing so far; the freeze is not counted against it
        assert!(s.list(&EventQuery { since: None, boot: Some(BootSel::Current) }).unwrap().is_empty());
        // `since` and `boot` together: boot is decided on the whole log, since only trims
        let both = s.list(&EventQuery { since: Some(prev[0].ts.clone()), boot: Some(BootSel::Previous) }).unwrap();
        assert_eq!(both.len(), 1);
    }

    #[test]
    fn no_boot_record_means_an_honest_error_not_an_empty_list() {
        let s = src(data("whea47_core1.xml"), None);
        for sel in [BootSel::Current, BootSel::Previous] {
            let e = s.list(&EventQuery { since: None, boot: Some(sel) }).unwrap_err();
            assert_eq!(e.kind, BackendErrorKind::Unsupported);
            assert!(e.message.contains("boot record"), "{}", e.message);
        }
    }

    #[test]
    fn a_log_that_cannot_be_opened_is_an_error() {
        let s = CbEventSource::new(Arc::new(|| Err(SourceError("access denied".into()))), None);
        let e = s.list(&EventQuery::default()).unwrap_err();
        assert_eq!(e.kind, BackendErrorKind::Other);
        assert!(e.message.contains("access denied"));
    }

    /// A source the test can feed after the live thread has taken it.
    struct Shared(Arc<Mutex<FakeSource>>);
    impl LogSource for Shared {
        fn query(&mut self, since: Option<DateTime<Utc>>) -> Result<Vec<String>, SourceError> {
            self.0.lock().unwrap().query(since)
        }
        fn poll(&mut self, t: Duration) -> Result<Vec<String>, SourceError> {
            self.0.lock().unwrap().poll(t)
        }
    }

    #[test]
    fn the_live_watch_stores_every_event_once_and_hands_it_to_the_sink() {
        let d = tempfile::tempdir().unwrap();
        let ledger = ledger_with_profile(d.path(), Some(("C9", "2026-11-30T20:13:00+07:00")));
        let fake = Arc::new(Mutex::new(FakeSource::new(vec![])));
        let f2 = fake.clone();
        let make: LogFactory = Arc::new(move || Ok(Box::new(Shared(f2.clone())) as Box<dyn LogSource>));
        // lookback long enough that the (2026) fixture records count as backlog
        let s = CbEventSource::new(make, Some(ledger.clone())).with_offset_secs(OFFSET).with_lookback(ChronoDuration::days(36500));

        let got: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(vec![]));
        let g2 = got.clone();
        s.subscribe(Arc::new(move |e| g2.lock().unwrap().push(e)));
        s.subscribe(Arc::new(|_| panic!("a second sink must be ignored"))); // single sink, set once

        // two live batches carrying the same WHEA record (a subscription and a query overlap): one event
        let xml = data("whea47_core1.xml");
        let one = cb_events::record::split_events(&xml)[0].to_string();
        {
            let mut f = fake.lock().unwrap();
            f.queue_live(vec![one.clone()]);
            f.queue_live(vec![one]);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while got.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(600)); // let the duplicate batch pass
        let seen = got.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].kind, EventKind::WheaCorrected);
        assert_eq!(seen[0].core, Some(1));
        // stored in the ledger, exactly once, as an event row
        let rows = ledger.query(&LedgerQuery { kind: Some("event".into()), limit: None }).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, seen[0].id);
        drop(s); // stops the thread
    }

    #[test]
    fn the_live_watch_does_not_start_when_the_log_cannot_be_opened() {
        let s = CbEventSource::new(Arc::new(|| Err(SourceError("nope".into()))), None);
        // before anyone subscribed there is no watch to report on
        assert!(matches!(s.health(), EventsHealth::Unsupported(_)));
        s.subscribe(Arc::new(|_| panic!("no events can come from a log that did not open")));
        std::thread::sleep(Duration::from_millis(200));
        // the status lamp says so: a fault (the watch is not running), with the reason
        match s.health() {
            EventsHealth::Stopped(why) => assert!(why.contains("cannot open the Windows event log") && why.contains("nope"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_watch_reports_watching_then_failing_reads_then_recovery() {
        /// A source whose live reads fail while `broken` is set.
        struct Flaky {
            broken: Arc<std::sync::atomic::AtomicBool>,
        }
        impl LogSource for Flaky {
            fn query(&mut self, _since: Option<DateTime<Utc>>) -> Result<Vec<String>, SourceError> {
                Ok(vec![])
            }
            fn poll(&mut self, _timeout: Duration) -> Result<Vec<String>, SourceError> {
                if self.broken.load(Ordering::SeqCst) {
                    Err(SourceError("RPC server unavailable".into()))
                } else {
                    Ok(vec![])
                }
            }
        }
        let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let b2 = broken.clone();
        let s = CbEventSource::new(Arc::new(move || Ok(Box::new(Flaky { broken: b2.clone() }) as Box<dyn LogSource>)), None);
        s.subscribe(Arc::new(|_| {}));
        let wait_for = |want: &dyn Fn(&EventsHealth) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if want(&s.health()) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        };
        assert!(wait_for(&|h| *h == EventsHealth::Watching { error: None }), "{:?}", s.health());
        broken.store(true, Ordering::SeqCst);
        assert!(wait_for(&|h| matches!(h, EventsHealth::Watching { error: Some(e) } if e.contains("RPC server unavailable"))), "{:?}", s.health());
        broken.store(false, Ordering::SeqCst);
        assert!(wait_for(&|h| *h == EventsHealth::Watching { error: None }), "recovers by itself: {:?}", s.health());
        drop(s);
    }
}
