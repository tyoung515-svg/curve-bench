//! Fake benchd. Serves `fixtures/json/*.json` (compiled in) and simulates 1 s sensor
//! updates, events and bench progress, so the whole UI runs with no helper.
//!
//! Enabled with env `CB_FAKE=1` or the demo-data switch in the UI. Nothing here is
//! used on the real path: `Hub` only calls into this module while in fake mode.
//!
//! Scenario knobs (env): `CB_FAKE_ALARM=ok|warn|fail` picks the boot's starting events
//! (default warn), `CB_FAKE_EVENT_AFTER=<secs>` when one simulated WHEA event arrives
//! as a notification (default 90, 0 = never), `CB_FAKE_DIFF=1` makes the live tune differ from the BIOS
//! in two places (the amber "differs, not written by us" state).
//!
//! Connection lamps (`status.get` / `status.subscribe`): `CB_FAKE_STATUS=<scenario>` picks what they show. The default is the owner's
//! machine (`fixtures/json/status.json`: everything fine, the SMU lamp green: "CO from SMU, Shaper from BIOS"); `smu-partial` (amber SMU
//! lamp: CO and PBO limits read, Curve Shaper from neither the SMU nor the BIOS), `hwinfo-off`, `hwinfo-stale`,
//! `hwinfo-stopped`, `bridge-restarted`, `bridge-down`, `driver-missing` and `mixed` show one failure each, and `hwinfo-stops` starts fine and
//! moves to `hwinfo-stopped` after `CB_FAKE_STATUS_AFTER` seconds (default 20) with a `status.update` notification.
//!
//! 0.2 additions (monitor detail views), made in code because the fixtures stay as they are:
//! device names on cpu/gpu/drive/disk readings, per-core VID and power, GPU memory temperature,
//! clocks and fans, an integrated GPU (`integrated: true`), two identical NVMe drives plus a hard disk
//! with disk.<n> counters, a 16-core core probe for profile C9 in the ledger, and the `probe` test.

use cb_types::{err, RpcError};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SYSTEM_INFO: &str = include_str!("../../../fixtures/json/system_info.json");
const SNAPSHOT: &str = include_str!("../../../fixtures/json/snapshot.json");
const LIVE_TUNE: &str = include_str!("../../../fixtures/json/live_tune.json");
const BIOS_TUNE: &str = include_str!("../../../fixtures/json/bios_tune.json");
const EVENTS: &str = include_str!("../../../fixtures/json/events.json");
const LEDGER: &str = include_str!("../../../fixtures/json/ledger.json");
const RECIPE: &str = include_str!("../../../fixtures/json/recipe_corecycler.json");
const STATUS: &str = include_str!("../../../fixtures/json/status.json");
const GPU_MEMORY: &str = include_str!("../../../fixtures/json/gpu_memory.json");
const TEST_DEFS: &str = include_str!("../../../fixtures/json/test_defs.json");
const SOAK_SUMMARY: &str = include_str!("../../../fixtures/json/soak_summary.json");

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

#[derive(Default, Clone, Copy)]
struct Acc {
    min: f64,
    max: f64,
    sum: f64,
    n: u64,
}

struct Run {
    id: String,
    test: String,
    name: String,
    started: String,
    duration_s: u64,
    elapsed: u64,
    stop: bool,
}

struct State {
    t: u64,
    snapshot: Value,
    stats: BTreeMap<String, Acc>,
    since: String,
    sensors_sub: bool,
    events_sub: bool,
    cur_events: Vec<Value>,
    prev_events: Vec<Value>,
    ledger: Vec<Value>,
    run: Option<Run>,
    next_run: u64,
    event_after: u64,
    event_sent: bool,
    status: Vec<Value>,
    status_sub: bool,
    /// Seconds after which the `hwinfo-stops` scenario moves HWiNFO to "stopped sharing" (0 = never).
    status_after: u64,
    status_changed: bool,
}

pub struct Fake {
    st: Mutex<State>,
    emit: Emit,
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).expect("fixture is valid JSON")
}

fn ok(mut v: Value) -> Result<Value, RpcError> {
    if let Some(o) = v.as_object_mut() {
        o.entry("v").or_insert(json!(1));
    }
    Ok(v)
}

fn rpc_err(code: i64, message: &str, data: Value) -> RpcError {
    let mut d = data;
    if let Some(o) = d.as_object_mut() {
        o.entry("v").or_insert(json!(1));
    }
    RpcError { code, message: message.to_string(), data: Some(d) }
}

const CPU_NAME: &str = "AMD Ryzen 9 9950X";
const GPU_NAME: &str = "NVIDIA GeForce RTX 4070 Ti SUPER";
const IGPU_NAME: &str = "AMD Radeon(TM) Graphics";
const NVME_NAME: &str = "WD_BLACK SN850X 2000GB";
const HDD_NAME: &str = "ST4000DM004-2CV104";
const GIB: f64 = 1_073_741_824.0;

/// (effective MHz, reported MHz, VID V, power W) per core of the fake core probe. Cores 0-7 are CCD0,
/// 8-15 CCD1. Core 1 is the best of CCD0 on paper (and has the WHEA event), 3 and 11 stretch their
/// clock, 4 and 12 are strong, 15 is the weakest.
const PROBE: [(f64, f64, f64, f64); 16] = [
    (5655.0, 5667.0, 1.298, 11.4),
    (5702.0, 5714.0, 1.280, 11.0),
    (5630.0, 5641.0, 1.310, 11.8),
    (5470.0, 5655.0, 1.322, 11.9),
    (5668.0, 5679.0, 1.288, 11.2),
    (5645.0, 5656.0, 1.304, 11.6),
    (5610.0, 5622.0, 1.318, 11.9),
    (5648.0, 5660.0, 1.300, 11.5),
    (5602.0, 5614.0, 1.318, 12.0),
    (5588.0, 5599.0, 1.322, 12.1),
    (5562.0, 5574.0, 1.335, 12.4),
    (5420.0, 5600.0, 1.340, 12.5),
    (5630.0, 5641.0, 1.302, 11.7),
    (5606.0, 5618.0, 1.312, 11.9),
    (5576.0, 5588.0, 1.330, 12.3),
    (5528.0, 5540.0, 1.352, 12.8),
];

/// `data.probe` of a core probe run (contract 0.2).
fn probe_data(profile: &str) -> Value {
    let cores: Vec<Value> = PROBE
        .iter()
        .enumerate()
        .map(|(i, (eff, clk, vid, pw))| {
            json!({"core": i, "samples": 10, "eff_mhz": eff, "clock_mhz": clk, "usage_pct": 99.5 + (i % 3) as f64 * 0.1,
                   "usage_min_pct": round(99.1 + (i % 3) as f64 * 0.1, 1), "vid_v": vid, "power_w": pw, "tctl_c": round(68.0 + (i % 5) as f64 * 1.1, 1),
                   "ccd_temp_c": if i < 8 { 66.0 + (i % 4) as f64 } else { 62.0 + (i % 4) as f64 }, "vcore_v": round(vid - 0.014, 3)})
        })
        .collect();
    json!({"secs_per_core": 15, "load": "2 threads (both SMT siblings), spin, pinned", "profile": profile, "load_kind": "spin", "cores": cores})
}

