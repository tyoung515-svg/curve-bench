//! Import of the two exported ledgers. The real-data tests read `CB_LEDGER_EXPORT` (env var only) and SKIP, not fail,
//! when it is unset or missing; the synthetic tests build a small export in a temp folder and always run.

use cb_ledger::import::{build_rows, import_dir, ImportOptions};
use cb_ledger::{Ledger, Query};
use cb_types::LedgerRow;
use chrono::{FixedOffset, NaiveDate};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn opts() -> ImportOptions {
    ImportOptions {
        utc_offset: FixedOffset::east_opt(7 * 3600).unwrap(),
        day1: NaiveDate::from_ymd_opt(2026, 11, 29).unwrap(),
    }
}

fn export_dir() -> Option<PathBuf> {
    let Some(p) = std::env::var_os("CB_LEDGER_EXPORT").map(PathBuf::from) else {
        eprintln!("SKIP: CB_LEDGER_EXPORT is not set");
        return None;
    };
    if p.join("old").join("runs").is_dir() && p.join("public").is_dir() {
        Some(p)
    } else {
        eprintln!(
            "SKIP: no ledger export at {} (set CB_LEDGER_EXPORT)",
            p.display()
        );
        None
    }
}

fn fixture_rows() -> Vec<LedgerRow> {
    let text = std::fs::read_to_string(format!(
        "{}/../../fixtures/json/ledger.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

// ---------- real data ----------

#[test]
fn real_export_counts_match_and_reimport_adds_nothing() {
    let Some(dir) = export_dir() else { return };
    let mut l = Ledger::open_in_memory().unwrap();
    let rep = import_dir(&mut l, &dir, &opts()).unwrap();

    // sources: 24 run files, 11 profile files (B0, C1-C9, H1), 7 phone boots (C3-C9) with 21 notes, 1 memory boot with 2 notes
    assert_eq!(
        (
            rep.runs_read,
            rep.old_profiles_read,
            rep.public_boots_read,
            rep.memory_boots_read,
            rep.public_notes_read
        ),
        (24, 11, 7, 1, 23)
    );
    // rows: 24 runs; 11 old profiles (7 of them also in the phone document, merged) + memory profile M0; 21 + 2 notes
    assert_eq!(rep.built.run, 24);
    assert_eq!(rep.built.profile, 12);
    assert_eq!(rep.built.event, 24); // 23 notes + the memory kit row
    assert!(rep.memory_kit_read);
    assert_eq!(rep.inserted, rep.built);
    assert_eq!(
        (
            l.count(Some("run")).unwrap(),
            l.count(Some("profile")).unwrap(),
            l.count(Some("event")).unwrap()
        ),
        (24, 12, 24)
    );
    assert_eq!(l.count(None).unwrap(), 60);
    assert_eq!(
        rep.merged_profiles,
        ["C3", "C4", "C5", "C6", "C7", "C8", "C9"]
    );
    assert!(rep.conflicts.is_empty(), "{:#?}", rep.conflicts);
    assert!(rep.warnings.is_empty(), "{:#?}", rep.warnings);

    // again: nothing is added, nothing differs
    let again = import_dir(&mut l, &dir, &opts()).unwrap();
    assert_eq!(again.inserted.total(), 0);
    assert_eq!(again.already_present, rep.built);
    assert!(again.differs_from_stored.is_empty());
    assert_eq!(l.count(None).unwrap(), 60);
}

#[test]
fn real_export_c9_has_its_co_and_shaper_like_the_contract_fixture() {
    let Some(dir) = export_dir() else { return };
    let mut l = Ledger::open_in_memory().unwrap();
    import_dir(&mut l, &dir, &opts()).unwrap();

    let c9 = l.get("C9").unwrap().expect("C9 profile row");
    assert_eq!(c9.kind, "profile");
    assert_eq!(c9.profile.as_deref(), Some("C9"));
    assert_eq!(c9.ts, "2026-11-30T20:13:00+07:00");
    let co: Vec<i64> = c9.data["co"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(
        co,
        [-26, -26, -26, -26, -25, -25, -25, -25, -21, -22, -22, -21, -24, -24, -21, -21]
    );
    assert_eq!(
        c9.data["shaper"],
        json!([
            [20, 20, 10],
            [20, 20, 5],
            [20, 5, 3],
            [18, 0, -2],
            [18, -2, -4]
        ])
    );

    // everything the fixture's C9 row says, the imported row says too
    let fx = fixture_rows().into_iter().find(|r| r.id == "C9").unwrap();
    for k in ["parent", "co", "pbo", "shaper", "status"] {
        assert_eq!(c9.data[k], fx.data[k], "data.{k}");
    }
    assert_eq!((c9.ts.as_str(), c9.profile), (fx.ts.as_str(), fx.profile));

    // original (legacy-shaped) fields survive verbatim
    assert_eq!(c9.data["orig"]["pbo"]["ppt"], 225);
    assert_eq!(
        c9.data["orig"]["cs"]["max"],
        json!({"hi": -4, "lo": 18, "mid": -2})
    );
    assert_eq!(c9.data["name"], "C9");
    assert!(c9.data["note"]
        .as_str()
        .unwrap()
        .contains("Shaper READ FROM THE BIOS NVRAM"));
    assert_eq!(
        c9.data["public"]["agrees_with_old"],
        json!(["co", "shaper"])
    );
    assert_eq!(c9.data["public"]["when_ts"], "2026-11-30T20:13:00+07:00");
    assert_eq!(
        c9.data["public"]["event_ids"],
        json!(["C9-ev1", "C9-ev2", "C9-ev3"])
    );

    // the two run rows the fixture shows
    for id in ["c9-catch-2021", "c8-freeze-2001"] {
        let (got, want) = (
            l.get(id).unwrap().unwrap(),
            fixture_rows().into_iter().find(|r| r.id == id).unwrap(),
        );
        assert_eq!(
            (got.kind.as_str(), got.ts.as_str(), got.profile.as_deref()),
            (
                want.kind.as_str(),
                want.ts.as_str(),
                want.profile.as_deref()
            )
        );
        assert_eq!(got.data["bench"], want.data["bench"]);
        assert_eq!(got.data["result"], want.data["result"]);
    }
}

#[test]
fn real_export_keeps_every_run_field_and_orders_by_time() {
    let Some(dir) = export_dir() else { return };
    let mut l = Ledger::open_in_memory().unwrap();
    import_dir(&mut l, &dir, &opts()).unwrap();
    for f in std::fs::read_dir(dir.join("old").join("runs")).unwrap() {
        let p = f.unwrap().path();
        let orig: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        let id = p.file_stem().unwrap().to_string_lossy().to_string();
        let row = l
            .get(&id)
            .unwrap()
            .unwrap_or_else(|| panic!("run {id} missing"));
        assert_eq!(row.data, orig, "run {id} must be stored 1:1");
        assert_eq!(row.profile.as_deref(), orig["profile"].as_str());
    }
    let runs = l
        .query(&Query {
            kind: Some("run".into()),
            oldest_first: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(runs.first().unwrap().id, "h1-r23-memory"); // 2026-11-28, before the move
    assert_eq!(runs.last().unwrap().id, "c9-catch-2021");
}

#[test]
fn real_export_profile_timeline_for_the_events_crate() {
    let Some(dir) = export_dir() else { return };
    let mut l = Ledger::open_in_memory().unwrap();
    import_dir(&mut l, &dir, &opts()).unwrap();
    let tl = l.profile_timeline().unwrap();
    let names: Vec<&str> = tl.iter().map(|(_, n)| n.as_str()).collect();
    assert!(
        !names.contains(&"C1") && !names.contains(&"C2"),
        "drafts were never entered: {names:?}"
    );
    let at = |n: &str| tl.iter().find(|(_, p)| p == n).unwrap().0.to_rfc3339();
    assert_eq!(at("C8"), "2026-11-30T06:03:00+00:00"); // 13:03 local boot
    assert_eq!(at("C9"), "2026-11-30T13:13:00+00:00"); // 20:13 local boot
                                                       // boot times from the phone document match the Kernel-General 12 records of this PC (checked by hand: 19:14:46, 20:44:06, 21:29:56, 11:47:51)
    assert_eq!(at("C4"), "2026-11-29T12:14:00+00:00");
    assert_eq!(at("C7"), "2026-11-30T04:47:00+00:00");
}

#[test]
fn real_export_phone_notes_become_event_rows() {
    let Some(dir) = export_dir() else { return };
    let mut l = Ledger::open_in_memory().unwrap();
    import_dir(&mut l, &dir, &opts()).unwrap();
    let c8 = l
        .query(&Query {
            kind: Some("event".into()),
            profile: Some("C8".into()),
            oldest_first: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(c8.len(), 5);
    assert_eq!(c8[0].id, "C8-ev1");
    assert_eq!(c8.iter().filter(|r| r.data["t"] == "crash").count(), 2);
    assert!(c8
        .iter()
        .all(|r| r.data["ts_precision"] == "boot" && r.ts == "2026-11-30T13:03:00+07:00"));
    let m0 = l.get("M0").unwrap().unwrap();
    assert_eq!(m0.data["domain"], "memory");
    assert_eq!(m0.data["rate"], 5600);
    // M0 is a memory boot: on the memory timeline, never on the CPU one
    assert!(!l.profile_timeline().unwrap().iter().any(|(_, n)| n == "M0"));
    assert_eq!(l.memory_timeline().unwrap().iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["M0"]);
    let kit = l.get("mem-kit").unwrap().unwrap();
    assert_eq!((kit.kind.as_str(), kit.data["t"].as_str()), ("event", Some("kit")));
    assert_eq!(kit.data["kit"]["part"], "KF556C40-32");
    assert_eq!(kit.data["kit"]["pmax"], 1.35);
    assert_eq!(kit.ts, "2026-11-30T13:42:00+07:00");
}

// ---------- synthetic exports ----------

fn write(dir: &Path, rel: &str, v: &Value) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, serde_json::to_vec_pretty(v).unwrap()).unwrap();
}

fn old_profile(id: &str, co: Value) -> Value {
    json!({"id": id, "name": id, "co": co, "created": "2026-11-29T11:36:00Z", "parent": null, "status": "failed", "note": "n",
           "pbo": {"boost": 0, "coMode": "Per Core", "edc": 215, "mode": "Manual", "ppt": 220, "scalar": null, "tdc": 190, "thermal": 92}, "cs": {}})
}

fn mini_export(dir: &Path) {
    write(
        dir,
        "old/runs/r1.json",
        &json!({"at": "2026-11-29T12:00:00Z", "bench": "R23 Multi", "profile": "P1", "result": "pass", "score": 1.5, "source": "agent"}),
    );
    write(
        dir,
        "old/runs/r2.json",
        &json!({"at": "2026-11-29T12:00:00.250Z", "bench": "CB26", "profile": "P1", "result": "na", "score": null, "source": "phone"}),
    );
    write(dir, "old/runs/broken.json", &json!({"bench": "no time"}));
    write(
        dir,
        "old/profiles/P1.json",
        &old_profile("P1", json!([-10, -11])),
    );
    write(
        dir,
        "old/profiles/P2.json",
        &old_profile("P2", json!([-5, -5])),
    );
    write(
        dir,
        "public/data/users/me/tune.json",
        &json!({
            "boots": [
                {"id": "P1", "when": "Day 1, 18:36", "co": [-10, -11], "ev": [{"core": 1, "t": "whea", "text": "x"}]},
                {"id": "P2", "when": "Day 1, 19:00", "co": [-6, -5], "ev": []},
                {"id": "P3", "when": "Day 2, 08:00", "co": [-1], "shaper": [[1, 2, 3]], "ev": []},
                {"id": "P4", "when": "someday", "co": [], "ev": []}
            ],
            "mem": {"boots": []}, "limits": {}, "stage": 1
        }),
    );
}

#[test]
fn conflicts_are_reported_not_resolved() {
    let tmp = tempfile::tempdir().unwrap();
    mini_export(tmp.path());
    let mut l = Ledger::open_in_memory().unwrap();
    let rep = import_dir(&mut l, tmp.path(), &opts()).unwrap();

    assert_eq!(rep.conflicts.len(), 1);
    let c = &rep.conflicts[0];
    assert_eq!((c.id.as_str(), c.field.as_str()), ("P2", "co"));
    assert_eq!((&c.old, &c.public), (&json!([-5, -5]), &json!([-6, -5])));
    // the row keeps the old value as the main one, with both copies listed
    let p2 = l.get("P2").unwrap().unwrap();
    assert_eq!(p2.data["co"], json!([-5, -5]));
    assert_eq!(p2.data["conflicts"][0]["public"], json!([-6, -5]));
    assert_eq!(p2.data["public"]["agrees_with_old"], json!([]));
    // P1 agrees
    assert_eq!(
        l.get("P1").unwrap().unwrap().data["public"]["agrees_with_old"],
        json!(["co"])
    );
    assert!(l
        .get("P1")
        .unwrap()
        .unwrap()
        .data
        .get("conflicts")
        .is_none());
}

#[test]
fn phone_only_profiles_bad_stamps_and_unreadable_files() {
    let tmp = tempfile::tempdir().unwrap();
    mini_export(tmp.path());
    let mut l = Ledger::open_in_memory().unwrap();
    let rep = import_dir(&mut l, tmp.path(), &opts()).unwrap();

    // P3 exists only in the phone document: its own co/shaper are the only copy
    let p3 = l.get("P3").unwrap().unwrap();
    assert_eq!(p3.ts, "2026-11-30T08:00:00+07:00");
    assert_eq!(
        (&p3.data["co"], &p3.data["shaper"]),
        (&json!([-1]), &json!([[1, 2, 3]]))
    );
    // P4's stamp does not parse and it has no other time: skipped with a warning, import carries on
    assert!(l.get("P4").unwrap().is_none());
    assert!(
        rep.warnings.iter().any(|w| w.contains("P4")),
        "{:?}",
        rep.warnings
    );
    // a run without `at` is skipped and said so
    assert!(l.get("broken").unwrap().is_none());
    assert!(
        rep.warnings.iter().any(|w| w.contains("broken")),
        "{:?}",
        rep.warnings
    );
    assert_eq!((rep.runs_read, l.count(Some("run")).unwrap()), (3, 2));
    // sub-second times keep their precision; instants are shown in the PC offset
    assert_eq!(
        l.get("r2").unwrap().unwrap().ts,
        "2026-11-29T19:00:00.250+07:00"
    );
    assert_eq!(
        l.get("r1").unwrap().unwrap().ts,
        "2026-11-29T19:00:00+07:00"
    );
    assert!(rep.not_imported.iter().any(|n| n == "limits"));
}

#[test]
fn reimport_reports_rows_whose_source_changed_without_touching_them() {
    let tmp = tempfile::tempdir().unwrap();
    mini_export(tmp.path());
    let mut l = Ledger::open_in_memory().unwrap();
    import_dir(&mut l, tmp.path(), &opts()).unwrap();
    let before = l.get("r1").unwrap().unwrap();

    write(
        tmp.path(),
        "old/runs/r1.json",
        &json!({"at": "2026-11-29T12:00:00Z", "bench": "R23 Multi", "profile": "P1", "result": "FAIL", "score": 1.5, "source": "agent"}),
    );
    write(
        tmp.path(),
        "old/runs/r3.json",
        &json!({"at": "2026-11-29T13:00:00Z", "bench": "new", "profile": "P1", "result": "pass", "score": 2, "source": "agent"}),
    );
    let rep = import_dir(&mut l, tmp.path(), &opts()).unwrap();
    assert_eq!(rep.inserted.run, 1, "only the new run is added");
    assert_eq!(rep.differs_from_stored, ["r1"]);
    assert_eq!(
        l.get("r1").unwrap().unwrap().data,
        before.data,
        "the stored row is never rewritten"
    );
}

#[test]
fn a_partial_export_and_bad_folders() {
    // runs only
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "old/runs/r1.json",
        &json!({"at": "2026-11-29T12:00:00Z", "bench": "b", "profile": "P1", "result": "pass"}),
    );
    let mut l = Ledger::open_in_memory().unwrap();
    let rep = import_dir(&mut l, tmp.path(), &opts()).unwrap();
    assert_eq!(
        (rep.inserted.run, rep.inserted.profile, rep.inserted.event),
        (1, 0, 0)
    );
    // the old/ folder itself, with a UTF-8 BOM on the file
    let tmp2 = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp2.path().join("runs")).unwrap();
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend(br#"{"at":"2026-11-29T12:00:00Z","bench":"b","profile":"P9","result":"pass"}"#);
    std::fs::write(tmp2.path().join("runs").join("bom.json"), bytes).unwrap();
    let rep = import_dir(&mut l, tmp2.path(), &opts()).unwrap();
    assert_eq!(rep.inserted.run, 1);
    // nothing there at all
    let empty = tempfile::tempdir().unwrap();
    assert!(build_rows(empty.path(), &opts()).is_err());
    // damaged JSON names the file
    let bad = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(bad.path().join("old").join("runs")).unwrap();
    std::fs::write(bad.path().join("old").join("runs").join("x.json"), "{nope").unwrap();
    let err = import_dir(&mut l, bad.path(), &opts())
        .unwrap_err()
        .to_string();
    assert!(err.contains("x.json"), "{err}");
    // a failed import stores nothing
    assert_eq!(l.count(None).unwrap(), 2);
}
