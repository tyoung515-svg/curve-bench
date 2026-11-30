//! Reads the real Windows event log (read-only: EvtQuery / EvtSubscribe / EvtRender, no elevation).
//! Skips with a message when the log cannot be opened. Windows only.
#![cfg(windows)]

use cb_events::record::parse_record;
use cb_events::winlog::WindowsLog;
use cb_events::{AnalyzerConfig, LogSource, Watcher};
use chrono::{Duration, Utc};

#[test]
fn query_and_subscribe_real_log() {
    let mut log = match WindowsLog::new() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("SKIP: cannot open the event log: {e}");
            return;
        }
    };
    let since = Utc::now() - Duration::days(14);
    let xml = match log.query(Some(since)) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("SKIP: cannot query the event log: {e}");
            return;
        }
    };
    eprintln!("{} records in the last 14 days", xml.len());
    for x in &xml {
        let r = parse_record(x).unwrap_or_else(|e| panic!("record does not parse: {e}\n{x}"));
        assert!(r.time >= since);
    }
    // live: nothing may be ready, but polling must not fail and must come back within the timeout
    let t0 = std::time::Instant::now();
    let live = log
        .poll(std::time::Duration::from_millis(300))
        .expect("poll");
    assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    eprintln!("{} live records", live.len());

    let mut w = Watcher::new(log, AnalyzerConfig::default());
    let evs = w.start(Some(since), Utc::now()).expect("watcher start");
    eprintln!("{} events in the last 14 days", evs.len());
    assert!(w.skipped.is_empty(), "unparsable records: {:?}", w.skipped);
    // every event serialises to the contract shape
    for e in &evs {
        let _: cb_types::Event = serde_json::from_value(serde_json::to_value(e).unwrap()).unwrap();
    }
}

#[test]
fn subscription_path_delivers_existing_records() {
    // StartAtOldestRecord makes EvtSubscribe replay history, which exercises the signal + EvtNext path
    // without having to wait for a real WHEA error.
    let since = Utc::now() - Duration::days(14);
    let mut q = match WindowsLog::new() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("SKIP: {e}");
            return;
        }
    };
    let expected = match q.query(Some(since)) {
        Ok(x) => x.len(),
        Err(e) => {
            eprintln!("SKIP: {e}");
            return;
        }
    };
    let mut sub = WindowsLog::replay_from(since).expect("replay subscription");
    let mut got = 0;
    for _ in 0..20 {
        let b = sub
            .poll(std::time::Duration::from_millis(250))
            .expect("poll");
        if b.is_empty() {
            break;
        }
        got += b.len();
    }
    eprintln!("query returned {expected}, replay subscription delivered {got}");
    assert!(got > 0 || expected == 0);
    // new records may arrive between the two reads, never fewer than the query saw
    assert!(
        got >= expected,
        "subscription delivered {got}, query {expected}"
    );
}