fn builtin_tests() -> Vec<Value> {
    let mut v = vec![
        json!({"id":"probe","name":"Core probe","kind":"builtin","group":"quick","params":{"seconds_per_core":{"type":"int","default":15,"min":8,"max":60},"cores":{"type":"int_list","default":"all"},"load":{"type":"choice","options":["spin","heavy","low"],"default":"spin"},"low_cap_pct":{"type":"int","default":50,"min":20,"max":90}},"destructive":false}),
        json!({"id":"catch","name":"Catch test","kind":"builtin","group":"quick","params":{"rounds":{"type":"int","default":4,"min":1,"max":48},"cores":{"type":"int_list","default":"all"}},"destructive":false}),
        json!({"id":"screen","name":"Quick per-core screen","kind":"builtin","group":"quick","params":{"cores":{"type":"int_list","default":"all"}},"destructive":false}),
        json!({"id":"idle","name":"Idle-transition test","kind":"builtin","group":"quick","params":{"minutes":{"type":"int","default":30,"min":5,"max":120}},"destructive":false}),
        json!({"id":"vmap","name":"Voltage / clock map","kind":"builtin","group":"quick","params":{},"destructive":false}),
    ];
    // the three overnight soaks, as the helper lists them (the fixture is the contract's own example)
    let defs: Vec<Value> = serde_json::from_value(parse(TEST_DEFS)).expect("test_defs fixture");
    v.extend(defs.into_iter().filter(|d| d["group"] == "soak"));
    v
}

fn is_soak(test: &str) -> bool {
    test.starts_with("soak_")
}

/// The length of the simulated night: a soak run of `duration_s` seconds plays six hours.
const NIGHT_S: u64 = 6 * 3600;

/// `result.live` of a simulated soak: one cycle an hour (20 minutes of work, 40 of idle).
fn soak_live(run: &Run) -> Value {
    let factor = NIGHT_S / run.duration_s.max(1);
    let elapsed = (run.elapsed * factor).min(NIGHT_S);
    let (cycle, into) = (elapsed / 3600 + 1, elapsed % 3600);
    let work = match run.test.as_str() {
        "soak_idle" => "idle-transition",
        "soak_heavy" => "heavy",
        _ => "catch",
    };
    let (phase, detail) = if run.test == "soak_heavy" {
        ("heavy", format!("Core {} iteration {}", cycle % 16, into / 60 + 1))
    } else if into < 1200 {
        (work, format!("round {} core {} burst sec {}", into / 600 + 1, [8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7][(into / 75 % 16) as usize], into % 16 + 1))
    } else {
        ("idle", format!("idle sec {}", into - 1200))
    };
    json!({"kind": run.test, "cycle": cycle, "phase": phase, "detail": detail, "elapsed_s": elapsed, "remaining_s": NIGHT_S - elapsed,
           "ends_at": rfc3339_after(NIGHT_S - elapsed), "cycles_done": cycle - 1, "whea": 0})
}

/// The summary of a simulated soak that ran to its end (or `ran_s` of its night, stopped).
fn soak_summary(test: &str, ran_s: u64, stopped: bool) -> Value {
    let mut s = parse(SOAK_SUMMARY);
    let hours = (ran_s as f64 / 3600.0 * 10.0).round() / 10.0;
    let cycles = ran_s.div_ceil(3600).max(1);
    s["kind"] = json!(test);
    s["outcome"] = json!(if stopped { "stopped" } else { "finished" });
    s["planned_hours"] = json!(6.0);
    s["ran_hours"] = json!(hours);
    s["cycles"] = json!(cycles);
    s["cycles_complete"] = json!(if stopped { ran_s / 3600 } else { cycles });
    s["whea"] = json!({"total": 0, "by_core": {}});
    s["text"] = json!(if stopped { format!("stopped after {hours:.1} of 6.0 h, {cycles} cycles, no WHEA, peak Tctl 63.4 C (simulated)") } else { format!("{hours:.1} h, {cycles} cycles, no WHEA, peak Tctl 63.4 C (simulated)") });
    s
}

/// Seconds the simulated run takes.
fn run_seconds(test: &str) -> u64 {
    match test {
        t if is_soak(t) => 90,
        "catch" => 30,
        "screen" => 20,
        "idle" => 25,
        "vmap" => 20,
        "probe" => 25,
        _ => 40,
    }
}

/// Change one component of a status list (state, detail, since); other fields stay.
fn set_status(list: &mut [Value], id: &str, state: &str, detail: &str, since: &str) {
    if let Some(c) = list.iter_mut().find(|c| c["id"] == id) {
        c["state"] = json!(state);
        c["detail"] = json!(detail);
        c["since"] = json!(since);
    }
}

const SMU_PARTIAL: &str = "CO read and PBO limits read work; Curve Shaper read is not supported on SMU 98.82.0. The BIOS settings do not provide it either.";
const HWINFO_OFF: &str = "Not sharing: memory timings and DIMM rails need HWiNFO with shared memory.";
const HWINFO_STALE: &str = "HWiNFO's shared memory has not updated for over 15 minutes. The free version of HWiNFO stops sharing after 12 hours, or HWiNFO stopped polling.";
const HWINFO_STOPPED: &str = "HWiNFO is running but stopped sharing. The free version stops after 12 hours; Shared Memory Support has to be switched on again.";

/// What benchd would send in each scenario (the texts follow `crates/benchd/src/status.rs`).
pub fn status_scenario(name: &str, since: &str) -> Vec<Value> {
    let mut list: Vec<Value> = serde_json::from_value(parse(STATUS)["components"].clone()).expect("status fixture");
    for c in list.iter_mut() {
        c["since"] = json!(since);
    }
    let l = &mut list;
    match name {
        "smu-partial" => set_status(l, "smu", "warn", SMU_PARTIAL, since),
        "hwinfo-off" => set_status(l, "hwinfo", "off", HWINFO_OFF, since),
        "hwinfo-stale" => set_status(l, "hwinfo", "warn", HWINFO_STALE, since),
        "hwinfo-stopped" => set_status(l, "hwinfo", "warn", HWINFO_STOPPED, since),
        "bridge-restarted" => set_status(l, "bridge", "warn", "cb-bridge exited and was restarted at 09:41. Sensor and tune reads continue.", since),
        "bridge-down" => {
            set_status(l, "bridge", "fail", "cb-bridge failed again after its one restart (no answer to sensors within 10s). Sensor and tune reads are unavailable until benchd restarts.", since);
            for id in ["driver", "hwinfo", "smu"] {
                set_status(l, id, "off", "Unknown while the bridge is not answering.", since);
            }
        }
        "driver-missing" => {
            set_status(l, "driver", "fail", "PawnIO driver is not installed. SMU reads (Curve Optimizer, PBO limits) need it.", since);
            set_status(l, "smu", "fail", "No SMU access: the SMU answered none of the CO, PBO limits or Curve Shaper reads (SMU 98.82.0). The PawnIO driver or the helper's rights are the usual cause.", since);
        }
        "mixed" => {
            set_status(l, "bridge", "warn", "cb-bridge exited and was restarted at 09:41. Sensor and tune reads continue.", since);
            set_status(l, "hwinfo", "warn", HWINFO_STALE, since);
            set_status(l, "events", "warn", "Live event reads are failing (RPC server unavailable); retrying every 5 s.", since);
            set_status(l, "bios", "fail", "Cannot read the BIOS settings (NVRAM): cannot read VARSTORE_OCMR_SETTINGS_NAME: access denied.", since);
        }
        _ => {}
    }
    list
}

