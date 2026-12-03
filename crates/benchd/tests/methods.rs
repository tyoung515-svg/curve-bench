//! Every contract method through the real request handler (`server::handle_line`), in process, with all-fake backends.
//! Results are deserialized into the `cb-types` structs, so a drift between benchd and the contract fails here.

use benchd::backends::*;
use benchd::daemon::{Daemon, DaemonConfig, Session};
use benchd::fakes::*;
use benchd::paths::DataDir;
use benchd::server::handle_line;
use cb_types::*;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct Rig {
    d: Arc<Daemon>,
    s: Arc<Session>,
    rx: mpsc::Receiver<String>,
    bridge: Arc<FakeBridge>,
    runner: Arc<FakeBenchRunner>,
    events: Arc<FakeEventSource>,
    ledger: Arc<FakeLedger>,
    next_id: u64,
}

async fn rig() -> Rig {
    rig_with(|_| {}).await
}

async fn rig_with(tweak: impl FnOnce(&mut DaemonConfig)) -> Rig {
    let bridge = Arc::new(FakeBridge::new());
    let runner = Arc::new(FakeBenchRunner::new(None));
    let events = Arc::new(FakeEventSource::new(None));
    let ledger = Arc::new(FakeLedger::new());
    let backends = Backends { bridge: bridge.clone(), bios: Arc::new(FakeBiosReader), events: events.clone(), ledger: ledger.clone(), bench: runner.clone() };
    let mut cfg = DaemonConfig::new(DataDir::new("unused-in-memory"));
    cfg.persist = false;
    cfg.default_poll = Duration::from_millis(250);
    tweak(&mut cfg);
    let d = Daemon::new(cfg, backends);
    d.start();
    let (tx, rx) = mpsc::channel(256);
    let s = Session::new(d.hub.new_id(), tx);
    d.hub.add(s.clone());
    Rig { d, s, rx, bridge, runner, events, ledger, next_id: 1 }
}

