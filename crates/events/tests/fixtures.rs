//! Real records exported from this PC's System log (`wevtutil qe`, computer name replaced with TESTPC)
//! decode to the expected contract Events. Fixture files are in `tests/data`.

use cb_events::analyze::{analyze_xml, Analysis, AnalyzerConfig, ProfileTag, TimelineKind};
use cb_events::crumb::{parse_catch_log_named, CrumbLog};
use cb_events::record::split_events;
use cb_events::{parse_event_xml_with, FakeSource, Watcher};
use cb_types::{Event, EventKind, Level};
use chrono::{DateTime, Duration, FixedOffset, Utc};

const TZ: i32 = 7 * 3600; // the PC runs on +07:00

fn data(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/data/{}",
        env!("CARGO_MANIFEST_DIR"),
        name
    ))
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn cfg() -> AnalyzerConfig {
    AnalyzerConfig::with_offset_secs(TZ)
}

/// C8 entered at the 13:03 boot (06:03Z), C9 at the 20:13 boot (13:13Z): the ledger's `enteredAt` values.
fn profiles() -> ProfileTag {
    ProfileTag::Timeline(vec![
        (utc("2026-11-29T00:00:00Z"), "C3".into()),
        (utc("2026-11-30T06:03:00Z"), "C8".into()),
        (utc("2026-11-30T13:13:00Z"), "C9".into()),
    ])
}

fn run(files: &[&str], cfg: AnalyzerConfig) -> Analysis {
    let texts: Vec<String> = files.iter().map(|f| data(f)).collect();
    let xmls: Vec<&str> = texts.iter().flat_map(|t| split_events(t)).collect();
    let (a, errs) = analyze_xml(cfg, &xmls);
    assert!(errs.is_empty(), "unparsable records: {errs:?}");
    a
}

fn crumbs() -> Vec<CrumbLog> {
    let off = FixedOffset::east_opt(TZ).unwrap();
    [
        "catch-C8-20261130-132337.excerpt.txt",
        "catch-C8-smoke-20261130-132249.txt",
        "catch-C9-20261130-202144.excerpt.txt",
    ]
    .iter()
    .map(|n| parse_catch_log_named(n, &data(n), off).unwrap())
    .collect()
}

#[test]
fn whea47_core1_records() {
    let a = run(
        &["whea47_core1.xml"],
        AnalyzerConfig {
            profile: ProfileTag::Fixed("C9".into()),
            ..cfg()
        },
    );
    assert_eq!(a.records, 10);
    assert_eq!(a.events.len(), 10);
    for e in &a.events {
        assert_eq!(e.kind, EventKind::WheaCorrected);
        assert_eq!(e.level, Level::Warn);
        assert_eq!(e.title, "Corrected machine check (WHEA 47)");
        assert_eq!((e.core, e.cpu, e.bank), (Some(1), Some(2), Some(0)));
        assert_eq!(e.bank_name.as_deref(), Some("LS (load/store)"));
        assert_eq!(e.status.as_deref(), Some("0x9C204000000D0175"));
        assert_eq!(e.source, "System/WHEA-Logger");
        assert_eq!(e.profile.as_deref(), Some("C9"));
        assert!(e.detail.contains("L1 data cache, eviction"), "{}", e.detail);
        assert!(
            e.detail.contains("Logical cpu 2 = core 1, APIC 2"),
            "{}",
            e.detail
        );
        assert!(e.ts.ends_with("+07:00"));
    }
    // record 44439: 11:40:23Z = 18:40:23 local, the "4 minutes after boot" event of the C3 profile
    let first = &a.events[0];
    assert_eq!(first.id, "ev-20261129-whea-44439");
    assert_eq!(first.ts, "2026-11-29T18:40:23+07:00");
    // the last one is the C6 01:25 event on 11-30 local, 18:25Z on 11-29
    assert_eq!(a.events[9].ts, "2026-11-30T01:25:14+07:00");
    assert_eq!(a.events[9].id, "ev-20261130-whea-45906");
}