impl Fake {
    /// `gpu.memory`: the contract's example (made-up process names), scaled to what the demo's VRAM sensors say now. Windows counts less
    /// than the driver's "total - free": about 0.5 GB less on the discrete GPU, 30 MB on the integrated one.
    fn gpu_memory(&self) -> Value {
        let mut m = parse(GPU_MEMORY);
        let readings = self.st.lock().unwrap().snapshot["readings"].clone();
        let used = |id: &str| readings.as_array().and_then(|r| r.iter().find(|x| x["id"] == id)).and_then(|x| x["value"].as_f64());
        for a in m["adapters"].as_array_mut().into_iter().flatten() {
            let Some(g) = a["gpu"].as_u64() else { continue };
            let Some(driver) = used(&format!("gpu.{g}.vram.used")) else { continue };
            let held = (driver - if g == 0 { 0.5 * GIB } else { 0.03 * GIB }).max(0.0);
            let k = held / a["dedicated_used"].as_f64().unwrap_or(1.0).max(1.0);
            a["dedicated_used"] = json!(held.round() as u64); // whole bytes, as the contract says
            if let Some(list) = a["processes"].as_array_mut() {
                for p in list.iter_mut() {
                    p["dedicated"] = json!((p["dedicated"].as_f64().unwrap_or(0.0) * k).round() as u64);
                }
                list.retain(|p| p["dedicated"].as_f64().unwrap_or(0.0) >= 16.0 * 1_048_576.0);
            }
        }
        m["ts"] = json!(now_rfc3339());
        m
    }

    pub fn new(emit: Emit) -> Arc<Fake> {
        let scenario = std::env::var("CB_FAKE_STATUS").unwrap_or_default();
        let after = std::env::var("CB_FAKE_STATUS_AFTER").ok().and_then(|s| s.parse().ok()).unwrap_or(20);
        Self::new_with_status(emit, &scenario, after)
    }

    /// `scenario`: see the module docs (empty = the owner's machine). `after`: seconds until `hwinfo-stops` stops.
    pub fn new_with_status(emit: Emit, scenario: &str, after: u64) -> Arc<Fake> {
        let mut snapshot = parse(SNAPSHOT);
        add_fan_duty(&mut snapshot);
        add_v02(&mut snapshot);
        let events: Vec<Value> = serde_json::from_value(parse(EVENTS)).expect("events fixture");
        let (whea, kp41) = (events[0].clone(), events[1].clone());
        let (cur, prev) = match std::env::var("CB_FAKE_ALARM").unwrap_or_default().as_str() {
            "ok" => (vec![], vec![whea, kp41]),
            "fail" => (vec![kp41], vec![whea]),
            _ => (vec![whea], vec![kp41]),
        };
        let event_after = std::env::var("CB_FAKE_EVENT_AFTER").ok().and_then(|s| s.parse().ok()).unwrap_or(90);
        let mut st = State {
            t: 0,
            snapshot,
            stats: BTreeMap::new(),
            since: now_rfc3339(),
            sensors_sub: false,
            events_sub: false,
            cur_events: cur,
            prev_events: prev,
            ledger: {
                let mut rows: Vec<Value> = serde_json::from_value(parse(LEDGER)).expect("ledger fixture");
                rows.push(json!({"id": "c9-probe-20261201-1220", "kind": "run", "ts": "2026-12-01T12:20:00+07:00", "profile": "C9",
                                 "data": {"bench": "Core probe", "result": "pass", "note": "15 s per core, 16 cores (fake data)", "probe": probe_data("C9")}}));
                rows
            },
            run: None,
            next_run: 1,
            event_after,
            event_sent: false,
            status: status_scenario(if scenario == "hwinfo-stops" { "" } else { scenario }, &now_rfc3339()),
            status_sub: false,
            status_after: if scenario == "hwinfo-stops" { after } else { 0 },
            status_changed: false,
        };
        // Start with a simulated state so the first read is not the raw fixture.
        advance(&mut st);
        Arc::new(Fake { st: Mutex::new(st), emit })
    }

