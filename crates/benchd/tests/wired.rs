//! The real backends behind benchd's methods: cb-bios (reading a saved dump through `FileSource`, never firmware),
//! cb-ledger (a temp database, filled by `benchd import-ledger` from the real export) and cb-events (canned event XML, tagged
//! from that ledger). Everything goes through the real request handler, like `tests/methods.rs`.
//!
//! Tests that need the hardware-derived fixtures (`CB_FIXTURES`) or the old ledger export (`CB_LEDGER_EXPORT`) print `SKIP`
//! and pass when they are missing. Nothing here touches NVRAM, the bridge, the SMU or the machine's own ledger.

use benchd::backends::*;
use benchd::bios_real::{load_layouts, CbBiosReader, LayoutsLocation};
use benchd::daemon::{Daemon, DaemonConfig, Session};
use benchd::events_real::CbEventSource;
use benchd::fakes::*;
use benchd::ledger_real::CbLedger;
use benchd::paths::DataDir;
use benchd::server::handle_line;
use cb_bios::FileSource;
use cb_events::{FakeSource, LogSource};
use cb_types::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::sync::mpsc;

const GOLDEN_CO: [i32; 16] = [-26, -26, -26, -26, -25, -25, -25, -25, -21, -22, -22, -21, -24, -24, -21, -21];
const GOLDEN_SHAPER: [[i32; 3]; 5] = [[20, 20, 10], [20, 20, 5], [20, 5, 3], [18, 0, -2], [18, -2, -4]];

// ---------- fixtures ----------

fn nvram_dir() -> Option<PathBuf> {
    let Some(base) = std::env::var_os("CB_FIXTURES").map(PathBuf::from) else {
        eprintln!("SKIP: CB_FIXTURES is not set");
        return None;
    };
    let dir = base.join("nvram");
    if dir.join("VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin").is_file() {
        Some(dir)
    } else {
        eprintln!("SKIP: no NVRAM dump under {} (set CB_FIXTURES)", dir.display());
        None
    }
}

fn ledger_export() -> Option<PathBuf> {
    let Some(p) = std::env::var_os("CB_LEDGER_EXPORT").map(PathBuf::from) else {
        eprintln!("SKIP: CB_LEDGER_EXPORT is not set");
        return None;
    };
    if p.is_dir() {
        Some(p)
    } else {
        eprintln!("SKIP: no ledger export at {} (set CB_LEDGER_EXPORT)", p.display());
        None
    }
}

fn repo_layouts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("layouts")
}

fn event_xml(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("events").join("tests").join("data").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

// ---------- rig ----------

fn asus(bios: &str) -> Option<BoardInfo> {
    Some(BoardInfo { vendor: "ASUSTeK COMPUTER INC.".into(), model: "ROG STRIX X870-F GAMING WIFI".into(), bios_version: bios.into(), bios_date: Some("2025-11-12".into()) })
}

fn bios_reader(source: Box<dyn cb_bios::VarSource + Send + Sync>, bios_version: &'static str) -> Arc<dyn BiosReader> {
    let loc = LayoutsLocation::Explicit(repo_layouts());
    Arc::new(CbBiosReader::new(load_layouts(&loc), loc.describe(), source, Box::new(move || asus(bios_version))))
}

struct Rig {
    d: Arc<Daemon>,
    s: Arc<Session>,
    bridge: Arc<FakeBridge>,
    next_id: u64,
    _rx: mpsc::Receiver<String>,
}

/// Fake bridge (16 cores, as the fixtures say) and fake bench; the three real backends are the caller's.
fn rig(bios: Arc<dyn BiosReader>, events: Arc<dyn EventSource>, ledger: Arc<dyn Ledger>) -> Rig {
    let bridge = Arc::new(FakeBridge::new());
    let backends = Backends { bridge: bridge.clone(), bios, events, ledger, bench: Arc::new(FakeBenchRunner::new(None)) };
    let mut cfg = DaemonConfig::new(DataDir::new("unused-in-memory"));
    cfg.persist = false;
    let d = Daemon::new(cfg, backends); // not started: no pollers, no live event watch
    let (tx, rx) = mpsc::channel(64);
    let s = Session::new(d.hub.new_id(), tx);
    d.hub.add(s.clone());
    Rig { d, s, bridge, next_id: 1, _rx: rx }
}

impl Rig {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        let resp = handle_line(&self.d, &self.s, line.as_bytes()).await.expect("a request with an id is answered");
        serde_json::from_str(&resp).unwrap()
    }
    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("error").is_none(), "{method} failed: {v}");
        assert_eq!(v["result"]["v"], 1);
        v["result"].clone()
    }
    async fn err(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("result").is_none(), "{method} should have failed: {}", v.to_string().chars().take(300).collect::<String>());
        assert_eq!(v["error"]["data"]["v"], 1);
        v["error"].clone()
    }
}