#[test]
fn whea_error_channel_twins_are_merged() {
    // Kernel-WHEA/Errors holds a byte-identical CPER for each WHEA-Logger record, about a second earlier.
    let a = run(&["whea47_core1.xml", "kernel_whea_errors.xml"], cfg());
    assert_eq!(a.records, 21);
    // 10 twins merge into the WHEA-Logger events; the 2026-05-23 Errors record has no twin (the System log
    // was rolled before 06-16) and is reported on its own
    assert_eq!(
        a.events.len(),
        11,
        "{:#?}",
        a.events.iter().map(|e| (&e.id, &e.ts)).collect::<Vec<_>>()
    );
    let lone: Vec<&Event> = a
        .events
        .iter()
        .filter(|e| e.source.contains("Kernel-WHEA"))
        .collect();
    assert_eq!(lone.len(), 1);
    assert_eq!(lone[0].ts, "2026-05-24T00:23:29+07:00");
    assert_eq!(lone[0].status.as_deref(), Some("0x9C204000000D0185"));
    assert_eq!(lone[0].title, "Corrected machine check (Kernel-WHEA 20)");
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.source == "System/WHEA-Logger")
            .count(),
        10
    );
}

#[test]
fn kp41_after_s3_resume_is_a_fail_with_minutes_since_resume() {
    let a = run(
        &["kp41_c8_freeze_2001.xml"],
        AnalyzerConfig {
            profile: profiles(),
            ..cfg()
        },
    );
    assert_eq!(a.events.len(), 1, "{:#?}", a.events);
    let e = &a.events[0];
    assert_eq!(e.kind, EventKind::UncleanShutdown);
    assert_eq!(e.level, Level::Fail);
    assert_eq!(e.id, "ev-20261130-kp41-47524");
    assert_eq!(e.ts, "2026-11-30T20:13:54+07:00");
    assert_eq!(e.title, "Unclean shutdown found at boot (Kernel-Power 41)");
    assert_eq!(e.source, "System/Kernel-Power");
    // the crash belongs to C8, not to the C9 profile entered on the boot that found it
    assert_eq!(e.profile.as_deref(), Some("C8"));
    assert!(e.core.is_none());
    for needle in [
        "Previous shutdown 20:01:27 unexpected (6008)",
        "Bugcheck 0 (no stop code recorded)",
        "38 min after resume from sleep (resume at 19:23:17)",
    ] {
        assert!(
            e.detail.contains(needle),
            "missing {needle:?} in {:?}",
            e.detail
        );
    }
    // the fixture holds only records from 18:46 on; with no WHEA in it the analyzer must not claim a wider window
    assert!(e.detail.contains("No WHEA records"), "{}", e.detail);
    assert!(a.timeline.iter().any(|t| t.kind == TimelineKind::Resume));
    assert!(a.timeline.iter().any(|t| t.kind == TimelineKind::Boot));
}

#[test]
fn kp41_with_crumb_logs_says_no_catch_test_was_running() {
    let a = run(
        &["kp41_c8_freeze_2001.xml"],
        AnalyzerConfig {
            profile: profiles(),
            crumbs: Some(crumbs()),
            ..cfg()
        },
    );
    let e = &a.events[0];
    assert!(
        e.detail
            .contains("No catch test was running (checked 3 crumb log(s))"),
        "{}",
        e.detail
    );
    assert!(e.core.is_none());
}

#[test]
fn kp41_first_c8_freeze_6008_heartbeat_never_advanced() {
    // Booted 13:03:05, froze at light load about 12 minutes later (13:14:36 by file timestamps). The 6008
    // only says 13:03:15, the moment the Event Log service started: no usable last-alive time in the log.
    let a = run(
        &["kp41_c8_freeze_1315.xml"],
        AnalyzerConfig {
            profile: profiles(),
            ..cfg()
        },
    );
    assert_eq!(a.events.len(), 1, "{:#?}", a.events);
    let e = &a.events[0];
    assert_eq!((e.kind, e.level), (EventKind::UncleanShutdown, Level::Fail));
    assert_eq!(e.ts, "2026-11-30T13:16:32+07:00");
    assert_eq!(e.profile.as_deref(), Some("C8"));
    assert!(
        e.detail
            .contains("Previous shutdown 13:03:15 unexpected (6008)"),
        "{}",
        e.detail
    );
    assert!(e.detail.contains("not a last-alive time"), "{}", e.detail);
    assert!(
        !e.detail.contains("min after"),
        "must not invent a runtime: {}",
        e.detail
    );
    assert!(e.detail.contains("No WHEA records"), "{}", e.detail);
}