    /// 1 s ticker; abort the handle to stop the simulation.
    pub fn start(self: &Arc<Self>) -> tauri::async_runtime::JoinHandle<()> {
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(1));
            iv.tick().await;
            loop {
                iv.tick().await;
                me.tick();
            }
        })
    }

    /// A fresh "connection": subscriptions do not survive a reconnect.
    pub fn reset_subscriptions(&self) {
        let mut st = self.st.lock().unwrap();
        st.sensors_sub = false;
        st.events_sub = false;
        st.status_sub = false;
    }

    pub fn tick(&self) {
        let mut out: Vec<(&'static str, Value)> = Vec::new();
        {
            let mut guard = self.st.lock().unwrap();
            let st = &mut *guard;
            advance(st);
            if st.sensors_sub {
                out.push(("sensors.update", st.snapshot.clone()));
            }
            // simulated event
            if st.event_after > 0 && !st.event_sent && st.t >= st.event_after {
                st.event_sent = true;
                let ev = json!({
                    "id": format!("fake-whea-{}", st.t), "ts": now_rfc3339(), "level": "warn", "kind": "whea_corrected",
                    "title": "Corrected machine check (WHEA 47)", "core": 5, "cpu": 10, "bank": 0, "bank_name": "LS (load/store)",
                    "status": "0x9C204000000D0175",
                    "detail": "Simulated event from the fake backend, not real hardware.", "profile": "C9", "source": "fake"
                });
                st.cur_events.push(ev.clone());
                if st.events_sub {
                    out.push(("events.new", ev));
                }
            }
            // the `hwinfo-stops` scenario: HWiNFO's free-version 12 hours are up
            if st.status_after > 0 && !st.status_changed && st.t >= st.status_after {
                st.status_changed = true;
                set_status(&mut st.status, "hwinfo", "warn", HWINFO_STOPPED, &now_rfc3339());
                if st.status_sub {
                    out.push(("status.update", json!({"components": st.status.clone()})));
                }
            }
            // bench progress
            if let Some(run) = st.run.as_mut() {
                run.elapsed += 1;
                let stopped = run.stop;
                let done = run.elapsed >= run.duration_s;
                let progress = progress_json(run, if stopped { "stopped" } else if done { "passed" } else { "running" }, st.t);
                if stopped || done {
                    let (name, state) = (run.name.clone(), if stopped { "stopped" } else { "pass" });
                    let is_probe = run.test == "probe";
                    let (test_id, elapsed, duration_s) = (run.test.clone(), run.elapsed, run.duration_s);
                    let id = run.id.clone();
                    let started = run.started.clone();
                    st.run = None;
                    let note = if stopped { "Stopped by the user (simulated run)." } else { "Simulated run from the fake backend. No hardware was touched." };
                    let mut data = json!({"bench": name, "result": state, "note": note});
                    if is_probe && !stopped {
                        data["probe"] = probe_data("C9");
                    }
                    if is_soak(&test_id) {
                        let s = soak_summary(&test_id, elapsed * (NIGHT_S / duration_s.max(1)), stopped);
                        data["note"] = s["text"].clone();
                        data["summary"] = s;
                    }
                    st.ledger.push(json!({"id": id, "kind": "run", "ts": started, "profile": "C9", "data": data}));
                }
                out.push(("bench.progress", progress));
            }
        }
        for (m, p) in out {
            (self.emit)(m, p);
        }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "system.info" => ok(parse(SYSTEM_INFO)),
            "sensors.snapshot" => ok(self.st.lock().unwrap().snapshot.clone()),
            "sensors.subscribe" => {
                self.st.lock().unwrap().sensors_sub = true;
                ok(json!({"ok": true}))
            }
            "sensors.stats" => {
                let st = self.st.lock().unwrap();
                let stats: Map<String, Value> = st
                    .stats
                    .iter()
                    .filter(|(_, a)| a.n > 0)
                    .map(|(k, a)| (k.clone(), json!({"min": a.min, "avg": a.sum / a.n as f64, "max": a.max, "n": a.n})))
                    .collect();
                ok(json!({"since": st.since, "stats": stats}))
            }
            "sensors.reset_stats" => {
                let mut st = self.st.lock().unwrap();
                st.stats.clear();
                st.since = now_rfc3339();
                ok(json!({"since": st.since}))
            }
            "tune.live" => {
                let mut live = parse(LIVE_TUNE);
                // CB_FAKE_DIFF=1: something else (BIOS, Ryzen Master) changed two values, so the amber state shows
                if std::env::var("CB_FAKE_DIFF").as_deref() == Ok("1") {
                    live["co"][13] = json!(-22);
                    live["pbo"]["ppt_w"] = json!(230);
                }
                ok(live)
            }
            "tune.bios" => ok(parse(BIOS_TUNE)),
            "events.list" => {
                let st = self.st.lock().unwrap();
                let list: Vec<Value> = match params.get("boot").and_then(|b| b.as_str()) {
                    Some("current") => st.cur_events.clone(),
                    Some("previous") => st.prev_events.clone(),
                    _ => st.prev_events.iter().chain(st.cur_events.iter()).cloned().collect(),
                };
                let since = params.get("since").and_then(|s| s.as_str());
                let list: Vec<Value> = list
                    .into_iter()
                    .filter(|e| since.is_none_or(|s| e["ts"].as_str().unwrap_or("") >= s))
                    .collect();
                ok(json!({"events": list}))
            }
            "events.subscribe" => {
                self.st.lock().unwrap().events_sub = true;
                ok(json!({"ok": true}))
            }
            // the demo has nothing to look at again: `refresh` answers the same
            "status.get" => ok(json!({"components": self.st.lock().unwrap().status.clone()})),
            "status.subscribe" => {
                self.st.lock().unwrap().status_sub = true;
                ok(json!({"ok": true}))
            }
            "gpu.memory" => ok(self.gpu_memory()),
            "bench.tests" => ok(json!({"builtin": builtin_tests(), "recipes": [parse(RECIPE)]})),
            "bench.run" => self.bench_run(&params),
            "bench.stop" => {
                let mut st = self.st.lock().unwrap();
                let id = params.get("run_id").and_then(|v| v.as_str()).unwrap_or("");
                match st.run.as_mut() {
                    Some(r) if r.id == id => {
                        r.stop = true;
                        ok(json!({"ok": true}))
                    }
                    _ => Err(rpc_err(err::NOT_FOUND, "NotFound: no such running run", json!({"run_id": id}))),
                }
            }
            "bench.recipe_save" => ok(json!({"ok": true})),
            "ledger.query" => {
                let st = self.st.lock().unwrap();
                let kind = params.get("kind").and_then(|v| v.as_str());
                let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
                let mut rows: Vec<Value> = st.ledger.iter().filter(|r| kind.is_none_or(|k| r["kind"] == k)).cloned().collect();
                rows.sort_by(|a, b| b["ts"].as_str().unwrap_or("").cmp(a["ts"].as_str().unwrap_or("")));
                rows.truncate(limit);
                ok(json!({"rows": rows}))
            }
            "ledger.append" => {
                let mut st = self.st.lock().unwrap();
                let mut row = params.get("row").cloned().unwrap_or(Value::Null);
                if !row.is_object() {
                    return Err(rpc_err(-32602, "Invalid params: row", json!({})));
                }
                let id = row["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("fake-row-{}", st.ledger.len() + 1));
                row["id"] = json!(id);
                st.ledger.push(row);
                ok(json!({"id": id}))
            }
            m if m.starts_with("tune.set_") || m.starts_with("fans.") => {
                Err(rpc_err(err::NOT_IN_V1, "NotInV1: writes arrive in a later version", json!({"method": m})))
            }
            m => Err(rpc_err(-32601, &format!("Method not found: {m}"), json!({}))),
        }
    }

    fn bench_run(&self, params: &Value) -> Result<Value, RpcError> {
        let test = params.get("test").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let recipe: Value = parse(RECIPE);
        let builtin = builtin_tests();
        let (name, approved) = if let Some(d) = builtin.iter().find(|d| d["id"] == test.as_str()) {
            (d["name"].as_str().unwrap().to_string(), true)
        } else if recipe["id"] == test.as_str() {
            (recipe["tool"].as_str().unwrap().to_string(), !recipe["approved_by"].is_null())
        } else {
            return Err(rpc_err(err::NOT_FOUND, "NotFound: unknown test or recipe", json!({"test": test})));
        };
        if !approved {
            return Err(rpc_err(err::LIMIT_REFUSED, "LimitRefused: recipe is not approved", json!({"limit": "recipe_not_approved"})));
        }
        let first = {
            let mut st = self.st.lock().unwrap();
            if st.run.is_some() {
                return Err(rpc_err(err::BUSY, "Busy: a test is already running", json!({})));
            }
            let id = format!("fake-run-{}", st.next_run);
            st.next_run += 1;
            let duration_s = run_seconds(&test);
            let run = Run { id: id.clone(), test, name, started: now_rfc3339(), duration_s, elapsed: 0, stop: false };
            let p = progress_json(&run, "running", st.t);
            st.run = Some(run);
            p
        };
        let run_id = first["run_id"].clone();
        (self.emit)("bench.progress", first);
        ok(json!({"run_id": run_id}))
    }
}

fn progress_json(run: &Run, state: &str, t: u64) -> Value {
    let pct = if state == "passed" { 100.0 } else { (run.elapsed as f64 / run.duration_s as f64 * 100.0).min(99.0) };
    let ended = if state == "running" { Value::Null } else { json!(now_rfc3339()) };
    let result = match state {
        "running" if is_soak(&run.test) => json!({"live": soak_live(run)}),
        "passed" | "stopped" if is_soak(&run.test) => {
            let s = soak_summary(&run.test, run.elapsed * (NIGHT_S / run.duration_s.max(1)), state == "stopped");
            json!({"summary": s["text"], "soak": s})
        }
        "passed" if run.test == "probe" => probe_data("C9"),
        "passed" => json!({"summary": "no errors, no WHEA (simulated)"}),
        "stopped" => json!({"summary": "stopped by the user"}),
        _ => Value::Null,
    };
    let order = [8u64, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7];
    let crumb = if state != "running" {
        String::new()
    } else if run.test == "catch" {
        let step = run.elapsed / 3;
        format!(
            "round {} core {} {} sec {}",
            step / 16 + 1,
            order[(step % 16) as usize],
            ["full", "burst", "tick"][(run.elapsed % 3) as usize],
            run.elapsed % 3 + 1
        )
    } else {
        format!("step {} of {} no errors (t+{}s)", run.elapsed + 1, run.duration_s, t % 1000)
    };
    json!({"run_id": run.id, "test": run.test, "state": state, "pct": (pct * 10.0).round() / 10.0, "crumb": crumb,
           "started": run.started, "ended": ended, "result": result})
}

// ---------- simulation ----------

fn load_at(t: f64) -> f64 {
    // slow bursts (about every 4 minutes) so ten minutes of history shows a few of them
    ((t / 38.0).sin().max(0.0).powf(0.6) * 0.88 + 0.08 + 0.04 * (t / 5.7).sin()).clamp(0.0, 1.0)
}

fn bump(t: f64, period: f64, phase: f64, pow: f64) -> f64 {
    (t / period + phase).sin().max(0.0).powf(pow)
}

/// Discrete GPU load: bursts of use, independent of the CPU.
fn gpu_load(t: f64) -> f64 {
    (0.06 + 0.9 * bump(t, 23.0, 0.5, 2.0)).clamp(0.0, 1.0)
}

/// VID a core asks for: a per-core offset (silicon) plus the load-dependent part.
fn core_vid(i: u32, load: f64) -> f64 {
    0.99 + 0.3 * load + ((i * 7) % 11) as f64 * 0.0035 - 0.016 + if i >= 8 { 0.012 } else { 0.0 }
}

