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

fn builtin_tests() -> Vec<Value> {
    vec![
        json!({"id":"catch","name":"Catch test","kind":"builtin","params":{"rounds":{"type":"int","default":4,"min":1,"max":48},"cores":{"type":"int_list","default":"all"}},"destructive":false}),
        json!({"id":"screen","name":"Quick per-core screen","kind":"builtin","params":{"cores":{"type":"int_list","default":"all"}},"destructive":false}),
        json!({"id":"idle","name":"Idle-transition test","kind":"builtin","params":{"minutes":{"type":"int","default":30,"min":5,"max":120}},"destructive":false}),
        json!({"id":"vmap","name":"Voltage / clock map","kind":"builtin","params":{},"destructive":false}),
    ]
}

/// Seconds the simulated run takes.
fn run_seconds(test: &str) -> u64 {
    match test {
        "catch" => 30,
        "screen" => 20,
        "idle" => 25,
        "vmap" => 20,
        _ => 40,
    }
}

impl Fake {
    pub fn new(emit: Emit) -> Arc<Fake> {
        let mut snapshot = parse(SNAPSHOT);
        add_fan_duty(&mut snapshot);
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
            ledger: serde_json::from_value(parse(LEDGER)).expect("ledger fixture"),
            run: None,
            next_run: 1,
            event_after,
            event_sent: false,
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
            // bench progress
            if let Some(run) = st.run.as_mut() {
                run.elapsed += 1;
                let stopped = run.stop;
                let done = run.elapsed >= run.duration_s;
                let progress = progress_json(run, if stopped { "stopped" } else if done { "passed" } else { "running" }, st.t);
                if stopped || done {
                    let (name, state) = (run.name.clone(), if stopped { "stopped" } else { "pass" });
                    let id = run.id.clone();
                    let started = run.started.clone();
                    st.run = None;
                    let note = if stopped { "Stopped by the user (simulated run)." } else { "Simulated run from the fake backend. No hardware was touched." };
                    st.ledger.push(json!({"id": id, "kind": "run", "ts": started, "profile": "C9", "data": {"bench": name, "result": state, "note": note}}));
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
    ((t / 9.0).sin().max(0.0) * 0.85 + 0.08 + 0.04 * (t / 1.7).sin()).clamp(0.0, 1.0)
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
                let (clk, eff, usage) = core_sim(i, t, load, heavy);
                match *kind {
                    "clock" => round(clk, 0),
                    "eff_clock" => round(eff, 0),
                    _ => round(usage * 100.0, 0),
                }
            }),
            ["cpu", "vcore"] => Some(round(0.99 + 0.31 * load, 3)),
            ["cpu", "vid"] => Some(round(1.0 + 0.3 * load, 3)),
            ["cpu", "vsoc"] => Some(round(1.2 + 0.004 * t.sin(), 3)),
            ["mem", "dimm", slot, "temp"] => Some(round(if slot.starts_with('A') { 37.0 } else { 38.3 } + 6.0 * load, 1)),
            ["mem", "ram", "used"] => Some((17.8e9 + 0.4e9 * (t / 11.0).sin() + 1.3e9) .round()),
            ["gpu", _, "temp"] => Some(round(41.0 + 4.0 * load, 0)),
            ["gpu", _, "hotspot"] => Some(round(52.0 + 6.0 * load, 0)),
            ["gpu", _, "power"] => Some(round(28.0 + 12.0 * load, 0)),
            ["gpu", _, "usage"] => Some(round(4.0 + 6.0 * load, 0)),
            ["gpu", _, "vram", "used"] => Some((3.1e9 + 0.3e9 * (t / 13.0).sin() + 0.23e9).round()),
            ["board", "vrm", "temp"] => Some(round(44.0 + 12.0 * load, 0)),
            ["board", "chipset", "temp"] => Some(round(52.0 + (t / 17.0).sin(), 0)),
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
fn core_sim(i: u32, t: f64, load: f64, heavy: bool) -> (f64, f64, f64) {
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
    (clk_ghz * 1000.0, eff_ghz * 1000.0, u)
}

// ---------- time (no chrono: RFC 3339 in UTC) ----------

pub fn now_rfc3339() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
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
    fn rfc3339_now_is_shaped_right() {
        let s = now_rfc3339();
        assert_eq!(s.len(), 20);
        assert!(s.ends_with('Z') && &s[4..5] == "-" && &s[10..11] == "T");
    }
}