#[test]
fn power_button_1074_sequence_is_not_a_crash() {
    let a = run(&["power_button_1074.xml"], cfg());
    assert!(
        a.events.is_empty(),
        "power-button shutdown must not produce events: {:#?}",
        a.events
    );
    let req = a
        .timeline
        .iter()
        .find(|t| t.kind == TimelineKind::ShutdownRequested)
        .expect("1074 in timeline");
    assert!(
        req.power_button,
        "winlogon + NT AUTHORITY\\SYSTEM + power off is the power-button signature"
    );
    let done = a
        .timeline
        .iter()
        .find(|t| t.kind == TimelineKind::ShutdownComplete)
        .expect("orderly completion in timeline");
    assert!(done.power_button);
    assert!(done.text.contains("power-button press"), "{}", done.text);
}

#[test]
fn power_button_during_catch_test_is_noted_not_failed() {
    // The 14:02:37 power-off came in the last second of the C8 catch test (its log has no DONE line).
    let a = run(
        &["power_button_1074.xml"],
        AnalyzerConfig {
            crumbs: Some(crumbs()),
            ..cfg()
        },
    );
    assert!(a.events.is_empty());
    let req = a
        .timeline
        .iter()
        .find(|t| t.kind == TimelineKind::ShutdownRequested)
        .unwrap();
    assert!(
        req.text.contains("Catch test (profile C8) was mid-run"),
        "{}",
        req.text
    );
    assert!(
        req.text.contains("round=4 core=7 phase=rest sec=6"),
        "{}",
        req.text
    );
}

#[test]
fn clean_boot_gives_no_events() {
    let a = run(&["clean_boot.xml"], cfg());
    assert!(a.events.is_empty(), "{:#?}", a.events);
    assert_eq!(
        a.timeline
            .iter()
            .filter(|t| t.kind == TimelineKind::Boot)
            .count(),
        1
    );
}

#[test]
fn every_fixture_together() {
    let a = run(
        &[
            "whea47_core1.xml",
            "kernel_whea_errors.xml",
            "kp41_c8_freeze_2001.xml",
            "kp41_c8_freeze_1315.xml",
            "power_button_1074.xml",
            "clean_boot.xml",
        ],
        AnalyzerConfig {
            profile: profiles(),
            ..cfg()
        },
    );
    let kinds = |k: EventKind| a.events.iter().filter(|e| e.kind == k).count();
    assert_eq!(kinds(EventKind::WheaCorrected), 11);
    assert_eq!(kinds(EventKind::UncleanShutdown), 2);
    assert_eq!(a.events.len(), 13);
    // sorted by time
    let mut sorted = a.events.clone();
    sorted.sort_by(|x, y| x.ts.cmp(&y.ts));
    assert_eq!(
        sorted.iter().map(|e| &e.id).collect::<Vec<_>>(),
        a.events.iter().map(|e| &e.id).collect::<Vec<_>>()
    );
}

#[test]
fn parse_event_xml_single_records() {
    let whea = data("whea47_core1.xml");
    let first = split_events(&whea)[0];
    let e = parse_event_xml_with(first, cfg()).expect("WHEA record gives an event");
    assert_eq!(e.status.as_deref(), Some("0x9C204000000D0175"));

    let kp = data("kp41_c8_freeze_2001.xml");
    let kp41 = split_events(&kp)
        .into_iter()
        .find(|x| x.contains("<EventID>41</EventID>"))
        .unwrap();
    let e =
        parse_event_xml_with(kp41, cfg()).expect("a lone Kernel-Power 41 is an unclean shutdown");
    assert_eq!((e.kind, e.level), (EventKind::UncleanShutdown, Level::Fail));

    let boot = data("clean_boot.xml");
    for x in split_events(&boot) {
        assert!(parse_event_xml_with(x, cfg()).is_none());
    }
    assert!(parse_event_xml_with("garbage", cfg()).is_none());
}

#[test]
fn events_serialise_like_the_contract_fixture() {
    let a = run(
        &["whea47_core1.xml", "kp41_c8_freeze_2001.xml"],
        AnalyzerConfig {
            profile: profiles(),
            ..cfg()
        },
    );
    let json = serde_json::to_string(&a.events).unwrap();
    let back: Vec<Event> = serde_json::from_str(&json).unwrap();
    assert_eq!(back.len(), a.events.len());
    // unclean shutdowns carry no core/cpu/bank/status keys at all, as in fixtures/json/events.json
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let kp = v
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "unclean_shutdown")
        .unwrap();
    for k in ["core", "cpu", "bank", "bank_name", "status"] {
        assert!(kp.get(k).is_none(), "{k} should be absent");
    }
}