#[allow(clippy::too_many_arguments)]
fn push_reading(readings: &mut Vec<Value>, id: &str, label: &str, group: &str, unit: &str, value: f64, device: Option<&str>, integrated: bool, core: Option<u32>) {
    // the fixture snapshot already carries most of the 0.2 ids: never add one a second time
    if readings.iter().any(|r| r["id"] == id) {
        return;
    }
    let mut r = json!({"id": id, "label": label, "group": group, "unit": unit, "value": value});
    if let Some(d) = device {
        r["device"] = json!(d);
    }
    if integrated {
        r["integrated"] = json!(true);
    }
    if let Some(c) = core {
        r["core"] = json!(c);
    }
    readings.push(r);
}

/// The 0.2 sensors and device names (see the module comment). Values are filled in by `advance`.
fn add_v02(snap: &mut Value) {
    let readings = snap["readings"].as_array_mut().unwrap();
    for r in readings.iter_mut() {
        let id = r["id"].as_str().unwrap_or("").to_string();
        if id.starts_with("cpu.") {
            r["device"] = json!(CPU_NAME);
        } else if id.starts_with("gpu.0.") {
            r["device"] = json!(GPU_NAME);
        } else if id.starts_with("drive.0.") || id.starts_with("drive.1.") {
            r["device"] = json!(NVME_NAME);
        }
    }
    let cpu = Some(CPU_NAME);
    for i in 0..16u32 {
        // (cpu.core.<i>.vid, usage_min and the source tags come from the fixture snapshot: the machine with HWiNFO's shared memory on)
        push_reading(readings, &format!("cpu.core.{i}.power"), &format!("Core {i} power (SMU)"), "cores", "W", 1.0, cpu, false, Some(i));
    }
    push_reading(readings, "cpu.vddio", "VDDIO", "volt", "V", 1.4, cpu, false, None);
    let g = Some(GPU_NAME);
    push_reading(readings, "gpu.0.mem_temp", "GPU memory junction", "gpu", "C", 44.0, g, false, None);
    push_reading(readings, "gpu.0.core_clock", "GPU core clock", "gpu", "MHz", 210.0, g, false, None);
    push_reading(readings, "gpu.0.mem_clock", "GPU memory clock", "gpu", "MHz", 405.0, g, false, None);
    push_reading(readings, "gpu.0.vcore", "GPU core voltage", "gpu", "V", 0.7, g, false, None);
    push_reading(readings, "gpu.0.fan.1.rpm", "GPU fan 1", "gpu", "rpm", 0.0, g, false, None);
    push_reading(readings, "gpu.0.fan.2.rpm", "GPU fan 2", "gpu", "rpm", 0.0, g, false, None);
    let ig = Some(IGPU_NAME);
    push_reading(readings, "gpu.1.temp", "iGPU", "gpu", "C", 38.0, ig, true, None);
    push_reading(readings, "gpu.1.usage", "iGPU usage", "gpu", "%", 1.0, ig, true, None);
    push_reading(readings, "gpu.1.core_clock", "iGPU core clock", "gpu", "MHz", 400.0, ig, true, None);
    push_reading(readings, "gpu.1.power", "iGPU power", "gpu", "W", 1.0, ig, true, None);
    push_reading(readings, "gpu.1.vram.used", "iGPU VRAM used", "gpu", "bytes", 0.21 * GIB, ig, true, None);
    push_reading(readings, "gpu.1.vram.total", "iGPU VRAM total", "gpu", "bytes", 0.5 * GIB, ig, true, None);
    // drive.<i> = SMART side, disk.<n> = Windows counters. The two NVMe drives share a name on purpose.
    push_reading(readings, "drive.2.temp", "SATA 0", "drives", "C", 34.0, Some(HDD_NAME), false, None);
    let totals = [(0, NVME_NAME, 31.2, 18.7), (1, NVME_NAME, 9.4, 6.1), (2, HDD_NAME, 52.8, 41.3)];
    for (i, name, rd, wr) in totals {
        let tib = 1024.0 * GIB;
        push_reading(readings, &format!("drive.{i}.read_total"), &format!("Drive {i} lifetime read"), "drives", "bytes", (rd * tib).round(), Some(name), false, None);
        push_reading(readings, &format!("drive.{i}.write_total"), &format!("Drive {i} lifetime written"), "drives", "bytes", (wr * tib).round(), Some(name), false, None);
    }
    for (n, name, label) in [(0, NVME_NAME, "0 C:"), (1, NVME_NAME, "1 D:"), (2, HDD_NAME, "2 E:")] {
        push_reading(readings, &format!("disk.{n}.read_rate"), label, "disks", "B/s", 0.0, Some(name), false, None);
        push_reading(readings, &format!("disk.{n}.write_rate"), label, "disks", "B/s", 0.0, Some(name), false, None);
        push_reading(readings, &format!("disk.{n}.busy"), label, "disks", "%", 0.0, Some(name), false, None);
    }
}

fn round(x: f64, d: i32) -> f64 {
    let p = 10f64.powi(d);
    (x * p).round() / p
}

fn fan_duty(key: &str, rpm: f64) -> f64 {
    let full = match key {
        "cpu" => 2000.0,
        "pump" => 4000.0,
        _ => 1500.0,
    };
    round((rpm / full * 100.0).clamp(0.0, 100.0), 0)
}

fn add_fan_duty(snap: &mut Value) {
    let readings = snap["readings"].as_array_mut().unwrap();
    let keys: Vec<(String, String)> = readings
        .iter()
        .filter_map(|r| {
            let id = r["id"].as_str()?;
            let key = id.strip_prefix("fan.")?.strip_suffix(".rpm")?;
            Some((key.to_string(), r["label"].as_str().unwrap_or(key).to_string()))
        })
        .collect();
    for (k, label) in keys {
        readings.push(json!({"id": format!("fan.{k}.duty"), "label": format!("{label} duty"), "group": "fans", "unit": "%", "value": 0.0}));
    }
}