impl Rig {
    /// Send a request and return the whole response object.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        let resp = handle_line(&self.d, &self.s, line.as_bytes()).await.expect("a request with an id is answered");
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["id"], id);
        assert_eq!(v["jsonrpc"], "2.0");
        v
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("error").is_none(), "{method} failed: {v}");
        assert_eq!(v["result"]["v"], 1, "{method}: result must carry v:1");
        v["result"].clone()
    }

    async fn err(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("result").is_none(), "{method} should have failed: {}", v.to_string().chars().take(300).collect::<String>());
        assert_eq!(v["error"]["data"]["v"], 1, "{method}: error.data must carry v:1");
        v["error"].clone()
    }

    /// Drain queued notifications for `method`.
    async fn notifications(&mut self, method: &str, wait: Duration) -> Vec<Value> {
        let mut out = vec![];
        let deadline = tokio::time::Instant::now() + wait;
        while let Ok(Some(l)) = tokio::time::timeout_at(deadline, self.rx.recv()).await {
            let v: Value = serde_json::from_str(&l).unwrap();
            assert!(v.get("id").is_none(), "notifications have no id: {l}");
            if v["method"] == method {
                out.push(v["params"].clone());
            }
        }
        out
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn system_info_is_probed_and_read_only() {
    let mut r = rig().await;
    let res = r.ok("system.info", json!({})).await;
    let info: SystemInfo = serde_json::from_value(res).unwrap();
    assert_eq!(info.v, 1);
    assert_eq!(info.cpu.name, "AMD Ryzen 9 9950X 16-Core Processor");
    assert_eq!(info.cpu.cores, 16);
    assert_eq!(info.cpu.ccds, 2);
    assert_eq!(info.smu_version.as_deref(), Some("98.82.0"));
    assert_eq!(info.bridge, "up");
    assert_eq!(info.board.model, "ROG STRIX X870-F GAMING WIFI");
    // probed from the bridge: CO and PBO readable, Shaper not (UNKNOWN_CMD), nothing writable
    assert!(info.caps.co_read && info.caps.pbo_read);
    assert!(!info.caps.shaper_read, "the probe said UNKNOWN_CMD");
    assert!(!info.caps.co_write && !info.caps.pbo_write && !info.caps.shaper_write && !info.caps.fans_write);
    assert!(info.caps.nvram_read);
    assert_eq!(info.caps.ifr_layout.as_deref(), Some("asus-ocmr/1804"));
    assert!(info.caps.sensors);
    assert_eq!(info.benchd_version, env!("CARGO_PKG_VERSION"));
}

#[tokio::test(flavor = "multi_thread")]
async fn system_info_follows_the_bridge_state() {
    let mut r = rig().await;
    r.ok("system.info", json!({})).await;
    r.bridge.set_down(true);
    let info: SystemInfo = serde_json::from_value(r.ok("system.info", json!({})).await).unwrap();
    assert_eq!(info.bridge, "down");
    // a snapshot younger than 400 ms may still come from the cache; wait it out
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.err("sensors.snapshot", json!({})).await["code"], err::BRIDGE_DOWN);
    assert_eq!(r.err("tune.live", json!({})).await["code"], err::BRIDGE_DOWN);
    r.bridge.set_down(false);
    assert!(r.call("sensors.snapshot", json!({})).await.get("result").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn sensors_snapshot_stats_and_reset() {
    let mut r = rig().await;
    let snap: Snapshot = serde_json::from_value(r.ok("sensors.snapshot", json!({})).await).unwrap();
    assert!(snap.readings.iter().any(|x| x.id == "cpu.tctl" && x.unit == "C"));
    assert!(snap.readings.iter().all(|x| x.value.is_finite()));
    let stats: StatsResult = serde_json::from_value(r.ok("sensors.stats", json!({})).await).unwrap();
    let t = stats.stats["cpu.tctl"];
    assert!(t.n >= 1 && t.min <= t.avg && t.avg <= t.max);
    let since_before = stats.since.clone();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let reset = r.ok("sensors.reset_stats", json!({})).await;
    assert_ne!(reset["since"], since_before);
    let after: StatsResult = serde_json::from_value(r.ok("sensors.stats", json!({})).await).unwrap();
    assert_eq!(after.since, reset["since"]);
    assert!(after.stats.is_empty() || after.stats["cpu.tctl"].n <= 2, "stats restarted");
}

#[tokio::test(flavor = "multi_thread")]
async fn sensor_subscription_obeys_the_interval_floor_and_pushes_updates() {
    let mut r = rig().await;
    for bad in [0u64, 100, 249] {
        let e = r.err("sensors.subscribe", json!({"interval_ms": bad})).await;
        assert_eq!(e["code"], err::LIMIT_REFUSED, "{bad}");
        assert_eq!(e["data"]["limit"], "sensors.min_interval_ms");
    }
    assert_eq!(r.err("sensors.subscribe", json!({"interval_ms": 3_600_000})).await["code"], -32602);
    assert_eq!(r.ok("sensors.subscribe", json!({"interval_ms": 250})).await["ok"], true);
    let updates = r.notifications("sensors.update", Duration::from_millis(1800)).await;
    assert!(updates.len() >= 3, "expected several updates at 250 ms, got {}", updates.len());
    for u in &updates {
        let _: Snapshot = serde_json::from_value(u.clone()).unwrap();
    }
    // default interval when none is given
    assert_eq!(r.ok("sensors.subscribe", json!({})).await["ok"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn tune_live_never_shows_unsupported_shaper_as_values() {
    let mut r = rig().await;
    let t: LiveTune = serde_json::from_value(r.ok("tune.live", json!({})).await).unwrap();
    assert_eq!(t.co.as_ref().unwrap().len(), 16);
    assert_eq!(t.co.as_ref().unwrap()[0], -26);
    assert_eq!(t.pbo.as_ref().unwrap().ppt_w, Some(225.0));
    assert!(t.shaper.is_none());
    let why = t.shaper_reason.unwrap();
    assert!(why.starts_with("Unsupported:") && why.contains("UNKNOWN_CMD") && why.contains("98.82.0"), "{why}");
    assert!(t.co_reason.is_none() && t.pbo_reason.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn tune_bios_events_and_bench_lists() {
    let mut r = rig().await;
    let b: BiosTune = serde_json::from_value(r.ok("tune.bios", json!({})).await).unwrap();
    assert_eq!(b.bios_version, "1804");
    assert_eq!(b.co.unwrap()[0], -26);

    let all: Vec<Event> = serde_json::from_value(r.ok("events.list", json!({})).await["events"].clone()).unwrap();
    assert_eq!(all.len(), 2);
    assert!(all.windows(2).all(|w| w[0].ts <= w[1].ts), "oldest first");
    let since: Vec<Event> = serde_json::from_value(r.ok("events.list", json!({"since": "2026-11-30T00:00:00+07:00"})).await["events"].clone()).unwrap();
    assert_eq!(since.len(), 1);
    assert_eq!(since[0].kind, EventKind::UncleanShutdown);
    let prev: Vec<Event> = serde_json::from_value(r.ok("events.list", json!({"boot": "previous"})).await["events"].clone()).unwrap();
    assert!(prev.iter().all(|e| e.kind == EventKind::UncleanShutdown));
    assert_eq!(r.err("events.list", json!({"since": "yesterday"})).await["code"], -32602);
    assert_eq!(r.err("events.list", json!({"boot": "next"})).await["code"], -32602);

    let tests = r.ok("bench.tests", json!({})).await;
    let builtin: Vec<TestDef> = serde_json::from_value(tests["builtin"].clone()).unwrap();
    let recipes: Vec<Recipe> = serde_json::from_value(tests["recipes"].clone()).unwrap();
    assert!(builtin.iter().any(|t| t.id == "catch"));
    assert!(recipes.iter().any(|t| t.id == "corecycler-screen-1iter"));
}

#[tokio::test(flavor = "multi_thread")]
async fn events_subscription_pushes_runner_and_benchd_events() {
    let mut r = rig().await;
    assert_eq!(r.ok("events.subscribe", json!({})).await["ok"], true);
    let ev: Vec<Event> = serde_json::from_str(FIX_EVENTS).unwrap();
    r.events.emit(ev[0].clone());
    let got = r.notifications("events.new", Duration::from_millis(500)).await;
    assert_eq!(got.len(), 1);
    let e: Event = serde_json::from_value(got[0].clone()).unwrap();
    assert_eq!(e.id, ev[0].id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_bridge_raises_a_bridge_down_event() {
    let mut r = rig().await;
    r.ok("events.subscribe", json!({})).await;
    r.d.raise_event(Event {
        id: "ev-test-bridge".into(),
        ts: benchd::util::now_ts(),
        level: Level::Fail,
        kind: EventKind::BridgeDown,
        title: "cb-bridge is down".into(),
        core: None, cpu: None, bank: None, bank_name: None, status: None,
        detail: "test".into(),
        profile: None,
        source: "benchd/bridge".into(),
    })
    .await;
    assert_eq!(r.notifications("events.new", Duration::from_millis(300)).await.len(), 1);
    // remembered for events.list and written to the ledger as an event row
    let all: Vec<Event> = serde_json::from_value(r.ok("events.list", json!({})).await["events"].clone()).unwrap();
    assert!(all.iter().any(|e| e.kind == EventKind::BridgeDown));
    assert!(r.ledger.rows().iter().any(|x| x.id == "ev-test-bridge" && x.kind == "event"));
}

// ---------------------------------------------------------------------------------------------------
// status.get / status.subscribe: the connection lamps
// ---------------------------------------------------------------------------------------------------

fn status_of(v: &Value) -> Vec<StatusComponent> {
    serde_json::from_value::<StatusResult>(v.clone()).unwrap_or_else(|e| panic!("not a StatusResult ({e}): {v}")).components
}

fn comp<'a>(c: &'a [StatusComponent], id: &str) -> &'a StatusComponent {
    c.iter().find(|x| x.id == id).unwrap_or_else(|| panic!("no component {id} in {c:?}"))
}

/// The background check is out of the way (an hour), so a test sees exactly the checks it asks for.
fn no_background_status(c: &mut DaemonConfig) {
    c.status_tick = Duration::from_secs(3600);
}

// ---------- gpu.memory ----------

#[tokio::test(flavor = "multi_thread")]
async fn gpu_memory_without_a_source_is_an_empty_answer_in_contract_shape() {
    let mut r = rig().await;
    let m: GpuMemory = serde_json::from_value(r.ok("gpu.memory", json!({})).await).unwrap();
    assert!(m.adapters.is_empty(), "no counters on this rig (the config leaves them off)");
    assert!(m.note.contains("Shared memory counts under each process"));
    assert!(chrono::DateTime::parse_from_rfc3339(&m.ts).is_ok(), "ts is RFC 3339: {}", m.ts);
}

#[tokio::test(flavor = "multi_thread")]
async fn gpu_memory_matches_the_adapters_to_the_sensor_gpus_and_lists_the_biggest_processes() {
    let mut r = rig().await;
    let fake = Arc::new(benchd::gpumem::FakeGpuMem::demo());
    r.d.gpu_mem.set_source(fake.clone());
    let m: GpuMemory = serde_json::from_value(r.ok("gpu.memory", json!({})).await).unwrap();
    // the all-fake machine's sensors carry gpu.0 (the RTX 4070 Ti SUPER) and gpu.1 (its integrated Radeon); the demo source has both adapters
    let nv = m.adapters.iter().find(|a| a.gpu == Some(0)).expect("the discrete GPU is matched by name");
    assert_eq!(nv.name.as_deref(), Some("NVIDIA GeForce RTX 4070 Ti SUPER"));
    assert!(nv.dedicated_used.unwrap() > 0 && nv.dedicated_total.unwrap() > nv.dedicated_used.unwrap());
    assert_eq!(nv.process_count, 6, "six hold something, one of them under 16 MiB");
    assert_eq!(nv.processes.len(), 5);
    assert!(nv.processes.windows(2).all(|w| w[0].dedicated >= w[1].dedicated));
    assert_eq!(nv.processes[0].name.as_deref(), Some("game.exe"));
    let igpu = m.adapters.iter().find(|a| a.gpu == Some(1)).expect("the integrated GPU is matched too");
    assert_eq!(igpu.name.as_deref(), Some("AMD Radeon(TM) Graphics"));
    assert_eq!(igpu.processes.len(), 2);
    assert_eq!(m.adapters.iter().map(|a| a.gpu).collect::<Vec<_>>(), vec![Some(0), Some(1)], "in gpu order");
    // the list only names executables: no paths, no arguments
    assert!(m.adapters.iter().flat_map(|a| &a.processes).all(|p| p.name.as_deref().is_none_or(|n| !n.contains('\\') && !n.contains('/') && !n.contains(' '))));
    // a second and third call inside five seconds read nothing new
    for _ in 0..2 {
        r.ok("gpu.memory", json!({})).await;
    }
    assert_eq!(fake.calls.load(std::sync::atomic::Ordering::SeqCst), 1, "the counters are read at most every 5 s");
    // the bridge being down leaves the adapters unmatched, it does not fail the call
    r.bridge.set_down(true);
    let _ = r.ok("gpu.memory", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gpu_memory_is_read_only_and_takes_no_params() {
    let mut r = rig().await;
    // `gpu.memory` is the only gpu.* method; anything that would act on a GPU is not a method at all
    for m in ["gpu.set", "gpu.reset", "gpu.memory.free", "gpu.kill"] {
        assert_eq!(r.err(m, json!({})).await["code"], -32601, "{m}");
    }
    let m: GpuMemory = serde_json::from_value(r.ok("gpu.memory", json!({"anything": 1})).await).unwrap();
    assert!(m.adapters.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn status_get_answers_the_contract_components_for_the_all_fake_machine() {
    let mut r = rig_with(no_background_status).await;
    let res = r.ok("status.get", json!({})).await;
    let c = status_of(&res);
    // benchd's six, in display order, never the app's own `helper`
    assert_eq!(c.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["bridge", "driver", "hwinfo", "events", "bios", "smu"]);
    assert!(c.iter().all(|x| x.since.as_deref().is_some_and(|t| chrono::DateTime::parse_from_rfc3339(t).is_ok())), "since is an RFC 3339 time");
    // the same machine as the contract's example (the fixture), ignoring `since`
    let fixture: StatusResult = serde_json::from_str(FIX_STATUS).unwrap();
    for (got, want) in c.iter().zip(fixture.components.iter()) {
        assert_eq!((&got.id, got.state, &got.detail, got.optional), (&want.id, want.state, &want.detail, want.optional), "{}", want.id);
    }
    // HWiNFO is the one optional component
    assert_eq!(c.iter().filter(|x| x.optional).map(|x| x.id.as_str()).collect::<Vec<_>>(), ["hwinfo"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn status_get_serves_the_last_check_and_refresh_checks_now() {
    let mut r = rig_with(no_background_status).await;
    let first = status_of(&r.ok("status.get", json!({})).await);
    assert_eq!(comp(&first, "hwinfo").state, ComponentState::Ok);
    // HWiNFO stops sharing (the 12 hour case): a plain get still says what it said, a refresh looks again
    r.bridge.set_hwinfo("off", Some(true), true);
    let cached = status_of(&r.ok("status.get", json!({})).await);
    assert_eq!(comp(&cached, "hwinfo").state, ComponentState::Ok, "no refresh, no new look");
    let fresh = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    let h = comp(&fresh, "hwinfo");
    assert_eq!(h.state, ComponentState::Warn);
    assert!(h.detail.contains("stopped sharing") && h.detail.contains("12 hours"), "{}", h.detail);
    assert!(h.since.is_some() && h.since >= comp(&first, "hwinfo").since, "it has a since, not older than the state it replaced");
    // the user switches it on again and presses "check again"
    r.bridge.set_hwinfo("ok", None, true);
    let again = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&again, "hwinfo").state, ComponentState::Ok);
    // everything else kept its `since` through all of this
    assert_eq!(comp(&again, "bridge").since, comp(&first, "bridge").since);
    assert_eq!(comp(&again, "smu").since, comp(&first, "smu").since);
}

#[tokio::test(flavor = "multi_thread")]
async fn hwinfo_that_is_off_or_stale_is_grey_or_amber_and_never_red() {
    let mut r = rig_with(no_background_status).await;
    // never ran: grey, the contract's words
    r.bridge.set_hwinfo("off", Some(false), false);
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&c, "hwinfo").state, ComponentState::Off);
    assert!(comp(&c, "hwinfo").detail.contains("memory timings and DIMM rails need HWiNFO with shared memory"));
    // the map is there but not updating
    r.bridge.set_hwinfo("stale", Some(true), true);
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&c, "hwinfo").state, ComponentState::Warn);
    // none of this touches the other lamps
    assert!(c.iter().filter(|x| x.id != "hwinfo").all(|x| x.state == ComponentState::Ok));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_bridge_is_a_fault_and_what_depends_on_it_is_unknown() {
    let mut r = rig_with(no_background_status).await;
    r.ok("status.get", json!({})).await;
    r.bridge.set_down(true);
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&c, "bridge").state, ComponentState::Fail);
    assert!(comp(&c, "bridge").detail.contains("until benchd restarts"));
    for id in ["driver", "hwinfo", "smu"] {
        assert_eq!(comp(&c, id).state, ComponentState::Off, "{id} cannot be known without the bridge");
    }
    assert_eq!(comp(&c, "events").state, ComponentState::Ok, "the event watch does not go through the bridge");
    assert_eq!(comp(&c, "bios").state, ComponentState::Ok, "neither does the BIOS read");
    // it comes back: everything is checked again, `since` of the bridge moved
    r.bridge.set_down(false);
    let back = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&back, "bridge").state, ComponentState::Ok);
    assert_eq!(comp(&back, "smu").state, ComponentState::Ok);
    assert_eq!(comp(&back, "smu").detail, "CO from SMU, Shaper from BIOS (SMU 98.82.0).");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_restarted_a_moment_ago_is_a_warning_and_a_missing_driver_a_fault() {
    let mut r = rig_with(no_background_status).await;
    r.bridge.set_restarted_ago(Some(Duration::from_secs(90)));
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&c, "bridge").state, ComponentState::Warn);
    assert!(comp(&c, "bridge").detail.contains("restarted at 09:41"), "{}", comp(&c, "bridge").detail);
    r.bridge.set_restarted_ago(Some(Duration::from_secs(700)));
    assert_eq!(comp(&status_of(&r.ok("status.get", json!({"refresh": true})).await), "bridge").state, ComponentState::Ok);
    r.bridge.set_pawnio("missing");
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&c, "driver").state, ComponentState::Fail);
    assert!(comp(&c, "driver").detail.contains("not installed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bridge_too_old_for_status_leaves_driver_and_hwinfo_unknown_and_the_rest_alone() {
    let mut r = rig_with(no_background_status).await;
    r.bridge.set_status_error(Some(BridgeError::Command { error: "refused".into(), status: None }));
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    for id in ["driver", "hwinfo"] {
        assert_eq!(comp(&c, id).state, ComponentState::Off, "{id}");
        assert!(comp(&c, id).detail.contains("too old"), "{}", comp(&c, id).detail);
    }
    assert_eq!(comp(&c, "bridge").state, ComponentState::Ok);
    assert_eq!(comp(&c, "smu").state, ComponentState::Ok, "the SMU lamp comes from the probe (and the BIOS read), not from `status`");
    // an answer that is not the contract shape is unknown too, never a crash
    r.bridge.set_status_error(None);
    r.bridge.set_status_report(json!({"pawnio": 7}));
    let c = status_of(&r.ok("status.get", json!({"refresh": true})).await);
    assert_eq!(comp(&c, "driver").state, ComponentState::Off);
    assert!(comp(&c, "driver").detail.contains("not readable"));
}

#[tokio::test(flavor = "multi_thread")]
async fn status_subscribe_pushes_a_notification_when_something_changes_and_only_then() {
    let mut r = rig_with(|c| c.status_tick = Duration::from_millis(60)).await;
    // not subscribed: nothing is pushed, whatever changes
    r.bridge.set_hwinfo("stale", Some(true), true);
    assert!(r.notifications("status.update", Duration::from_millis(400)).await.is_empty(), "an unsubscribed client gets no status.update");
    // subscribe, then change something
    assert_eq!(r.ok("status.subscribe", json!({})).await["ok"], true);
    let quiet = r.notifications("status.update", Duration::from_millis(400)).await;
    assert!(quiet.is_empty(), "nothing changed since the subscription, so nothing is sent ({} sent)", quiet.len());
    r.bridge.set_hwinfo("ok", None, true);
    let got = r.notifications("status.update", Duration::from_millis(600)).await;
    assert_eq!(got.len(), 1, "one change, one notification");
    let c = status_of(&got[0]);
    assert_eq!(comp(&c, "hwinfo").state, ComponentState::Ok);
    assert_eq!(c.len(), 6, "the notification carries every component, not just the one that changed");
    // another change, the other way
    r.bridge.set_down(true);
    let got = r.notifications("status.update", Duration::from_millis(600)).await;
    assert!(!got.is_empty());
    assert_eq!(comp(&status_of(got.last().unwrap()), "bridge").state, ComponentState::Fail);
}

#[tokio::test(flavor = "multi_thread")]
async fn status_get_checks_its_params_and_there_is_no_way_to_act_on_hwinfo() {
    let mut r = rig_with(no_background_status).await;
    assert_eq!(r.err("status.get", json!({"refresh": "yes"})).await["code"], -32602);
    assert_eq!(r.err("status.get", json!("yes")).await["code"], -32602);
    assert!(r.call("status.get", Value::Null).await.get("result").is_some(), "no params at all is fine");
    // the methods the first design considered do not exist: the status methods only read
    for m in ["hwinfo.restart", "hwinfo.enable", "status.fix", "status.set"] {
        assert_eq!(r.err(m, json!({})).await["code"], -32601, "{m}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tune_writes_fans_and_raw_hardware_are_refused() {
    let mut r = rig().await;
    for m in ["tune.set_co", "tune.set_pbo", "tune.set_shaper", "fans.set", "fans.curve", "tune.apply"] {
        let e = r.err(m, json!({"co": [0]})).await;
        assert_eq!(e["code"], err::NOT_IN_V1, "{m}");
    }
    for (m, limit) in [("nvram.write", "no_nvram_writes"), ("smu.send", "no_raw_hardware_access"), ("smn.write", "no_raw_hardware_access"), ("msr.write", "no_raw_hardware_access")] {
        let e = r.err(m, json!({})).await;
        assert_eq!(e["code"], err::LIMIT_REFUSED, "{m}");
        assert_eq!(e["data"]["limit"], limit);
    }
    let e = r.err("no.such.method", json!({})).await;
    assert_eq!(e["code"], -32601);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_run_at_a_time_and_every_run_lands_in_the_ledger() {
    let mut r = rig().await;
    let run = r.ok("bench.run", json!({"test": "catch", "params": {"rounds": 4}, "profile": "C9"})).await;
    let run_id = run["run_id"].as_str().unwrap().to_string();
    let progress = r.notifications("bench.progress", Duration::from_millis(300)).await;
    assert!(progress.iter().any(|p| serde_json::from_value::<RunProgress>(p.clone()).unwrap().state == RunState::Running));

    let busy = r.err("bench.run", json!({"test": "idle-transition"})).await;
    assert_eq!(busy["code"], err::BUSY);
    assert_eq!(busy["data"]["run_id"], run_id);
    assert_eq!(r.runner.started().len(), 1, "the runner was never asked for a second run");

    assert_eq!(r.err("bench.stop", json!({"run_id": "nope"})).await["code"], err::NOT_FOUND);
    assert_eq!(r.ok("bench.stop", json!({"run_id": run_id})).await["ok"], true);
    let progress = r.notifications("bench.progress", Duration::from_millis(500)).await;
    assert!(progress.iter().any(|p| serde_json::from_value::<RunProgress>(p.clone()).unwrap().state == RunState::Stopped));

    // the slot is free again and the stopped run is in the ledger with its profile
    let rows: Vec<LedgerRow> = serde_json::from_value(r.ok("ledger.query", json!({"kind": "run"})).await["rows"].clone()).unwrap();
    let mine = rows.iter().find(|x| x.id == format!("run-{run_id}")).expect("run recorded");
    assert_eq!(mine.profile.as_deref(), Some("C9"));
    assert_eq!(mine.data["bench"], "Catch test", "display name, like the existing ledgers");
    assert_eq!(mine.data["test"], "catch");
    assert_eq!(mine.data["result"], "stopped");
    let again = r.ok("bench.run", json!({"test": "catch"})).await;
    assert_ne!(again["run_id"], run_id.as_str());
    // a run that ends by itself frees the slot too
    r.runner.finish(again["run_id"].as_str().unwrap(), RunState::Passed);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(r.call("bench.run", json!({"test": "catch"})).await.get("result").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_test_is_not_found_and_does_not_hold_the_slot() {
    let mut r = rig().await;
    assert_eq!(r.err("bench.run", json!({"test": "nope"})).await["code"], err::NOT_FOUND);
    assert!(r.d.gate.active().is_none());
    assert_eq!(r.err("bench.run", json!({})).await["code"], -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_cannot_outlive_its_deadline() {
    let mut r = rig().await;
    let id = r.ok("bench.run", json!({"test": "catch", "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    // Seven hours on: past the six-hour built-in cap plus the grace period.
    r.d.enforce_deadline_at(Instant::now() + Duration::from_secs(7 * 3600)).await;
    assert!(r.d.gate.active().is_none(), "slot freed");
    let progress = r.notifications("bench.progress", Duration::from_millis(500)).await;
    let last: RunProgress = serde_json::from_value(progress.last().unwrap().clone()).unwrap();
    assert_eq!(last.state, RunState::Stopped);
    let rows = r.ledger.rows();
    assert!(rows.iter().any(|x| x.id == format!("run-{id}")), "the forced stop is recorded too (exactly once)");
    assert_eq!(rows.iter().filter(|x| x.id == format!("run-{id}")).count(), 1);
}

fn recipe() -> Recipe {
    serde_json::from_str(FIX_RECIPE).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn recipes_run_only_after_approval_and_only_unchanged() {
    let mut r = rig().await;
    // The fixture recipe sits in the runner's store with approved_by "user", but benchd never approved it: refused.
    let e = r.err("bench.run", json!({"test": "corecycler-screen-1iter"})).await;
    assert_eq!(e["code"], err::LIMIT_REFUSED);
    assert_eq!(e["data"]["limit"], "recipe.not_approved");
    assert!(r.runner.started().is_empty());

    // Saving needs an approver.
    for params in [json!({"recipe": recipe()}), json!({"recipe": recipe(), "approved_by": "agent"}), json!({"recipe": recipe(), "approved_by": ""})] {
        let e = r.err("bench.recipe_save", params).await;
        assert_eq!(e["code"], err::LIMIT_REFUSED);
        assert_eq!(e["data"]["limit"], "recipe.approval");
    }
    // Structural limits.
    let mut bad = recipe();
    bad.timeout_min = 0;
    assert_eq!(r.err("bench.recipe_save", json!({"recipe": bad, "approved_by": "user"})).await["data"]["limit"], "recipe.timeout");
    let mut bad = recipe();
    bad.id = "../evil".into();
    assert_eq!(r.err("bench.recipe_save", json!({"recipe": bad, "approved_by": "user"})).await["code"], -32602);

    // Approve and run: the runner is handed the exact recipe benchd verified.
    assert_eq!(r.ok("bench.recipe_save", json!({"recipe": recipe(), "approved_by": "mode:yolo"})).await["ok"], true);
    let id = r.ok("bench.run", json!({"test": "corecycler-screen-1iter", "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    let started = r.runner.started();
    assert_eq!(started.len(), 1);
    let handed = started[0].recipe.clone().expect("recipe passed through");
    assert_eq!(handed.approved_by.as_deref(), Some("mode:yolo"));
    assert_eq!(benchd::limits::recipe_hash(&handed), benchd::limits::recipe_hash(&recipe()));
    r.ok("bench.stop", json!({"run_id": id})).await;

    // Someone edits the stored recipe behind benchd's back (the runner's store, not through recipe_save).
    let mut tampered = r.runner.recipe("corecycler-screen-1iter").unwrap().unwrap();
    tampered.launch.args.push("-Payload".into());
    r.runner.save_recipe(&tampered).unwrap();
    let e = r.err("bench.run", json!({"test": "corecycler-screen-1iter"})).await;
    assert_eq!(e["code"], err::LIMIT_REFUSED);
    assert_eq!(e["data"]["limit"], "recipe.hash_mismatch");
    assert_eq!(r.runner.started().len(), 1, "the tampered recipe never reached the runner");
    assert!(r.d.gate.active().is_none(), "a refused run does not hold the slot");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recipe_cannot_be_rewritten_while_it_runs() {
    let mut r = rig().await;
    r.ok("bench.recipe_save", json!({"recipe": recipe(), "approved_by": "user"})).await;
    r.ok("bench.run", json!({"test": "corecycler-screen-1iter"})).await;
    let mut edited = recipe();
    edited.timeout_min = 41;
    assert_eq!(r.err("bench.recipe_save", json!({"recipe": edited, "approved_by": "user"})).await["code"], err::BUSY);
}

#[tokio::test(flavor = "multi_thread")]
async fn ledger_query_and_append() {
    let mut r = rig().await;
    let rows: Vec<LedgerRow> = serde_json::from_value(r.ok("ledger.query", json!({})).await["rows"].clone()).unwrap();
    assert_eq!(rows.len(), 3);
    let runs: Vec<LedgerRow> = serde_json::from_value(r.ok("ledger.query", json!({"kind": "run", "limit": 1})).await["rows"].clone()).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(r.err("ledger.query", json!({"kind": "bogus"})).await["code"], -32602);

    let row = LedgerRow { id: "t-1".into(), kind: "run".into(), ts: "2026-12-01T10:00:00+07:00".into(), profile: Some("C9".into()), data: json!({"bench": "Catch test", "result": "pass"}) };
    assert_eq!(r.ok("ledger.append", json!({"row": row})).await["id"], "t-1");
    let mut generated = row.clone();
    generated.id = String::new();
    let id = r.ok("ledger.append", json!({"row": generated})).await["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("run-"), "{id}");
    // append-only: the same id again is refused
    assert_eq!(r.err("ledger.append", json!({"row": row})).await["code"], -32602);
    let mut bad = row.clone();
    bad.kind = "other".into();
    bad.id = "t-2".into();
    assert_eq!(r.err("ledger.append", json!({"row": bad})).await["code"], -32602);
    let mut bad = row;
    bad.ts = "today".into();
    bad.id = "t-3".into();
    assert_eq!(r.err("ledger.append", json!({"row": bad})).await["code"], -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn envelope_edge_cases() {
    let r = rig().await;
    let send = |line: &str| {
        let (d, s) = (r.d.clone(), r.s.clone());
        let line = line.to_string();
        async move { handle_line(&d, &s, line.as_bytes()).await }
    };
    // parse error: id null
    let v: Value = serde_json::from_str(&send("{not json").await.unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32700);
    assert_eq!(v["id"], Value::Null);
    assert_eq!(v["error"]["data"]["v"], 1);
    // batch arrays are not supported
    let v: Value = serde_json::from_str(&send(r#"[{"jsonrpc":"2.0","id":1,"method":"system.info"}]"#).await.unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32600);
    // wrong version / missing method
    let v: Value = serde_json::from_str(&send(r#"{"jsonrpc":"1.0","id":5,"method":"system.info"}"#).await.unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32600);
    assert_eq!(v["id"], 5);
    let v: Value = serde_json::from_str(&send(r#"{"jsonrpc":"2.0","id":6}"#).await.unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32600);
    // string ids are echoed as strings
    let v: Value = serde_json::from_str(&send(r#"{"jsonrpc":"2.0","id":"abc","method":"sensors.stats"}"#).await.unwrap()).unwrap();
    assert_eq!(v["id"], "abc");
    assert!(v["result"].is_object());
    // a request without id is a notification: executed, never answered
    assert!(send(r#"{"jsonrpc":"2.0","method":"sensors.reset_stats"}"#).await.is_none());
    // invalid UTF-8
    assert!(handle_line(&r.d, &r.s, &[0xff, 0xfe, b'{']).await.unwrap().contains("-32700"));
    // bad params shape
    let v: Value = serde_json::from_str(&send(r#"{"jsonrpc":"2.0","id":7,"method":"bench.stop","params":[1,2]}"#).await.unwrap()).unwrap();
    assert_eq!(v["error"]["code"], -32602);
}