fn setting<'a>(t: &'a BiosTune, form: &str, prompt: &str) -> &'a BiosSetting {
    let hits: Vec<_> = t.settings.iter().filter(|s| s.form == form && s.prompt == prompt).collect();
    assert_eq!(hits.len(), 1, "{form} / {prompt}: {} entries", hits.len());
    hits[0]
}

// ====================================================================================================
// BIOS reader
// ====================================================================================================

#[tokio::test(flavor = "multi_thread")]
async fn tune_bios_through_the_method_reproduces_the_golden_c9_values() {
    let Some(dir) = nvram_dir() else { return };
    // Pin the C9 dump: FileSource::dir takes the newest file, and later boots (C10: core 1 = -25) add newer dumps.
    let golden = dir.join("VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin");
    let mut r = rig(bios_reader(Box::new(FileSource::file(golden)), "1804"), Arc::new(FakeEventSource::new(None)), Arc::new(FakeLedger::new()));

    // system.info: probed reality. The read worked, so nvram_read is true; the layout comes from the board + BIOS version.
    let info: SystemInfo = serde_json::from_value(r.ok("system.info", json!({})).await).unwrap();
    assert!(info.caps.nvram_read);
    assert_eq!(info.caps.ifr_layout.as_deref(), Some("asus-ocmr/1804"));
    assert_eq!(info.cpu.cores, 16);
    assert!(!info.caps.co_write && !info.caps.pbo_write && !info.caps.shaper_write);
    // the SMU lamp on the owner's PC: the (fake) SMU reads CO and PBO limits but not Curve Shaper, the real BIOS reader supplies the Shaper: green
    let st: StatusResult = serde_json::from_value(r.ok("status.get", json!({})).await).unwrap();
    let smu = st.components.iter().find(|c| c.id == "smu").unwrap();
    assert_eq!((smu.state, smu.detail.as_str()), (ComponentState::Ok, "CO from SMU, Shaper from BIOS (SMU 98.82.0)."));

    let res = r.ok("tune.bios", json!({})).await;
    let t: BiosTune = serde_json::from_value(res).unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(&t.read_at).is_ok(), "read_at is RFC 3339 with an offset: {}", t.read_at);
    assert_eq!((t.bios_version.as_str(), t.var.as_str(), t.layout.as_str()), ("1804", "VARSTORE_OCMR_SETTINGS_NAME", "asus-ocmr/1804"));
    assert_eq!(t.guid, "A3A3B874-7636-4182-BA1E-F52C584494E3");
    assert_eq!(t.co_mode.as_deref(), Some("Per Core"));
    assert_eq!(t.co.as_deref(), Some(&GOLDEN_CO[..]), "CO, 16 cores");
    let pbo = t.pbo.as_ref().expect("pbo");
    assert_eq!((pbo.ppt_w, pbo.tdc_a, pbo.edc_a, pbo.scalar, pbo.tctl_max_c, pbo.boost_override_mhz), (Some(225.0), Some(195.0), Some(220.0), Some(7.0), Some(95.0), Some(0)));
    let grid = t.shaper.as_ref().expect("shaper");
    for (i, row) in GOLDEN_SHAPER.iter().enumerate() {
        for (j, v) in row.iter().enumerate() {
            assert_eq!((grid[i][j].state, grid[i][j].value), (CellState::Enabled, Some(*v)), "shaper {i},{j}");
        }
    }
    assert_eq!(setting(&t, "Advanced Memory Voltages", "Memory VDD Voltage").text, "1.25000");
    assert_eq!(setting(&t, "Advanced Memory Voltages", "Memory VDDQ Voltage").text, "1.25000");
    for (p, text) in [("Tcl", "40"), ("Trcd", "40"), ("Trp", "40"), ("Tras", "80"), ("Refresh Interval", "Auto")] {
        assert_eq!(setting(&t, "DRAM Timing Control", p).text, text, "{p}");
    }
    assert_eq!(setting(&t, "Precision Boost Overdrive", "PPT Limit").text, "225");
    assert!(t.settings.iter().all(|s| s.form != cb_bios::DECODER_FORM), "no decoder notes on the golden dump");

    // and it is the contract's own example (fixtures/json/bios_tune.json): co, pbo, shaper equal
    let fx: BiosTune = serde_json::from_str(FIX_BIOS_TUNE).unwrap();
    let (ours, theirs) = (serde_json::to_value(&t).unwrap(), serde_json::to_value(&fx).unwrap());
    for k in ["co_mode", "co", "pbo", "shaper"] {
        assert_eq!(ours[k], theirs[k], "{k} differs from fixtures/json/bios_tune.json");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_core_count_co_stays_null_and_says_why() {
    let Some(dir) = nvram_dir() else { return };
    let mut r = rig(bios_reader(Box::new(FileSource::dir(dir)), "1804"), Arc::new(FakeEventSource::new(None)), Arc::new(FakeLedger::new()));
    // no bridge: system.info cannot learn the core count, so the decoder is not told one
    r.bridge.set_down(true);
    let t: BiosTune = serde_json::from_value(r.ok("tune.bios", json!({})).await).unwrap();
    assert_eq!(t.co, None, "no core count, no CO list (the variable holds 64 slots; guessing would invent zeros)");
    assert!(t.settings.iter().any(|s| s.form == cb_bios::DECODER_FORM && s.text.contains("core count")), "{:?}", t.settings.iter().filter(|s| s.form == cb_bios::DECODER_FORM).collect::<Vec<_>>());
    // everything that does not depend on it is still decoded
    assert_eq!(t.pbo.as_ref().unwrap().ppt_w, Some(225.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unmapped_bios_is_unsupported_everywhere_and_never_fake() {
    // The dump is fine, the BIOS version is not one we have a layout for: nothing is decoded with the nearest layout.
    let dir = nvram_dir().unwrap_or_else(|| PathBuf::from("no-dump-needed-for-this-test"));
    let mut r = rig(bios_reader(Box::new(FileSource::dir(dir)), "9999"), Arc::new(FakeEventSource::new(None)), Arc::new(FakeLedger::new()));
    let info: SystemInfo = serde_json::from_value(r.ok("system.info", json!({})).await).unwrap();
    assert_eq!(info.caps.ifr_layout, None);
    assert!(!info.caps.nvram_read, "no layout, so no variable to read, so nothing was read");
    assert_eq!(info.board.bios_version, "9999");
    let e = r.err("tune.bios", json!({})).await;
    assert_eq!(e["code"], err::UNSUPPORTED);
    let m = e["message"].as_str().unwrap();
    assert!(m.contains("not mapped") && m.contains("9999"), "{m}");
    // the BIOS lamp: with the dump the variable reads but nothing can be decoded (amber, says why); without it nothing is available (grey)
    let s: StatusResult = serde_json::from_value(r.ok("status.get", json!({})).await).unwrap();
    let bios = s.components.iter().find(|c| c.id == "bios").unwrap();
    if nvram_dir().is_some() {
        assert_eq!(bios.state, ComponentState::Warn, "{}", bios.detail);
        assert!(bios.detail.contains("no layout for BIOS 9999"), "{}", bios.detail);
    } else {
        assert_eq!(bios.state, ComponentState::Off, "{}", bios.detail);
    }
    // the SMU lamp: no layout, so the BIOS cannot supply the Curve Shaper the SMU cannot read: amber, and it says so
    let smu = s.components.iter().find(|c| c.id == "smu").unwrap();
    assert_eq!(smu.state, ComponentState::Warn, "{}", smu.detail);
    assert!(smu.detail.contains("Curve Shaper read is not supported on SMU 98.82.0") && smu.detail.ends_with("The BIOS settings do not provide it either."), "{}", smu.detail);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_nvram_keeps_the_layout_but_not_the_capability() {
    // Board and layout are known; the variable cannot be read (not elevated, no dump): nvram_read must say false.
    let nowhere = std::env::temp_dir().join(format!("curve-bench-no-dump-{}.bin", std::process::id()));
    let mut r = rig(bios_reader(Box::new(FileSource::file(nowhere)), "1804"), Arc::new(FakeEventSource::new(None)), Arc::new(FakeLedger::new()));
    let info: SystemInfo = serde_json::from_value(r.ok("system.info", json!({})).await).unwrap();
    assert!(!info.caps.nvram_read);
    assert_eq!(info.caps.ifr_layout.as_deref(), Some("asus-ocmr/1804"));
    let e = r.err("tune.bios", json!({})).await;
    assert_eq!(e["code"], err::UNSUPPORTED);
    assert!(e["message"].as_str().unwrap().contains("cannot read VARSTORE_OCMR_SETTINGS_NAME"), "{e}");
    // the BIOS lamp: a layout matched, the read fails: a fault that says what could not be read
    let s: StatusResult = serde_json::from_value(r.ok("status.get", json!({})).await).unwrap();
    let bios = s.components.iter().find(|c| c.id == "bios").unwrap();
    assert_eq!(bios.state, ComponentState::Fail);
    assert!(bios.detail.starts_with("Cannot read the BIOS settings (NVRAM)") && bios.detail.contains("VARSTORE_OCMR_SETTINGS_NAME"), "{}", bios.detail);
    // the SMU lamp: the NVRAM cannot be read, so the Shaper is nowhere: amber (not red: the SMU itself reads CO and PBO limits)
    let smu = s.components.iter().find(|c| c.id == "smu").unwrap();
    assert_eq!(smu.state, ComponentState::Warn, "{}", smu.detail);
    assert!(smu.detail.contains("The BIOS settings do not provide it either."), "{}", smu.detail);
}

// ====================================================================================================
// Ledger: the real import, then the methods
// ====================================================================================================

fn import(export: &Path, db: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_benchd"))
        .args(["import-ledger"])
        .arg(export)
        .arg("--db")
        .arg(db)
        .args(["--utc-offset", "+07:00"])
        .output()
        .expect("run benchd import-ledger");
    assert!(out.status.success(), "import-ledger failed: {}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("report is not JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)))
}

fn instant(ts: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(ts).unwrap().with_timezone(&chrono::Utc)
}

#[tokio::test(flavor = "multi_thread")]
async fn ledger_round_trip_through_the_methods_after_the_real_import() {
    let Some(export) = ledger_export() else { return };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");

    // `benchd import-ledger`: 24 runs, 12 profiles, 24 events (the export's 23 notes plus the memory kit row), and a second run changes nothing
    let rep = import(&export, &db);
    assert_eq!((rep["inserted"]["run"].as_u64(), rep["inserted"]["profile"].as_u64(), rep["inserted"]["event"].as_u64()), (Some(24), Some(12), Some(24)), "{rep}");
    assert!(rep["conflicts"].as_array().unwrap().is_empty(), "{rep}");
    let again = import(&export, &db);
    assert_eq!(again["inserted"]["run"], 0);
    assert_eq!(again["inserted"]["profile"], 0);
    assert_eq!(again["inserted"]["event"], 0);
    assert_eq!(again["already_present"]["run"], 24);
    assert!(again["differs_from_stored"].as_array().unwrap().is_empty());

    let ledger = Arc::new(CbLedger::open(&db).unwrap());
    let mut r = rig(Arc::new(FakeBiosReader), Arc::new(FakeEventSource::new(None)), ledger.clone());

    // counts by kind
    let q = |kind: &str| json!({"kind": kind});
    let runs = r.ok("ledger.query", q("run")).await["rows"].as_array().unwrap().clone();
    let profiles = r.ok("ledger.query", q("profile")).await["rows"].as_array().unwrap().clone();
    let events = r.ok("ledger.query", q("event")).await["rows"].as_array().unwrap().clone();
    assert_eq!((runs.len(), profiles.len(), events.len()), (24, 12, 24));
    assert_eq!(r.ok("ledger.query", json!({})).await["rows"].as_array().unwrap().len(), 60);

    // newest first, by instant (rows carry different offsets)
    let all = r.ok("ledger.query", json!({})).await["rows"].as_array().unwrap().clone();
    assert!(all.windows(2).all(|w| instant(w[0]["ts"].as_str().unwrap()) >= instant(w[1]["ts"].as_str().unwrap())));
    assert_eq!(r.ok("ledger.query", json!({"limit": 5})).await["rows"].as_array().unwrap().len(), 5);

    // the C9 profile row matches the contract's example row (fixtures/json/ledger.json)
    let c9 = profiles.iter().find(|p| p["id"] == "C9").expect("C9 profile row");
    let fx: Vec<LedgerRow> = serde_json::from_str(FIX_LEDGER).unwrap();
    let fx9 = fx.iter().find(|r| r.id == "C9").unwrap();
    assert_eq!(c9["ts"], fx9.ts);
    assert_eq!(c9["profile"], "C9");
    for k in ["parent", "co", "pbo", "shaper", "status"] {
        assert_eq!(c9["data"][k], fx9.data[k], "C9 data.{k}");
    }
    assert_eq!(c9["data"]["co"], json!(GOLDEN_CO));

    // append through the method: the new row is the newest run, survives a reopen, and the ids stay unique
    let row = json!({"id": "run-wire-test-1", "kind": "run", "ts": "2026-12-01T12:00:00+07:00", "profile": "C9", "data": {"bench": "Catch test", "result": "pass", "note": "wired.rs"}});
    assert_eq!(r.ok("ledger.append", json!({"row": row})).await["id"], "run-wire-test-1");
    let newest = r.ok("ledger.query", json!({"kind": "run", "limit": 1})).await["rows"][0].clone();
    assert_eq!(newest["id"], "run-wire-test-1");
    assert_eq!(newest["data"]["result"], "pass");
    let dup = r.err("ledger.append", json!({"row": row})).await;
    assert_eq!(dup["code"], -32602, "{dup}");
    let imported = r.err("ledger.append", json!({"row": {"id": "C9", "kind": "profile", "ts": "2026-12-01T12:00:00+07:00", "data": {}}})).await;
    assert_eq!(imported["code"], -32602, "an imported row cannot be replaced: {imported}");
    assert_eq!(r.ok("ledger.query", q("run")).await["rows"].as_array().unwrap().len(), 25);
    drop(r);
    drop(ledger);
    let reopened = CbLedger::open(&db).unwrap();
    assert_eq!(reopened.query(&LedgerQuery { kind: Some("run".into()), limit: None }).unwrap().len(), 25);
    assert_eq!(reopened.latest_profile().unwrap().as_deref(), Some("C9"), "C9 is the newest profile that took effect");
}

#[tokio::test(flavor = "multi_thread")]
async fn events_are_tagged_with_the_profile_in_effect_from_the_imported_ledger() {
    let Some(export) = ledger_export() else { return };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    import(&export, &db);
    let ledger = Arc::new(CbLedger::open(&db).unwrap());
    let xml = event_xml("whea47_core1.xml");
    let make: benchd::events_real::LogFactory = Arc::new(move || Ok(Box::new(FakeSource::from_xml_text(&xml)) as Box<dyn LogSource>));
    let events = Arc::new(CbEventSource::new(make, Some(ledger.clone())).with_offset_secs(7 * 3600));
    let mut r = rig(Arc::new(FakeBiosReader), events, ledger);

    let list: Vec<Event> = serde_json::from_value(r.ok("events.list", json!({})).await["events"].clone()).unwrap();
    assert_eq!(list.len(), 10, "the ten WHEA 47 records of 11-29/30");
    let tags: Vec<&str> = list.iter().map(|e| e.profile.as_deref().unwrap_or("null")).collect();
    // C3 took effect at its boot, 11-29 18:36:12 (+07); C6 at 21:29:56; the last WHEA record is 11-30 01:25
    assert_eq!(tags.first(), Some(&"C3"), "{tags:?}");
    assert_eq!(tags.last(), Some(&"C6"), "{tags:?}");
    assert!(tags.windows(2).all(|w| w[0] <= w[1]), "profiles only move forward through the night: {tags:?}");
    assert!(!tags.contains(&"null"));

    // the ledger rows the app reads back are the same events (the live watch stores them; list itself does not write)
    assert_eq!(r.ok("ledger.query", json!({"kind": "event", "limit": 1000})).await["rows"].as_array().unwrap().len(), 24, "list is read-only (23 notes + the memory kit row)");
}

#[tokio::test(flavor = "multi_thread")]
async fn events_have_a_null_profile_when_the_ledger_has_no_profile_row() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Arc::new(CbLedger::open(&dir.path().join("ledger.db")).unwrap());
    let xml = event_xml("whea47_core1.xml");
    let make: benchd::events_real::LogFactory = Arc::new(move || Ok(Box::new(FakeSource::from_xml_text(&xml)) as Box<dyn LogSource>));
    let events = Arc::new(CbEventSource::new(make, Some(ledger.clone())).with_offset_secs(7 * 3600));
    let mut r = rig(Arc::new(FakeBiosReader), events, ledger);
    let res = r.ok("events.list", json!({})).await;
    let list = res["events"].as_array().unwrap();
    assert_eq!(list.len(), 10);
    assert!(list.iter().all(|e| e.get("profile").is_none_or(|p| p.is_null())), "{}", list[0]);
}

// ====================================================================================================
// The import-ledger command line
// ====================================================================================================

#[test]
fn import_ledger_refuses_bad_input_and_leaves_nothing_behind() {
    let exe = env!("CARGO_BIN_EXE_benchd");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    // no folder given
    let out = Command::new(exe).arg("import-ledger").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs the ledger-export folder"));
    // a folder that is not there
    let out = Command::new(exe).arg("import-ledger").arg(dir.path().join("missing")).arg("--db").arg(&db).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a folder"));
    assert!(!db.exists(), "a refused import creates no database");
    // typos are errors, not ignored
    let out = Command::new(exe).arg("import-ledger").arg(dir.path()).args(["--dbb", "x"]).output().unwrap();
    assert!(!out.status.success());
    let out = Command::new(exe).arg("import-ledger").arg(dir.path()).args(["--utc-offset", "tomorrow"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--utc-offset"));
    // --fake and --fake-bench do not mix; --bridge and --bridge-exe are the same option, not both
    let out = Command::new(exe).args(["run", "--console", "--fake", "--fake-bench"]).output().unwrap();
    assert!(!out.status.success());
    let out = Command::new(exe).args(["run", "--console", "--bridge", "a", "--bridge-exe", "b"]).output().unwrap();
    assert!(!out.status.success());
}