fn advance(st: &mut State) {
    st.t += 1;
    let t = st.t as f64;
    let load = load_at(t);
    let heavy = load > 0.6;
    st.snapshot["ts"] = json!(now_rfc3339());
    let readings = st.snapshot["readings"].as_array_mut().unwrap();
    let mut rpms: BTreeMap<String, f64> = BTreeMap::new();
    for r in readings.iter_mut() {
        let id = r["id"].as_str().unwrap_or("").to_string();
        let parts: Vec<&str> = id.split('.').collect();
        let v: Option<f64> = match parts.as_slice() {
            ["cpu", "tctl"] => Some(round(46.0 + 24.0 * load + 1.5 * (t / 2.3).sin(), 1)),
            ["cpu", "ccd0", "temp"] => Some(round(47.4 + 24.0 * load + 1.5 * (t / 2.3).sin(), 1)),
            ["cpu", "ccd1", "temp"] => Some(round(43.9 + 24.0 * load + 1.5 * (t / 2.3).sin(), 1)),
            ["cpu", "package_power"] => Some(round(38.0 + 165.0 * load + 4.0 * (t / 1.3).sin(), 0)),
            ["cpu", "usage"] => Some(round(load * 100.0, 0)),
            ["cpu", "core", n, kind] => n.parse::<u32>().ok().map(|i| {
                let (clk, eff, usage, usage_min) = core_sim(i, t, load, heavy);
                match *kind {
                    "usage_min" => round(usage_min * 100.0, 0),
                    "clock" => round(clk, 0),
                    "eff_clock" => round(eff, 0),
                    "vid" => round(core_vid(i, load) + 0.004 * (t / 2.0 + i as f64).sin(), 3),
                    "power" => round(0.25 + usage * (1.2 + 9.8 * load) * if i >= 8 { 1.06 } else { 1.0 }, 2),
                    _ => round(usage * 100.0, 0),
                }
            }),
            ["cpu", "vcore"] => Some(round(0.99 + 0.31 * load, 3)),
            ["cpu", "vid"] => Some(round(1.0 + 0.3 * load, 3)),
            ["cpu", "vsoc"] => Some(round(1.2 + 0.004 * t.sin(), 3)),
            ["mem", "dimm", slot, "temp"] => Some(round(if slot.starts_with('A') { 37.0 } else { 38.3 } + 6.0 * load, 1)),
            ["mem", "ram", "used"] => Some((17.8e9 + 0.4e9 * (t / 11.0).sin() + 1.3e9) .round()),
            ["gpu", "1", "temp"] => Some(round(38.0 + 5.0 * load, 0)),
            ["gpu", "1", "usage"] => Some(round(1.0 + 6.0 * bump(t, 19.0, 1.0, 3.0), 0)),
            ["gpu", "1", "core_clock"] => Some(round(400.0 + 1500.0 * bump(t, 19.0, 1.0, 3.0), 0)),
            ["gpu", "1", "power"] => Some(round(0.8 + 4.0 * bump(t, 19.0, 1.0, 3.0), 1)),
            ["gpu", "1", "vram", "used"] => Some((0.21 * GIB + 0.02 * GIB * (t / 13.0).sin()).round()),
            ["gpu", "1", ..] => None,
            ["gpu", _, "temp"] => Some(round(38.0 + 30.0 * gpu_load(t), 0)),
            ["gpu", _, "hotspot"] => Some(round(47.0 + 33.0 * gpu_load(t), 0)),
            ["gpu", _, "mem_temp"] => Some(round(42.0 + 28.0 * gpu_load(t), 0)),
            ["gpu", _, "power"] => Some(round(14.0 + 250.0 * gpu_load(t), 0)),
            ["gpu", _, "usage"] => Some(round(3.0 + 95.0 * gpu_load(t), 0)),
            ["gpu", _, "core_clock"] => Some(round(210.0 + 2600.0 * gpu_load(t), 0)),
            ["gpu", _, "mem_clock"] => Some(round(405.0 + 9200.0 * gpu_load(t), 0)),
            ["gpu", _, "vcore"] => Some(round(0.7 + 0.37 * gpu_load(t), 3)),
            ["gpu", _, "fan", k, "rpm"] => Some(round(if gpu_load(t) < 0.25 { 0.0 } else { (if *k == "1" { 900.0 } else { 880.0 }) + 1700.0 * gpu_load(t) }, 0)),
            ["gpu", _, "vram", "used"] => Some((1.1 * GIB + 9.6 * GIB * gpu_load(t)).round()),
            ["disk", n, kind] => {
                let mb = 1024.0 * 1024.0;
                let (rd, wr, busy) = match *n {
                    "0" => (0.2 * mb + 1900.0 * mb * bump(t, 31.0, 0.0, 10.0), 0.15 * mb + 310.0 * mb * bump(t, 17.0, 1.0, 12.0), 2.0 + 70.0 * bump(t, 31.0, 0.0, 6.0)),
                    "1" => (0.02 * mb + 40.0 * mb * bump(t, 47.0, 2.0, 12.0), 0.01 * mb + 12.0 * mb * bump(t, 29.0, 3.0, 14.0), 0.5 + 18.0 * bump(t, 47.0, 2.0, 8.0)),
                    _ => (0.4 * mb + 140.0 * mb * bump(t, 61.0, 1.0, 4.0), 0.1 * mb + 90.0 * mb * bump(t, 61.0, 1.3, 6.0), 1.0 + 88.0 * bump(t, 61.0, 1.0, 3.0)),
                };
                match *kind {
                    "read_rate" => Some(rd.round()),
                    "write_rate" => Some(wr.round()),
                    "busy" => Some(round(busy.clamp(0.0, 100.0), 1)),
                    _ => None,
                }
            }
            ["board", "vrm", "temp"] => Some(round(44.0 + 12.0 * load, 0)),
            ["board", "chipset", "temp"] => Some(round(52.0 + (t / 17.0).sin(), 0)),
            ["cpu", "vddio"] => Some(round(1.4 + 0.003 * (t / 7.0).sin(), 3)),
            ["fan", key, "rpm"] => {
                let v = match *key {
                    "cpu" => 780.0 + 700.0 * load,
                    "pump" => 2400.0,
                    "sys1" => 650.0 + 300.0 * load,
                    "sys2" => 640.0 + 300.0 * load,
                    _ => r["value"].as_f64().unwrap_or(0.0),
                };
                rpms.insert(key.to_string(), v);
                Some(round(v, 0))
            }
            ["drive", _, "temp"] => r["value"].as_f64().map(|x| round(x + 0.3 * (t / 7.0).sin(), 1)),
            _ => None,
        };
        if let Some(v) = v {
            r["value"] = json!(v);
        }
    }
    for r in readings.iter_mut() {
        if let Some(key) = r["id"].as_str().and_then(|i| i.strip_prefix("fan.")).and_then(|i| i.strip_suffix(".duty")) {
            if let Some(rpm) = rpms.get(key) {
                r["value"] = json!(fan_duty(key, *rpm));
            }
        }
    }
    // stats accumulate for every numeric reading
    let samples: Vec<(String, f64)> = readings.iter().filter_map(|r| Some((r["id"].as_str()?.to_string(), r["value"].as_f64()?))).collect();
    for (id, v) in samples {
        let a = st.stats.entry(id).or_default();
        if a.n == 0 {
            a.min = v;
            a.max = v;
        } else {
            a.min = a.min.min(v);
            a.max = a.max.max(v);
        }
        a.sum += v;
        a.n += 1;
    }
}

/// (clock MHz, effective clock MHz, usage 0..1) for core `i`.
/// (reported clock MHz, effective clock MHz of the busier thread, usage of the busier thread 0..1, usage of the less busy thread 0..1).
fn core_sim(i: u32, t: f64, load: f64, heavy: bool) -> (f64, f64, f64, f64) {
    let fi = i as f64;
    let lead = i < 2;
    let u = if heavy {
        (0.96 + 0.04 * (t + fi).sin()).min(1.0)
    } else {
        (load * (0.6 + 0.4 * (t / 3.0 + fi * 1.3).sin()) + if i.is_multiple_of(5) { 0.15 } else { 0.0 }).clamp(0.02, 0.9)
    };
    let clk_ghz = if heavy {
        5.05 + 0.08 * (t / 2.0 + fi).sin() + if lead { 0.1 } else { 0.0 }
    } else {
        (if lead { 4.8 } else { 4.4 } + 0.9 * u + 0.15 * (t / 2.0 + fi).sin()).min(5.75)
    };
    let stretch = if heavy && (i == 3 || i == 11) { 0.055 } else if heavy { 0.006 } else { 0.0 };
    let eff_ghz = if heavy { clk_ghz * (u - stretch) } else { clk_ghz * (0.2 + 0.75 * u) };
    // both threads busy under heavy load; at light load one thread does the work and the other mostly idles
    let u_min = if heavy { u * 0.985 } else { u * (0.12 + 0.25 * (t / 4.0 + fi).sin().powi(2)) };
    (clk_ghz * 1000.0, eff_ghz * 1000.0, u, u_min)
}

// ---------- time (no chrono: RFC 3339 in UTC) ----------

pub fn now_rfc3339() -> String {
    rfc3339_after(0)
}

