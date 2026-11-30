//! Synthetic records: logic checks for paths no real incident on this PC has produced yet
//! (fatal WHEA, a crash during a catch test, a user-initiated 1074). They are built in code and are
//! NOT exported log data; the real records are in `tests/data` and `tests/fixtures.rs`.
use super::*;
use crate::crumb::parse_catch_log;
use crate::whea::testkit::{build, generic_body, mca_body};
use crate::whea::{GUID_MCA, GUID_PROC_GENERIC};

fn cfg() -> AnalyzerConfig {
    AnalyzerConfig::with_offset_secs(7 * 3600)
}

fn rec(provider: &str, id: u32, rid: u64, time: &str, data: &[(&str, &str)]) -> LogRecord {
    let mut x = format!(
        "<Event xmlns=\"http://schemas.microsoft.com/win/2004/08/events/event\"><System><Provider Name=\"{provider}\"/><EventID>{id}</EventID><Level>4</Level><TimeCreated SystemTime=\"{time}\"/><EventRecordID>{rid}</EventRecordID><Channel>System</Channel><Computer>TESTPC</Computer></System><EventData>"
    );
    for (n, v) in data {
        x.push_str(&format!("<Data Name=\"{n}\">{v}</Data>"));
    }
    x.push_str("</EventData></Event>");
    parse_record(&x).unwrap()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

fn whea_rec(id: u32, rid: u64, time: &str, raw: &[u8]) -> LogRecord {
    rec(PROV_WHEA, id, rid, time, &[("RawData", &hex(raw))])
}

fn one(r: LogRecord) -> Event {
    let a = analyze_records(cfg(), vec![r]);
    assert_eq!(a.events.len(), 1);
    a.events.into_iter().next().unwrap()
}

/// 6008 with the two SYSTEMTIMEs Windows writes: local first, UTC second.
fn with_heartbeat(mut r: LogRecord, local: [u16; 8], utc: [u16; 8]) -> LogRecord {
    r.binary = Some(
        local
            .iter()
            .chain(utc.iter())
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    );
    r
}

#[test]
fn fatal_machine_check() {
    let raw = build(
        1,
        &[
            (GUID_PROC_GENERIC, generic_body(6)),
            (GUID_MCA, mca_body(6, 5, 0xBE00_0000_0000_0000)),
        ],
    );
    let e = one(whea_rec(18, 9, "2026-12-01T01:00:00Z", &raw));
    assert_eq!((e.kind, e.level), (EventKind::WheaFatal, Level::Fail));
    assert_eq!(e.title, "Fatal machine check (WHEA 18)");
    assert_eq!((e.core, e.cpu, e.bank), (Some(3), Some(6), Some(5)));
    assert_eq!(e.bank_name.as_deref(), Some("EX (execute)"));
    assert_eq!(e.status.as_deref(), Some("0xBE00000000000000"));
}

#[test]
fn uncorrected_bit_wins_over_a_corrected_severity() {
    let raw = build(2, &[(GUID_MCA, mca_body(0, 0, 0xB020_0000_0000_0175))]); // UC bit 61 set
    let e = one(whea_rec(47, 1, "2026-12-01T01:00:00Z", &raw));
    assert_eq!((e.kind, e.level), (EventKind::WheaFatal, Level::Fail));
    assert!(
        e.title.starts_with("Uncorrected machine check"),
        "{}",
        e.title
    );
}

#[test]
fn recoverable_is_not_called_corrected() {
    let raw = build(0, &[(GUID_MCA, mca_body(4, 7, 0x9C20_0000_0000_0010))]);
    let e = one(whea_rec(47, 1, "2026-12-01T01:00:00Z", &raw));
    assert_eq!(e.kind, EventKind::WheaFatal);
}

#[test]
fn non_core_corrected_error_has_no_core() {
    let raw = build(2, &[]);
    let e = one(whea_rec(17, 3, "2026-12-01T01:00:00Z", &raw));
    assert_eq!((e.kind, e.level), (EventKind::WheaCorrected, Level::Warn));
    assert_eq!(e.title, "Corrected hardware error (WHEA 17)");
    assert!(e.core.is_none() && e.status.is_none());
    assert!(e.detail.contains("not a core error"), "{}", e.detail);
}

#[test]
fn missing_or_bad_raw_data_falls_back_to_the_event_id() {
    let e = one(rec(PROV_WHEA, 47, 1, "2026-12-01T01:00:00Z", &[]));
    assert_eq!(e.kind, EventKind::WheaCorrected);
    assert!(e.detail.contains("No raw data"), "{}", e.detail);
    let e = one(rec(
        PROV_WHEA,
        18,
        2,
        "2026-12-01T01:00:00Z",
        &[("RawData", "0102")],
    ));
    assert_eq!(
        e.kind,
        EventKind::WheaFatal,
        "event id 18 is fatal even when the CPER cannot be read"
    );
    assert!(e.detail.contains("not decodable"), "{}", e.detail);
}

#[test]
fn apic_mismatch_is_reported_and_cpu_wins() {
    let raw = build(
        2,
        &[
            (GUID_PROC_GENERIC, generic_body(10)),
            (GUID_MCA, mca_body(2, 0, 0x9C20_4000_000D_0175)),
        ],
    );
    let e = one(whea_rec(47, 1, "2026-12-01T01:00:00Z", &raw));
    assert_eq!(e.core, Some(1));
    assert!(e.detail.contains("APIC id maps to core 5"), "{}", e.detail);
}

#[test]
fn bugcheck_is_reported() {
    let kp = rec(
        PROV_KPOWER,
        41,
        5,
        "2026-12-01T03:00:00Z",
        &[
            ("BugcheckCode", "159"),
            ("BugcheckParameter1", "0x3"),
            ("BugcheckParameter2", "0x1"),
            ("BugcheckParameter3", "0x2"),
            ("BugcheckParameter4", "0x4"),
            ("PowerButtonTimestamp", "0"),
            ("SleepInProgress", "2"),
        ],
    );
    let e = one(kp);
    assert!(
        e.detail
            .contains("Bugcheck 0x9F (parameters 0x3, 0x1, 0x2, 0x4)"),
        "{}",
        e.detail
    );
    assert!(
        e.detail.contains("during a sleep transition"),
        "{}",
        e.detail
    );
    assert!(e.detail.contains("No 6008 record seen"), "{}", e.detail);
}

#[test]
fn lone_6008_still_reports_an_unclean_shutdown() {
    let e = one(rec(PROV_EVENTLOG, 6008, 7, "2026-12-01T03:00:00Z", &[]));
    assert_eq!(e.kind, EventKind::UncleanShutdown);
    assert_eq!(e.title, "Unclean shutdown found at boot (EventLog 6008)");
    assert!(e.id.contains("x6008"));
}

#[test]
fn user_initiated_shutdown_is_not_flagged_as_power_button() {
    let recs = vec![
        rec(
            PROV_USER32,
            1074,
            1,
            "2026-12-01T03:00:00Z",
            &[
                (
                    "param1",
                    "C:\\Windows\\System32\\RuntimeBroker.exe (TESTPC)",
                ),
                ("param5", "restart"),
                ("param7", "TESTPC\\someone"),
            ],
        ),
        rec(PROV_EVENTLOG, 6006, 2, "2026-12-01T03:00:08Z", &[]),
    ];
    let a = analyze_records(cfg(), recs);
    assert!(a.events.is_empty());
    let done = a
        .timeline
        .iter()
        .find(|t| t.kind == TimelineKind::ShutdownComplete)
        .unwrap();
    assert!(!done.power_button);
    assert!(done.text.contains("orderly"), "{}", done.text);
}

#[test]
fn shutdown_requested_but_never_completed_is_called_out() {
    let recs = vec![
        rec(
            PROV_KGENERAL,
            12,
            1,
            "2026-12-01T02:00:00Z",
            &[("StartTime", "2026-12-01T02:00:00.0000000Z")],
        ),
        rec(
            PROV_USER32,
            1074,
            2,
            "2026-12-01T03:00:00Z",
            &[("param1", "x.exe"), ("param5", "restart"), ("param7", "u")],
        ),
        rec(
            PROV_KGENERAL,
            12,
            3,
            "2026-12-01T03:05:00Z",
            &[("StartTime", "2026-12-01T03:05:00.0000000Z")],
        ),
        rec(
            PROV_KPOWER,
            41,
            4,
            "2026-12-01T03:05:02Z",
            &[("BugcheckCode", "0")],
        ),
    ];
    let a = analyze_records(cfg(), recs);
    assert_eq!(a.events.len(), 1);
    assert!(
        a.events[0].detail.contains("never completed (no 6006)"),
        "{}",
        a.events[0].detail
    );
}

#[test]
fn crash_during_catch_test_names_the_core_under_test() {
    let off = FixedOffset::east_opt(7 * 3600).unwrap();
    let log = parse_catch_log(
        "10:05:00.000 START profile=T cores=4,5,6 rounds=2 sensors=True\r\n10:05:01.000 round=1 core=4 phase=full sec=1 vid=1\r\n10:06:10.000 round=1 core=5 phase=burst sec=3 vid=1.2 eff=3\r\n",
        chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        off,
    )
    .unwrap();
    assert!(!log.finished);
    // boot 10:00 local (03:00Z); catch test mid-run at 10:06:10 local (03:06:10Z); next boot 03:10Z
    let recs = vec![
        rec(
            PROV_KGENERAL,
            12,
            1,
            "2026-12-01T03:00:00Z",
            &[("StartTime", "2026-12-01T03:00:00.0000000Z")],
        ),
        rec(
            PROV_KGENERAL,
            12,
            2,
            "2026-12-01T03:10:00Z",
            &[("StartTime", "2026-12-01T03:10:00.0000000Z")],
        ),
        rec(
            PROV_KPOWER,
            41,
            3,
            "2026-12-01T03:10:02Z",
            &[("BugcheckCode", "0")],
        ),
        with_heartbeat(
            rec(PROV_EVENTLOG, 6008, 4, "2026-12-01T03:10:10Z", &[]),
            [2026, 12, 2, 1, 10, 6, 8, 0],
            [2026, 12, 2, 1, 3, 6, 8, 0],
        ),
    ];
    let a = analyze_records(
        AnalyzerConfig {
            crumbs: Some(vec![log]),
            ..cfg()
        },
        recs,
    );
    assert_eq!(a.events.len(), 1);
    let e = &a.events[0];
    assert_eq!(e.core, Some(5));
    assert!(e.detail.contains("core 5 was under test"), "{}", e.detail);
    assert!(
        e.detail.contains("round=1 core=5 phase=burst sec=3"),
        "{}",
        e.detail
    );
    assert!(
        e.detail.contains("6 min after boot (boot at 10:00:00)"),
        "{}",
        e.detail
    );
}

#[test]
fn whea_before_a_crash_is_counted() {
    let raw = build(2, &[(GUID_MCA, mca_body(2, 0, 0x9C20_4000_000D_0175))]);
    let recs = vec![
        rec(
            PROV_KGENERAL,
            12,
            1,
            "2026-12-01T02:00:00Z",
            &[("StartTime", "2026-12-01T02:00:00.0000000Z")],
        ),
        whea_rec(47, 2, "2026-12-01T02:40:00Z", &raw),
        rec(
            PROV_KGENERAL,
            12,
            3,
            "2026-12-01T03:00:00Z",
            &[("StartTime", "2026-12-01T03:00:00.0000000Z")],
        ),
        rec(
            PROV_KPOWER,
            41,
            4,
            "2026-12-01T03:00:02Z",
            &[("BugcheckCode", "0")],
        ),
        with_heartbeat(
            rec(PROV_EVENTLOG, 6008, 5, "2026-12-01T03:00:10Z", &[]),
            [2026, 12, 2, 1, 9, 50, 0, 0],
            [2026, 12, 2, 1, 2, 50, 0, 0],
        ),
    ];
    let a = analyze_records(cfg(), recs);
    let e = a
        .events
        .iter()
        .find(|e| e.kind == EventKind::UncleanShutdown)
        .unwrap();
    assert!(
        e.detail
            .contains("1 WHEA record(s) in the 30 min before, core 1"),
        "{}",
        e.detail
    );
}

#[test]
fn profile_tags() {
    let t = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
    assert_eq!(ProfileTag::None.at(t("2026-12-01T00:00:00Z")), None);
    assert_eq!(
        ProfileTag::Fixed("C9".into())
            .at(t("2020-01-01T00:00:00Z"))
            .as_deref(),
        Some("C9")
    );
    let tl = ProfileTag::Timeline(vec![
        (t("2026-12-01T10:00:00Z"), "B".into()),
        (t("2026-12-01T00:00:00Z"), "A".into()),
    ]);
    assert_eq!(tl.at(t("2026-11-30T00:00:00Z")), None);
    assert_eq!(tl.at(t("2026-12-01T05:00:00Z")).as_deref(), Some("A"));
    assert_eq!(tl.at(t("2026-12-01T10:00:00Z")).as_deref(), Some("B"));
}

#[test]
fn systemtime_decode() {
    let b: Vec<u8> = [2026u16, 11, 1, 30, 13, 1, 27, 728]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    assert_eq!(
        systemtime_utc(&b).unwrap().to_rfc3339(),
        "2026-11-30T13:01:27.728+00:00"
    );
    assert!(systemtime_utc(&b[..10]).is_none());
    assert!(systemtime_utc(&[0u8; 16]).is_none());
}

#[test]
fn resume_falls_back_to_the_time_change_record_without_power_troubleshooter() {
    // KP42 sleep 09:00Z, Kernel-General 1 (Reason 2 = resume) NewTime 09:30Z, no Power-Troubleshooter 1.
    let recs = vec![
        rec(
            PROV_KGENERAL,
            12,
            1,
            "2026-12-01T08:00:00Z",
            &[("StartTime", "2026-12-01T08:00:00.0000000Z")],
        ),
        rec(
            PROV_KPOWER,
            42,
            2,
            "2026-12-01T09:00:00Z",
            &[("TargetState", "4")],
        ),
        rec(
            PROV_KGENERAL,
            1,
            3,
            "2026-12-01T09:30:00Z",
            &[("Reason", "2"), ("NewTime", "2026-12-01T09:30:00.0000000Z")],
        ),
        rec(
            PROV_KGENERAL,
            12,
            4,
            "2026-12-01T10:30:00Z",
            &[("StartTime", "2026-12-01T10:30:00.0000000Z")],
        ),
        rec(
            PROV_KPOWER,
            41,
            5,
            "2026-12-01T10:30:02Z",
            &[("BugcheckCode", "0")],
        ),
        with_heartbeat(
            rec(PROV_EVENTLOG, 6008, 6, "2026-12-01T10:30:10Z", &[]),
            [2026, 12, 2, 1, 17, 12, 0, 0],
            [2026, 12, 2, 1, 10, 12, 0, 0],
        ),
    ];
    let a = analyze_records(cfg(), recs);
    assert_eq!(a.events.len(), 1);
    assert!(
        a.events[0]
            .detail
            .contains("42 min after resume from sleep (resume at 16:30:00)"),
        "{}",
        a.events[0].detail
    );
}