#[test]
fn watcher_replays_history_then_live_and_holds_a_lone_kp41() {
    let kp = data("kp41_c8_freeze_2001.xml");
    let xmls: Vec<String> = split_events(&kp).into_iter().map(str::to_string).collect();
    let kp41_only: Vec<String> = xmls
        .iter()
        .filter(|x| !x.contains("<EventID Qualifiers='32768'>6008<"))
        .cloned()
        .collect();
    let only_6008: Vec<String> = xmls
        .iter()
        .filter(|x| x.contains("<EventID Qualifiers='32768'>6008<"))
        .cloned()
        .collect();
    assert_eq!(only_6008.len(), 1);

    let mut src = FakeSource::new(kp41_only);
    src.queue_live(only_6008);
    let mut w = Watcher::new(
        src,
        AnalyzerConfig {
            profile: profiles(),
            ..cfg()
        },
    );
    // the boot is still in progress: the 6008 has not been written, so the KP41 is held back
    let now = utc("2026-11-30T13:13:56Z");
    assert!(w.start(None, now).unwrap().is_empty());
    // 6008 arrives: one merged event, not two
    let evs = w
        .step(
            std::time::Duration::from_millis(1),
            utc("2026-11-30T13:14:03Z"),
        )
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert!(evs[0]
        .detail
        .contains("Previous shutdown 20:01:27 unexpected (6008)"));
    // nothing more later
    assert!(w
        .step(
            std::time::Duration::from_millis(1),
            utc("2026-11-30T14:00:00Z")
        )
        .unwrap()
        .is_empty());
}

#[test]
fn watcher_releases_a_kp41_whose_6008_never_comes() {
    let kp = data("kp41_c8_freeze_2001.xml");
    let kp41_only: Vec<String> = split_events(&kp)
        .into_iter()
        .filter(|x| !x.contains(">6008<"))
        .map(str::to_string)
        .collect();
    let mut w = Watcher::new(FakeSource::new(kp41_only), cfg());
    assert!(w
        .start(None, utc("2026-11-30T13:13:56Z"))
        .unwrap()
        .is_empty());
    let evs = w
        .step(
            std::time::Duration::ZERO,
            utc("2026-11-30T13:13:54Z") + Duration::seconds(125),
        )
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert!(
        evs[0].detail.contains("No 6008 record seen"),
        "{}",
        evs[0].detail
    );
}

#[test]
fn watcher_ignores_records_it_has_seen() {
    let whea = data("whea47_core1.xml");
    let xmls: Vec<String> = split_events(&whea)
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut src = FakeSource::new(xmls.clone());
    src.queue_live(xmls); // a subscription that overlaps the query
    let mut w = Watcher::new(src, cfg());
    assert_eq!(
        w.start(None, utc("2026-12-01T00:00:00Z")).unwrap().len(),
        10
    );
    assert!(w
        .step(std::time::Duration::ZERO, utc("2026-12-01T00:00:00Z"))
        .unwrap()
        .is_empty());
}

#[test]
fn crumb_reports_match_core_catch_report_mode() {
    let logs = crumbs();
    // C8 run: stopped mid-run (the PC was powered off in its last second)
    let c8 = &logs[0];
    assert!(!c8.finished);
    assert_eq!(c8.profile, "C8");
    let last = c8.last.as_ref().unwrap();
    assert_eq!(
        (last.round, last.core, last.phase.as_deref(), last.sec),
        (Some(4), Some(7), Some("rest"), Some(6))
    );
    assert_eq!(last.time.to_rfc3339(), "2026-11-30T07:02:35.986+00:00");
    let rep = c8.report("catch-C8-20261130-132337.log");
    assert!(
        rep.contains("STOPPED MID-RUN") && rep.contains("last breadcrumbs:"),
        "{rep}"
    );
    assert_eq!(c8.tail.len(), 4);
    // smoke and C9 runs finished by themselves
    assert!(logs[1].finished && logs[2].finished);
    assert!(logs[1].report("x").contains("finished cleanly"));
    assert_eq!(logs[0].rounds, Some(4));
    assert_eq!(logs[0].cores.len(), 16);
}