/// Now plus `plus` seconds, as RFC 3339 (UTC).
pub fn rfc3339_after(plus: u64) -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64 + plus as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::*;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    fn fake() -> (Arc<Fake>, Seen) {
        let seen: Seen = Arc::default();
        let s2 = seen.clone();
        (Fake::new(Arc::new(move |m, p| s2.lock().unwrap().push((m.to_string(), p)))), seen)
    }

    #[test]
    fn every_method_answers_in_contract_types() {
        let (f, _) = fake();
        let _: SystemInfo = serde_json::from_value(f.call("system.info", json!({})).unwrap()).unwrap();
        let snap: Snapshot = serde_json::from_value(f.call("sensors.snapshot", json!({})).unwrap()).unwrap();
        assert!(snap.readings.iter().any(|r| r.id == "cpu.tctl"));
        let _: LiveTune = serde_json::from_value(f.call("tune.live", json!({})).unwrap()).unwrap();
        let _: BiosTune = serde_json::from_value(f.call("tune.bios", json!({})).unwrap()).unwrap();
        let ev = f.call("events.list", json!({"boot": "current"})).unwrap();
        let _: Vec<Event> = serde_json::from_value(ev["events"].clone()).unwrap();
        let t = f.call("bench.tests", json!({})).unwrap();
        let _: Vec<TestDef> = serde_json::from_value(t["builtin"].clone()).unwrap();
        let _: Vec<Recipe> = serde_json::from_value(t["recipes"].clone()).unwrap();
        let l = f.call("ledger.query", json!({"kind": "run", "limit": 5})).unwrap();
        let rows: Vec<LedgerRow> = serde_json::from_value(l["rows"].clone()).unwrap();
        assert!(rows.iter().all(|r| r.kind == "run"));
        assert!(rows.windows(2).all(|w| w[0].ts >= w[1].ts));
    }

    fn status_of(f: &Fake) -> StatusResult {
        serde_json::from_value(f.call("status.get", json!({})).unwrap()).unwrap()
    }

    #[test]
    fn status_lamps_answer_in_contract_types_and_default_to_the_owners_machine() {
        let (f, _) = fake();
        let s = status_of(&f);
        let ids: Vec<&str> = s.components.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["bridge", "driver", "hwinfo", "events", "bios", "smu"], "benchd's six; the app adds its own `helper`");
        assert!(s.components.iter().all(|c| c.since.is_some()));
        let state = |id: &str| s.components.iter().find(|c| c.id == id).unwrap().state;
        assert_eq!((state("bridge"), state("hwinfo"), state("smu")), (ComponentState::Ok, ComponentState::Ok, ComponentState::Ok), "the owner's SMU lamp is green");
        let smu = s.components.iter().find(|c| c.id == "smu").unwrap();
        assert_eq!(smu.detail, "CO from SMU, Shaper from BIOS (SMU 98.82.0).");
        // a refresh is accepted and answers the same
        assert_eq!(f.call("status.get", json!({"refresh": true})).unwrap(), f.call("status.get", json!({})).unwrap());
    }

    #[test]
    fn gpu_memory_follows_the_demo_vram_sensors_and_stays_in_contract_shape() {
        let (f, _) = fake();
        let snap: Snapshot = serde_json::from_value(f.call("sensors.snapshot", json!({})).unwrap()).unwrap();
        let driver = |id: &str| snap.readings.iter().find(|r| r.id == id).unwrap().value;
        let m: GpuMemory = serde_json::from_value(f.call("gpu.memory", json!({})).unwrap()).unwrap();
        assert_eq!(m.adapters.iter().map(|a| a.gpu).collect::<Vec<_>>(), vec![Some(0), Some(1)]);
        let d = &m.adapters[0];
        // Windows counts about half a GB less than the driver's total - free
        let gap = driver("gpu.0.vram.used") - d.dedicated_used.unwrap() as f64;
        assert!((gap - 0.5 * GIB).abs() < 1.0, "gap {gap}");
        assert!(d.processes.len() <= 8 && d.processes.windows(2).all(|w| w[0].dedicated >= w[1].dedicated));
        assert!(d.processes.iter().all(|p| p.dedicated >= 16 * 1024 * 1024));
        assert!(m.note.contains("Shared memory counts under each process"));
    }

    #[test]
    fn every_status_scenario_parses_and_keeps_the_contract_rules() {
        for name in ["", "smu-partial", "hwinfo-off", "hwinfo-stale", "hwinfo-stopped", "bridge-restarted", "bridge-down", "driver-missing", "mixed"] {
            let list = status_scenario(name, "2026-12-01T10:00:00+07:00");
            let comps: Vec<StatusComponent> = serde_json::from_value(Value::Array(list)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(comps.len(), 6, "{name}");
            // an optional component is never red, whatever the scenario
            assert!(comps.iter().filter(|c| c.optional).all(|c| c.state != ComponentState::Fail), "{name}");
            if name == "smu-partial" {
                let s = comps.iter().find(|c| c.id == "smu").unwrap();
                assert_eq!(s.state, ComponentState::Warn);
                assert!(s.detail.contains("The BIOS settings do not provide it either."));
            }
            if name == "hwinfo-off" {
                let h = comps.iter().find(|c| c.id == "hwinfo").unwrap();
                assert_eq!((h.state, h.optional), (ComponentState::Off, true));
            }
        }
    }

    #[test]
    fn status_subscribe_gates_the_update_and_hwinfo_stops_once() {
        let seen: Seen = Arc::default();
        let s2 = seen.clone();
        let f = Fake::new_with_status(Arc::new(move |m, p| s2.lock().unwrap().push((m.to_string(), p))), "hwinfo-stops", 3);
        for _ in 0..5 {
            f.tick();
        }
        // not subscribed: the state moved, nobody was told
        assert!(seen.lock().unwrap().iter().all(|(m, _)| m != "status.update"));
        let hw = |f: &Fake| status_of(f).components.into_iter().find(|c| c.id == "hwinfo").unwrap();
        assert_eq!(hw(&f).state, ComponentState::Warn);
        let s3 = seen.clone();
        let f2 = Fake::new_with_status(Arc::new(move |m, p| s3.lock().unwrap().push((m.to_string(), p))), "hwinfo-stops", 3);
        assert_eq!(hw(&f2).state, ComponentState::Ok, "it starts fine");
        f2.call("status.subscribe", json!({})).unwrap();
        for _ in 0..5 {
            f2.tick();
        }
        let updates: Vec<Value> = seen.lock().unwrap().iter().filter(|(m, _)| m == "status.update").map(|(_, p)| p.clone()).collect();
        assert_eq!(updates.len(), 1, "one change, one notification");
        let r: StatusResult = serde_json::from_value(updates[0].clone()).unwrap();
        assert_eq!(r.components.len(), 6);
        assert_eq!(r.components.iter().find(|c| c.id == "hwinfo").unwrap().state, ComponentState::Warn);
    }

    #[test]
    fn stats_move_and_reset() {
        let (f, _) = fake();
        for _ in 0..5 {
            f.tick();
        }
        let s: StatsResult = serde_json::from_value(f.call("sensors.stats", json!({})).unwrap()).unwrap();
        let st = s.stats["cpu.tctl"];
        assert!(st.n >= 5 && st.min <= st.avg && st.avg <= st.max);
        f.call("sensors.reset_stats", json!({})).unwrap();
        let s: StatsResult = serde_json::from_value(f.call("sensors.stats", json!({})).unwrap()).unwrap();
        assert!(s.stats.is_empty());
    }

    #[test]
    fn subscribe_gates_notifications() {
        let (f, seen) = fake();
        f.tick();
        assert!(seen.lock().unwrap().iter().all(|(m, _)| m != "sensors.update"));
        f.call("sensors.subscribe", json!({"interval_ms": 1000})).unwrap();
        f.tick();
        assert!(seen.lock().unwrap().iter().any(|(m, _)| m == "sensors.update"));
    }

    #[test]
    fn writes_are_not_in_v1() {
        let (f, _) = fake();
        for m in ["tune.set_co", "tune.set_pbo", "tune.set_shaper", "fans.set_duty"] {
            assert_eq!(f.call(m, json!({})).unwrap_err().code, err::NOT_IN_V1);
        }
        assert_eq!(f.call("nope", json!({})).unwrap_err().code, -32601);
    }

    #[test]
    fn bench_run_progress_busy_stop_and_ledger() {
        let (f, seen) = fake();
        let r = f.call("bench.run", json!({"test": "vmap", "params": {}, "profile": "C9"})).unwrap();
        let id = r["run_id"].as_str().unwrap().to_string();
        assert_eq!(f.call("bench.run", json!({"test": "catch"})).unwrap_err().code, err::BUSY);
        assert_eq!(f.call("bench.run", json!({"test": "nope"})).unwrap_err().code, err::NOT_FOUND);
        f.tick();
        f.tick();
        let p: RunProgress = serde_json::from_value(seen.lock().unwrap().iter().rev().find(|(m, _)| m == "bench.progress").unwrap().1.clone()).unwrap();
        assert_eq!(p.run_id, id);
        assert_eq!(p.state, RunState::Running);
        assert!(p.pct > 0.0 && p.pct < 100.0);
        f.call("bench.stop", json!({"run_id": id})).unwrap();
        f.tick();
        let p: RunProgress = serde_json::from_value(seen.lock().unwrap().iter().rev().find(|(m, _)| m == "bench.progress").unwrap().1.clone()).unwrap();
        assert_eq!(p.state, RunState::Stopped);
        // the run is in the ledger and a new one can start
        let l = f.call("ledger.query", json!({"kind": "run"})).unwrap();
        assert!(l["rows"].as_array().unwrap().iter().any(|r| r["id"] == id.as_str()));
        f.call("bench.run", json!({"test": "vmap"})).unwrap();
    }

    #[test]
    fn the_overnight_soaks_are_listed_in_their_group_and_a_simulated_one_reports_live_cycle_and_phase() {
        let (f, seen) = fake();
        let t = f.call("bench.tests", json!({})).unwrap();
        let defs: Vec<TestDef> = serde_json::from_value(t["builtin"].clone()).unwrap();
        let group = |id: &str| defs.iter().find(|d| d.id == id).and_then(|d| d.group.clone());
        assert_eq!(group("catch").as_deref(), Some("quick"));
        for id in ["soak_light", "soak_idle", "soak_heavy"] {
            assert_eq!(group(id).as_deref(), Some("soak"), "{id}");
        }
        let id = f.call("bench.run", json!({"test": "soak_light", "params": {"hours": 6}, "profile": "C9"})).unwrap()["run_id"].as_str().unwrap().to_string();
        for _ in 0..30 {
            f.tick();
        }
        let p: RunProgress = serde_json::from_value(seen.lock().unwrap().iter().rev().find(|(m, _)| m == "bench.progress").unwrap().1.clone()).unwrap();
        assert_eq!((p.run_id.as_str(), p.state), (id.as_str(), RunState::Running));
        let live: SoakLive = serde_json::from_value(p.result.unwrap()["live"].clone()).unwrap();
        assert_eq!((live.kind.as_str(), live.phase.as_str()), ("soak_light", "catch"));
        assert!(live.cycle >= 2 && live.elapsed_s + live.remaining_s == 6 * 3600);
        for _ in 0..70 {
            f.tick();
        }
        let last: RunProgress = serde_json::from_value(seen.lock().unwrap().iter().rev().find(|(m, _)| m == "bench.progress").unwrap().1.clone()).unwrap();
        assert_eq!(last.state, RunState::Passed);
        let s: SoakSummary = serde_json::from_value(last.result.unwrap()["soak"].clone()).unwrap();
        assert_eq!((s.kind.as_str(), s.outcome.as_str(), s.cycles_complete), ("soak_light", "finished", 6));
        // and the ledger row carries it as data.summary
        let rows = f.call("ledger.query", json!({"kind": "run", "limit": 5})).unwrap();
        let row = rows["rows"].as_array().unwrap().iter().find(|r| r["id"] == id.as_str()).unwrap();
        let _: SoakSummary = serde_json::from_value(row["data"]["summary"].clone()).unwrap();
    }

    #[test]
    fn bench_run_completes() {
        let (f, seen) = fake();
        f.call("bench.run", json!({"test": "screen"})).unwrap();
        for _ in 0..25 {
            f.tick();
        }
        let last: RunProgress = serde_json::from_value(seen.lock().unwrap().iter().rev().find(|(m, _)| m == "bench.progress").unwrap().1.clone()).unwrap();
        assert_eq!(last.state, RunState::Passed);
        assert_eq!(last.pct, 100.0);
        assert!(last.ended.is_some());
    }

    #[test]
    fn v02_readings_carry_device_names_and_the_integrated_flag() {
        let (f, _) = fake();
        for _ in 0..3 {
            f.tick();
        }
        let snap = f.call("sensors.snapshot", json!({})).unwrap();
        let rs = snap["readings"].as_array().unwrap();
        let get = |id: &str| rs.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(get("cpu.tctl")["device"], "AMD Ryzen 9 9950X");
        assert_eq!(get("gpu.0.temp")["device"], "NVIDIA GeForce RTX 4070 Ti SUPER");
        assert_eq!(get("gpu.1.temp")["integrated"], true);
        assert!(get("gpu.0.temp").get("integrated").is_none(), "only the iGPU is flagged");
        assert_eq!(get("drive.0.temp")["device"], get("drive.1.temp")["device"], "two drives share a name on purpose");
        assert_eq!(get("disk.2.read_rate")["device"], get("drive.2.temp")["device"]);
        assert!(rs.iter().all(|r| r["value"].as_f64().is_some_and(|v| v.is_finite())));
        // the measurement fix: usage_min for every core (never above the busier thread), the HWiNFO machine's source tags, no id twice
        for i in 0..16 {
            let (hi, lo) = (get(&format!("cpu.core.{i}.usage"))["value"].as_f64().unwrap(), get(&format!("cpu.core.{i}.usage_min"))["value"].as_f64().unwrap());
            assert!(lo <= hi, "core {i}: usage_min {lo} above usage {hi}");
            assert_eq!(get(&format!("cpu.core.{i}.eff_clock"))["source"], "hwinfo");
            assert_eq!(get(&format!("cpu.core.{i}.vid"))["source"], "hwinfo");
        }
        let mut ids: Vec<&str> = rs.iter().map(|r| r["id"].as_str().unwrap()).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "no reading id twice");
        // and the whole snapshot still parses as the contract type (device/integrated are extra keys to it)
        let _: Snapshot = serde_json::from_value(snap).unwrap();
    }

    #[test]
    fn core_probe_is_in_the_ledger_and_a_probe_run_adds_another() {
        let (f, _) = fake();
        let t = f.call("bench.tests", json!({})).unwrap();
        assert!(t["builtin"].as_array().unwrap().iter().any(|d| d["id"] == "probe"));
        let rows = |f: &Fake| f.call("ledger.query", json!({"kind": "run", "limit": 50})).unwrap()["rows"].as_array().unwrap().clone();
        let with_probe = |rows: &[Value]| rows.iter().filter(|r| r["data"].get("probe").is_some()).count();
        let before = rows(&f);
        assert_eq!(with_probe(&before), 1);
        let probe = before.iter().find(|r| r["data"].get("probe").is_some()).unwrap();
        assert_eq!(probe["profile"], "C9");
        assert_eq!(probe["data"]["probe"]["cores"].as_array().unwrap().len(), 16);
        f.call("bench.run", json!({"test": "probe", "params": {}, "profile": "C9"})).unwrap();
        for _ in 0..30 {
            f.tick();
        }
        assert_eq!(with_probe(&rows(&f)), 2);
    }

    #[test]
    fn rfc3339_now_is_shaped_right() {
        let s = now_rfc3339();
        assert_eq!(s.len(), 20);
        assert!(s.ends_with('Z') && &s[4..5] == "-" && &s[10..11] == "T");
    }
}
