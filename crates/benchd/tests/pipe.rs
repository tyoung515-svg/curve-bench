//! End to end over a real named pipe: starts `benchd run --console --fake` as a child process on a private pipe name,
//! connects as a client and exercises every contract method. Windows only. Nothing here is elevated, registers a service
//! or touches hardware: the bridge is `cb-fake-bridge` and every other backend is a fixture-backed fake.

#![cfg(windows)]

use benchd::acl;
use cb_types::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct Benchd {
    child: Child,
    pipe: String,
    data: PathBuf,
}

impl Benchd {
    fn spawn(data: &Path, extra: &[&str]) -> Benchd {
        let pipe = format!(r"\\.\pipe\curve-bench-test-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::SeqCst));
        Benchd::spawn_on(&pipe, data, extra)
    }

    fn spawn_on(pipe: &str, data: &Path, extra: &[&str]) -> Benchd {
        Benchd::spawn_with(pipe, data, &["--fake", "--bridge-exe", env!("CARGO_BIN_EXE_cb-fake-bridge")], extra)
    }

    /// `mode`: the backend flags (`--fake` and a bridge, or neither for a real, non-fake run).
    fn spawn_with(pipe: &str, data: &Path, mode: &[&str], extra: &[&str]) -> Benchd {
        let mut child = Command::new(env!("CARGO_BIN_EXE_benchd"))
            // the shipped recipes are installed only for tools the environment names; a test must not depend on this PC's
            .env_remove("CB_CORECYCLER_DIR")
            .env_remove("CB_CINEBENCH_R23_EXE")
            // nor on PawnIO being installed: with the native bridge on, a PC with PawnIO answers "up" even unelevated
            .env("CB_NATIVE_BRIDGE", "0")
            .args(["run", "--console", "--pipe-name", pipe, "--data-dir"])
            .arg(data)
            .args(mode)
            .args(["--poll-ms", "250", "--stats-persist-secs", "1", "--exit-on-stdin-eof"])
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start benchd");
        // Wait for the LISTENING line (or the process dying).
        let out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in StdBufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(l);
            }
        });
        let line = rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| {
            let log = std::fs::read_to_string(data.join("benchd.log")).unwrap_or_default();
            panic!("benchd did not report LISTENING; log:\n{log}");
        });
        assert_eq!(line, format!("LISTENING {pipe}"));
        Benchd { child, pipe: pipe.to_string(), data: data.to_path_buf() }
    }

    /// Close stdin (benchd's clean-shutdown trigger) and wait for the exit.
    fn stop(mut self) -> std::process::ExitStatus {
        drop(self.child.stdin.take());
        let start = std::time::Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "benchd did not exit after stdin closed");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Benchd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Client {
    rd: tokio::io::Lines<BufReader<ReadHalf<NamedPipeClient>>>,
    wr: WriteHalf<NamedPipeClient>,
    next: u64,
    notes: Vec<Value>,
    raw: std::os::windows::io::RawHandle,
}

impl Client {
    async fn connect(pipe: &str) -> Client {
        for _ in 0..100 {
            match ClientOptions::new().open(pipe) {
                Ok(c) => {
                    let raw = c.as_raw_handle();
                    let (r, w) = tokio::io::split(c);
                    return Client { rd: BufReader::new(r).lines(), wr: w, next: 1, notes: vec![], raw };
                }
                Err(e) if e.raw_os_error() == Some(231) => tokio::time::sleep(Duration::from_millis(50)).await, // ERROR_PIPE_BUSY
                Err(e) => panic!("cannot open {pipe}: {e}"),
            }
        }
        panic!("pipe stayed busy");
    }

    async fn send_raw(&mut self, line: &str) {
        self.wr.write_all(line.as_bytes()).await.unwrap();
        self.wr.write_all(b"\n").await.unwrap();
        self.wr.flush().await.unwrap();
    }

    /// Read until a line with an `id` arrives (notifications are kept in `notes`).
    async fn read_response(&mut self) -> Value {
        loop {
            let l = tokio::time::timeout(Duration::from_secs(20), self.rd.next_line()).await.expect("timed out waiting for benchd").unwrap().expect("pipe closed");
            let v: Value = serde_json::from_str(&l).unwrap_or_else(|e| panic!("not JSON ({e}): {l}"));
            if v.get("id").is_some() {
                return v;
            }
            self.notes.push(v);
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send_raw(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()).await;
        let v = self.read_response().await;
        assert_eq!(v["id"], id);
        v
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("error").is_none(), "{method} failed: {v}");
        assert_eq!(v["result"]["v"], 1, "{method} result must carry v:1");
        v["result"].clone()
    }

    async fn err(&mut self, method: &str, params: Value) -> Value {
        let v = self.call(method, params).await;
        assert!(v.get("result").is_none(), "{method} should have failed: {}", v.to_string().chars().take(300).collect::<String>());
        assert_eq!(v["error"]["data"]["v"], 1);
        v["error"].clone()
    }

    /// Wait for a notification of `method` (already buffered, or arriving within `wait`).
    async fn note(&mut self, method: &str, wait: Duration) -> Option<Value> {
        if let Some(i) = self.notes.iter().position(|n| n["method"] == method) {
            return Some(self.notes.remove(i)["params"].clone());
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let l = match tokio::time::timeout_at(deadline, self.rd.next_line()).await {
                Ok(Ok(Some(l))) => l,
                _ => return None,
            };
            let v: Value = serde_json::from_str(&l).unwrap();
            if v.get("id").is_none() && v["method"] == method {
                return Some(v["params"].clone());
            }
            if v.get("id").is_none() {
                self.notes.push(v);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_method_over_a_real_pipe() {
    let data = tempfile::tempdir().unwrap();
    let b = Benchd::spawn(data.path(), &["--fake-events-ms", "300", "--fake-run-secs", "60", "--status-ms", "200"]);
    let mut c = Client::connect(&b.pipe).await;

    // --- system.info (probed through the bridge process)
    let info: SystemInfo = serde_json::from_value(c.ok("system.info", json!({})).await).unwrap();
    assert_eq!(info.v, 1);
    assert_eq!(info.bridge, "up");
    assert_eq!(info.os, "windows");
    assert!(info.caps.co_read && info.caps.pbo_read && !info.caps.shaper_read);
    assert!(!info.caps.co_write && !info.caps.pbo_write && !info.caps.shaper_write && !info.caps.fans_write);
    assert!(info.caps.dimm_temps && info.caps.fans_read && info.caps.sensors);
    assert_eq!(info.smu_version.as_deref(), Some("98.82.0"));

    // --- sensors
    let snap: Snapshot = serde_json::from_value(c.ok("sensors.snapshot", json!({})).await).unwrap();
    assert!(snap.readings.len() > 40);
    let before: StatsResult = serde_json::from_value(c.ok("sensors.stats", json!({})).await).unwrap();
    assert!(before.stats["cpu.tctl"].n >= 1);
    assert_eq!(c.err("sensors.subscribe", json!({"interval_ms": 249})).await["data"]["limit"], "sensors.min_interval_ms");
    assert_eq!(c.ok("sensors.subscribe", json!({"interval_ms": 250})).await["ok"], true);
    let mut updates = vec![];
    for _ in 0..3 {
        updates.push(c.note("sensors.update", Duration::from_secs(3)).await.expect("a sensors.update within 3 s"));
    }
    for u in updates {
        let s: Snapshot = serde_json::from_value(u).unwrap();
        assert!(!s.readings.is_empty());
    }
    let since = c.ok("sensors.reset_stats", json!({})).await["since"].clone();
    let after: StatsResult = serde_json::from_value(c.ok("sensors.stats", json!({})).await).unwrap();
    assert_eq!(after.since, since.as_str().unwrap());

    // --- tune
    let live: LiveTune = serde_json::from_value(c.ok("tune.live", json!({})).await).unwrap();
    assert_eq!(live.co.unwrap().len(), 16);
    assert!(live.shaper.is_none() && live.shaper_reason.unwrap().contains("UNKNOWN_CMD"));
    let bios: BiosTune = serde_json::from_value(c.ok("tune.bios", json!({})).await).unwrap();
    assert_eq!(bios.layout, "asus-ocmr/1804");
    for m in ["tune.set_co", "tune.set_pbo", "tune.set_shaper", "fans.set", "fans.curve"] {
        assert_eq!(c.err(m, json!({})).await["code"], err::NOT_IN_V1, "{m}");
    }
    assert_eq!(c.err("smu.send", json!({})).await["code"], err::LIMIT_REFUSED);
    assert_eq!(c.err("nvram.write", json!({})).await["code"], err::LIMIT_REFUSED);
    assert_eq!(c.err("nothing.here", json!({})).await["code"], -32601);

    // --- gpu.memory: benchd --fake answers from the made-up demo processes (the real counters stay off in fake mode)
    let gm: GpuMemory = serde_json::from_value(c.ok("gpu.memory", json!({})).await).unwrap();
    assert_eq!(gm.adapters.iter().filter_map(|a| a.gpu).collect::<Vec<_>>(), vec![0, 1], "both adapters match gpu.0 and gpu.1 of the fake sensors");
    assert!(gm.adapters[0].processes.iter().all(|p| p.name.as_deref().is_some()));

    // --- status lamps (through the real bridge process: the `status` command goes over its stdin like every other read)
    let st: StatusResult = serde_json::from_value(c.ok("status.get", json!({})).await).unwrap();
    let state_of = |id: &str| st.components.iter().find(|x| x.id == id).unwrap_or_else(|| panic!("no {id}")).state;
    assert_eq!(st.components.len(), 6);
    assert_eq!((state_of("bridge"), state_of("driver"), state_of("hwinfo"), state_of("events")), (ComponentState::Ok, ComponentState::Ok, ComponentState::Ok, ComponentState::Ok));
    assert_eq!(state_of("smu"), ComponentState::Ok, "Curve Shaper is unsupported on SMU 98.82.0 but the BIOS read supplies it");
    assert_eq!(c.ok("status.subscribe", json!({})).await["ok"], true);
    assert_eq!(c.err("hwinfo.restart", json!({})).await["code"], -32601, "nothing acts on HWiNFO");

    // --- events
    let evs: Vec<Event> = serde_json::from_value(c.ok("events.list", json!({})).await["events"].clone()).unwrap();
    assert_eq!(evs.len(), 2);
    assert_eq!(c.ok("events.subscribe", json!({})).await["ok"], true);
    let pushed: Event = serde_json::from_value(c.note("events.new", Duration::from_secs(5)).await.expect("an events.new within 5 s")).unwrap();
    assert!(pushed.id.contains("-live"));

    // --- bench
    let tests = c.ok("bench.tests", json!({})).await;
    let builtin: Vec<TestDef> = serde_json::from_value(tests["builtin"].clone()).unwrap();
    let _recipes: Vec<Recipe> = serde_json::from_value(tests["recipes"].clone()).unwrap();
    assert!(builtin.iter().any(|t| t.id == "catch"));
    let run_id = c.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1}, "profile": "C9"})).await["run_id"].as_str().unwrap().to_string();
    let p: RunProgress = serde_json::from_value(c.note("bench.progress", Duration::from_secs(3)).await.expect("bench.progress")).unwrap();
    assert_eq!(p.run_id, run_id);
    assert_eq!(p.state, RunState::Running);
    assert_eq!(c.err("bench.run", json!({"test": "catch"})).await["code"], err::BUSY);
    assert_eq!(c.err("bench.stop", json!({"run_id": "unknown"})).await["code"], err::NOT_FOUND);
    assert_eq!(c.ok("bench.stop", json!({"run_id": run_id})).await["ok"], true);
    let p: RunProgress = serde_json::from_value(c.note("bench.progress", Duration::from_secs(3)).await.unwrap()).unwrap();
    assert_eq!(p.state, RunState::Stopped);
    let recipe: Recipe = serde_json::from_str(include_str!("../../../fixtures/json/recipe_corecycler.json")).unwrap();
    assert_eq!(c.err("bench.run", json!({"test": recipe.id})).await["data"]["limit"], "recipe.not_approved");
    assert_eq!(c.err("bench.recipe_save", json!({"recipe": recipe})).await["data"]["limit"], "recipe.approval");
    assert_eq!(c.ok("bench.recipe_save", json!({"recipe": recipe, "approved_by": "user"})).await["ok"], true);
    let rid = c.ok("bench.run", json!({"test": recipe.id})).await["run_id"].as_str().unwrap().to_string();
    c.ok("bench.stop", json!({"run_id": rid})).await;

    // --- ledger
    let rows: Vec<LedgerRow> = serde_json::from_value(c.ok("ledger.query", json!({"kind": "run"})).await["rows"].clone()).unwrap();
    assert!(rows.iter().any(|r| r.id == format!("run-{run_id}") && r.profile.as_deref() == Some("C9")), "the stopped run is in the ledger");
    let row = LedgerRow { id: "pipe-test-1".into(), kind: "profile".into(), ts: "2026-12-01T09:00:00+07:00".into(), profile: Some("C9".into()), data: json!({"note": "x"}) };
    assert_eq!(c.ok("ledger.append", json!({"row": row})).await["id"], "pipe-test-1");

    // --- framing: a garbage line gets an error and the connection carries on
    c.send_raw("{ this is not json").await;
    let v = c.read_response().await;
    assert_eq!(v["error"]["code"], -32700);
    assert!(c.ok("sensors.stats", json!({})).await.get("since").is_some());

    // --- clean shutdown
    drop(c);
    let st = b.stop();
    assert!(st.success(), "{st:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pipe_acl_allows_only_system_admins_and_the_owner() {
    let data = tempfile::tempdir().unwrap();
    let b = Benchd::spawn(data.path(), &[]);
    let c = Client::connect(&b.pipe).await;
    let me = acl::current_user_sid().unwrap();
    // the live pipe object, as the kernel sees it
    // SAFETY: `c` keeps the pipe handle open for the whole test.
    let sddl = unsafe { acl::dacl_sddl_of_handle(c.raw as _) }.unwrap();
    println!("pipe DACL: {sddl}");
    assert!(sddl.starts_with("D:P"), "protected DACL: {sddl}");
    assert!(sddl.contains(";;;SY)"), "SYSTEM: {sddl}");
    assert!(sddl.contains(";;;BA)"), "Administrators: {sddl}");
    assert!(sddl.contains(&format!(";;;{me})")), "owner {me}: {sddl}");
    for forbidden in [";;;WD)", ";;;BU)", ";;;AU)", ";;;IU)", ";;;AN)", ";;;NU)", ";;;LG)"] {
        assert!(!sddl.contains(forbidden), "{forbidden} must not be on the pipe: {sddl}");
    }
    assert_eq!(sddl.matches("(A;").count() + sddl.matches("(D;").count(), 3, "exactly three entries: {sddl}");
    assert!(!sddl.contains("(D;"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_benchd_cannot_take_over_a_pipe_name() {
    let data = tempfile::tempdir().unwrap();
    let b = Benchd::spawn(data.path(), &[]);
    let data2 = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_benchd"))
        .args(["run", "--console", "--fake", "--pipe-name", &b.pipe, "--data-dir"])
        .arg(data2.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "the second instance must refuse to start");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot create the pipe"), "{err}");
    // and the first one still works
    let mut c = Client::connect(&b.pipe).await;
    c.ok("sensors.stats", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_request_line_closes_the_connection_and_benchd_survives() {
    let data = tempfile::tempdir().unwrap();
    let b = Benchd::spawn(data.path(), &[]);
    let mut c = Client::connect(&b.pipe).await;
    let big = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"x\",\"params\":\"{}\"}}", "a".repeat(1024 * 1024 + 10));
    // The server answers and hangs up while we are still writing; a broken pipe on our side is part of the pass.
    let _ = c.wr.write_all(big.as_bytes()).await;
    let _ = c.wr.write_all(b"\n").await;
    let _ = c.wr.flush().await;
    let first = tokio::time::timeout(Duration::from_secs(10), c.rd.next_line()).await;
    if let Ok(Ok(Some(l))) = first {
        let v: Value = serde_json::from_str(&l).unwrap();
        assert_eq!(v["error"]["code"], -32600);
    }
    let mut c2 = Client::connect(&b.pipe).await;
    c2.ok("sensors.stats", json!({})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stats_survive_an_app_restart_and_a_benchd_restart() {
    let data = tempfile::tempdir().unwrap();
    // run 1: let some samples accumulate, then a clean shutdown writes stats.json
    let b = Benchd::spawn(data.path(), &[]);
    let mut c = Client::connect(&b.pipe).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let first: StatsResult = serde_json::from_value(c.ok("sensors.stats", json!({})).await).unwrap();
    let n1 = first.stats["cpu.tctl"].n;
    assert!(n1 >= 3, "benchd polls with no client subscribed (n={n1})");
    // "app restart": drop the connection, reconnect, the numbers are still there and still growing
    drop(c);
    let mut c = Client::connect(&b.pipe).await;
    let again: StatsResult = serde_json::from_value(c.ok("sensors.stats", json!({})).await).unwrap();
    assert_eq!(again.since, first.since);
    assert!(again.stats["cpu.tctl"].n >= n1);
    drop(c);
    let data_dir = b.data.clone();
    assert!(b.stop().success());
    let file = data_dir.join("stats.json");
    assert!(file.exists(), "stats.json written at shutdown");
    let on_disk: StatsResult = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(on_disk.since, first.since);
    assert!(on_disk.stats["cpu.tctl"].n >= n1);

    // run 2: a brand new benchd on the same data folder picks the stats up where they were left
    let b2 = Benchd::spawn(&data_dir, &[]);
    let mut c = Client::connect(&b2.pipe).await;
    let resumed: StatsResult = serde_json::from_value(c.ok("sensors.stats", json!({})).await).unwrap();
    assert_eq!(resumed.since, first.since, "same measurement window");
    assert!(resumed.stats["cpu.tctl"].n >= on_disk.stats["cpu.tctl"].n);
    drop(c);
    assert!(b2.stop().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn periodic_persistence_writes_stats_while_running() {
    let data = tempfile::tempdir().unwrap();
    let b = Benchd::spawn(data.path(), &[]); // --stats-persist-secs 1 is in the default test args
    let file = b.data.join("stats.json");
    let start = std::time::Instant::now();
    while !file.exists() {
        assert!(start.elapsed() < Duration::from_secs(10), "stats.json never appeared");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _: StatsResult = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crashing_bridge_is_restarted_and_a_dead_one_reports_down_over_the_pipe() {
    let data = tempfile::tempdir().unwrap();
    // every bridge process answers hello and the probe/first sensor reads, then dies: benchd restarts it once, then calls it down.
    let b = Benchd::spawn(data.path(), &["--bridge-arg", "--crash-after", "--bridge-arg", "6", "--bridge-timeout-ms", "1500"]);
    let mut c = Client::connect(&b.pipe).await;
    c.ok("events.subscribe", json!({})).await;
    c.ok("status.subscribe", json!({})).await;
    // keep asking until the bridge has died twice
    let mut down_seen = false;
    for _ in 0..60 {
        let v = c.call("tune.live", json!({})).await;
        if v["error"]["code"] == err::BRIDGE_DOWN {
            down_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(down_seen, "the bridge never went down");
    let info: SystemInfo = serde_json::from_value(c.ok("system.info", json!({})).await).unwrap();
    assert_eq!(info.bridge, "down");
    // the bridge lamp: a fault, with the supervisor's reason, and what needs the bridge is unknown rather than red
    let st: StatusResult = serde_json::from_value(c.ok("status.get", json!({"refresh": true})).await).unwrap();
    let get = |id: &str| st.components.iter().find(|x| x.id == id).unwrap().clone();
    assert_eq!(get("bridge").state, ComponentState::Fail);
    assert!(get("bridge").detail.contains("failed again after its one restart") && get("bridge").detail.contains("until benchd restarts"), "{}", get("bridge").detail);
    assert_eq!((get("driver").state, get("hwinfo").state, get("smu").state), (ComponentState::Off, ComponentState::Off, ComponentState::Off));
    // and the subscriber was told, without asking
    let mut told = false;
    for _ in 0..20 {
        if let Some(u) = c.note("status.update", Duration::from_millis(500)).await {
            let r: StatusResult = serde_json::from_value(u).unwrap();
            if r.components.iter().any(|x| x.id == "bridge" && x.state == ComponentState::Fail) {
                told = true;
                break;
            }
        }
    }
    assert!(told, "no status.update with the bridge down");
    // a bridge_down event reached the subscriber and the event list
    let mut got_event = false;
    for _ in 0..20 {
        if let Some(e) = c.note("events.new", Duration::from_millis(500)).await {
            let e: Event = serde_json::from_value(e).unwrap();
            if e.kind == EventKind::BridgeDown && e.level == Level::Fail {
                got_event = true;
                break;
            }
        }
    }
    assert!(got_event, "no bridge_down event");
    let evs: Vec<Event> = serde_json::from_value(c.ok("events.list", json!({})).await["events"].clone()).unwrap();
    assert!(evs.iter().any(|e| e.kind == EventKind::BridgeDown && e.level == Level::Fail));
    // methods that need hardware say so with -32005; ones that do not keep working
    tokio::time::sleep(Duration::from_millis(500)).await; // a snapshot under 400 ms old may still be served from the cache
    assert_eq!(c.err("sensors.snapshot", json!({})).await["code"], err::BRIDGE_DOWN);
    c.ok("tune.bios", json!({})).await;
    c.ok("ledger.query", json!({})).await;
}

#[test]
fn the_cli_refuses_to_run_without_console_and_knows_its_commands() {
    let exe = env!("CARGO_BIN_EXE_benchd");
    let out = Command::new(exe).args(["run"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--console"));
    let out = Command::new(exe).args(["run", "--console", "--bogus"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown option"));
    let out = Command::new(exe).arg("version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with(concat!("benchd ", env!("CARGO_PKG_VERSION"))));
    // `service` started from a console must fail cleanly (it is the SCM's entry point), not register anything
    let out = Command::new(exe).arg("service").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Service Control Manager"));
}

#[test]
fn install_and_uninstall_dry_runs_change_nothing() {
    let exe = env!("CARGO_BIN_EXE_benchd");
    let out = Command::new(exe).args(["install", "--dry-run", "--owner-sid", "S-1-5-21-1-2-3-1001"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{} {}", text, String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("CurveBench") && text.contains("LocalSystem") && text.contains("S-1-5-21-1-2-3-1001") && text.contains("dry run: nothing was changed"), "{text}");
    // a SYSTEM-like owner is refused, a malformed SID too
    let out = Command::new(exe).args(["install", "--dry-run", "--owner-sid", "S-1-5-18"]).output().unwrap();
    assert!(!out.status.success());
    let out = Command::new(exe).args(["install", "--dry-run", "--owner-sid", "bogus"]).output().unwrap();
    assert!(!out.status.success());
    let out = Command::new(exe).args(["uninstall", "--dry-run"]).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("dry run: nothing was changed"));
    // nothing was written to the real data folder either
    let pd = std::env::var("ProgramData").unwrap_or_default();
    let owner = Path::new(&pd).join("CurveBench").join("owner.sid");
    assert!(!owner.exists() || std::fs::read_to_string(&owner).map(|s| s.trim() != "S-1-5-21-1-2-3-1001").unwrap_or(true), "dry run must not write owner.sid");
    let _ = std::io::stdout().flush();
}

/// Without `--fake` the real crates are wired (cb-bios, the Windows event log, the SQLite ledger). This test starts such a
/// benchd with no bridge and no BIOS dump (`--nvram-file` names a file that does not exist, so no firmware is read even if the
/// test were run elevated) and checks that nothing answers from a fixture. It replaces an early test that asserted every
/// backend said "not linked": that is no longer true for any of them, the bench runner included.
#[tokio::test(flavor = "multi_thread")]
async fn a_default_run_uses_the_real_backends_and_never_fakes() {
    let data = tempfile::tempdir().unwrap();
    let pipe = format!(r"\\.\pipe\curve-bench-test-{}-nofake", std::process::id());
    let no_dump = data.path().join("no-such-dump.bin");
    let layouts = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("layouts");
    let b = Benchd::spawn_with(
        &pipe,
        data.path(),
        &["--bridge-exe", r"Z:\no\such\cb-bridge.exe", "--nvram-file", no_dump.to_str().unwrap(), "--layouts-dir", layouts.to_str().unwrap()],
        &[],
    );
    let mut c = Client::connect(&b.pipe).await;
    let info: SystemInfo = serde_json::from_value(c.ok("system.info", json!({})).await).unwrap();
    assert_eq!(info.bridge, "down");
    assert!(!info.caps.co_read && !info.caps.pbo_read && !info.caps.shaper_read && !info.caps.sensors);
    assert!(!info.caps.nvram_read, "no dump and no firmware read: NVRAM was not read, so the cap is false");

    // BIOS: the dump does not exist (or this board has no layout): an error that says so, never the fixture's tune
    let e = c.err("tune.bios", json!({})).await;
    assert_eq!(e["code"], err::UNSUPPORTED);
    let m = e["message"].as_str().unwrap();
    assert!(m.contains("not mapped") || m.contains("cannot read"), "{m}");
    assert!(!m.contains("not linked"), "{m}");

    // Ledger: the real one, in the data folder. It starts empty (the fixture ledger has three rows: c9-catch-2021, c8-freeze-2001, C9);
    // the only thing in it is what benchd itself stored: the dead bridge's event.
    let rows = c.ok("ledger.query", json!({})).await["rows"].as_array().unwrap().clone();
    assert!(rows.iter().all(|r| r["kind"] == "event" && r["id"].as_str().unwrap().starts_with("ev-bridge-")), "a fresh real ledger holds only benchd's own events: {rows:?}");
    assert!(c.ok("ledger.query", json!({"kind": "profile"})).await["rows"].as_array().unwrap().is_empty());
    assert!(b.data.join("ledger.db").is_file(), "the ledger lives in the data folder");
    let appended = c.ok("ledger.append", json!({"row": {"id": "t-1", "kind": "profile", "ts": "2026-12-01T10:00:00+07:00", "profile": "T", "data": {"status": "ok"}}})).await;
    assert_eq!(appended["id"], "t-1");
    assert_eq!(c.err("ledger.append", json!({"row": {"id": "t-1", "kind": "profile", "ts": "2026-12-01T10:00:00+07:00", "data": {}}})).await["code"], -32602);
    assert_eq!(c.ok("ledger.query", json!({"kind": "profile"})).await["rows"].as_array().unwrap().len(), 1);

    // Events: the real Windows event log (read only, no elevation). Whatever is in it, it is not the fixture.
    let ev = c.ok("events.list", json!({})).await;
    for e in ev["events"].as_array().unwrap() {
        let id = e["id"].as_str().unwrap();
        assert!(id != "ev-20261129-whea-1" && id != "ev-20261130-kp41-2001", "fixture event in a real run: {id}");
    }

    // Bench: the real runner (cb-bench). The fake's list is catch + idle-transition and carries an approved CoreCycler
    // recipe; the real one has the built-ins (and the three overnight soaks) and, with no tool folder configured, no recipe at all.
    let t = c.ok("bench.tests", json!({})).await;
    let ids: Vec<&str> = t["builtin"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["catch", "screen", "idle", "vmap", "probe", "soak_light", "soak_idle", "soak_heavy"]);
    assert!(t["recipes"].as_array().unwrap().iter().all(|r| r["approved_by"].is_null()), "nothing is approved in a fresh data folder: {t}");
    assert!(b.data.join("recipes").is_dir(), "the recipes folder is <data dir>/recipes");

    assert_eq!(c.err("sensors.snapshot", json!({})).await["code"], err::BRIDGE_DOWN);
    assert_eq!(c.err("tune.live", json!({})).await["code"], err::BRIDGE_DOWN);
}

/// The whole real chain on this PC without elevation: the board and BIOS version come from the registry, the layout is found
/// on disk, the settings come from the saved dump (`--nvram-file`, a file, not firmware) and the core count from the bridge's
/// `hello`. Only meaningful on the bench PC (ASUS ROG STRIX X870-F, BIOS 1804, the machine the dump was taken on): skipped elsewhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_default_run_on_the_bench_board_decodes_the_saved_dump() {
    let Some(board) = benchd::sysinfo::board_from_registry() else {
        eprintln!("SKIP: no board facts in the registry");
        return;
    };
    let Some(fixtures) = std::env::var_os("CB_FIXTURES").map(PathBuf::from) else {
        eprintln!("SKIP: CB_FIXTURES is not set");
        return;
    };
    let dump = fixtures.join("nvram").join("VARSTORE_OCMR_SETTINGS_NAME-20261130-222533.bin");
    if board.model != "ROG STRIX X870-F GAMING WIFI" || board.bios_version != "1804" || !dump.is_file() {
        eprintln!("SKIP: this is {} {} BIOS {} (or the dump {} is missing)", board.vendor, board.model, board.bios_version, dump.display());
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let pipe = format!(r"\\.\pipe\curve-bench-test-{}-board", std::process::id());
    // The bridge is the fake bridge executable (real mode, so no fixture backends): it supplies hello (16 cores) and the probe.
    let b = Benchd::spawn_with(&pipe, data.path(), &["--bridge-exe", env!("CARGO_BIN_EXE_cb-fake-bridge"), "--nvram-file", dump.to_str().unwrap()], &[]);
    let mut c = Client::connect(&b.pipe).await;
    let info: SystemInfo = serde_json::from_value(c.ok("system.info", json!({})).await).unwrap();
    assert!(info.caps.nvram_read);
    assert_eq!(info.caps.ifr_layout.as_deref(), Some("asus-ocmr/1804"));
    assert_eq!(info.board.bios_version, "1804");
    let t: BiosTune = serde_json::from_value(c.ok("tune.bios", json!({})).await).unwrap();
    assert_eq!(t.co.as_deref(), Some(&[-26, -26, -26, -26, -25, -25, -25, -25, -21, -22, -22, -21, -24, -24, -21, -21][..]));
    assert_eq!(t.pbo.as_ref().unwrap().ppt_w, Some(225.0));
    let ids = |v: &Value| v["events"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let all = ids(&c.ok("events.list", json!({})).await);
    let cur = ids(&c.ok("events.list", json!({"boot": "current"})).await);
    let prev = ids(&c.ok("events.list", json!({"boot": "previous"})).await);
    eprintln!("events.list over the real Windows log: {} event(s); current boot {}, previous boot {}", all.len(), cur.len(), prev.len());
    assert!(cur.iter().all(|i| all.contains(i)) && prev.iter().all(|i| all.contains(i)));
    assert!(cur.iter().all(|i| !prev.contains(i)), "an event belongs to one boot");
}

/// `--fake-bench` gives a real run the stand-in runner, but its runs must never reach the real, append-only ledger.
#[tokio::test(flavor = "multi_thread")]
async fn the_stand_in_bench_runner_never_writes_to_the_real_ledger() {
    let data = tempfile::tempdir().unwrap();
    let pipe = format!(r"\\.\pipe\curve-bench-test-{}-fakebench", std::process::id());
    let no_dump = data.path().join("no-such-dump.bin");
    let b = Benchd::spawn_with(
        &pipe,
        data.path(),
        &["--bridge-exe", r"Z:\no\such\cb-bridge.exe", "--nvram-file", no_dump.to_str().unwrap(), "--fake-bench"],
        &["--fake-run-secs", "1"],
    );
    let mut c = Client::connect(&b.pipe).await;
    assert!(c.ok("bench.tests", json!({})).await["builtin"].as_array().unwrap().iter().any(|t| t["id"] == "catch"));
    let run = c.ok("bench.run", json!({"test": "catch", "profile": "T"})).await;
    assert!(run["run_id"].as_str().unwrap().starts_with("fake-run-"));
    let done = c.note("bench.progress", Duration::from_secs(10)).await; // the "started" report
    assert!(done.is_some());
    // wait for the run to pass (1 s), then look at the ledger
    let mut passed = false;
    for _ in 0..40 {
        if let Some(p) = c.note("bench.progress", Duration::from_millis(250)).await {
            if p["state"] == "passed" {
                passed = true;
                break;
            }
        }
    }
    assert!(passed, "the stand-in run should pass after about a second");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rows = c.ok("ledger.query", json!({"kind": "run"})).await["rows"].as_array().unwrap().clone();
    assert!(rows.is_empty(), "a pretend run must not become a permanent ledger row: {rows:?}");
}


// ====================================================================================================
// The real bench runner (cb-bench) over the pipe
// ====================================================================================================

/// The real runner with a stand-in load driver and a 10 ms step: a whole `catch` of one core is 38 steps, a few hundred ms, and
/// generates no CPU load at all (`--bench-no-load`). The sensors come from `cb-fake-bridge` through benchd's poller; the event
/// log is the real one (read only). Those flags also keep the run out of the ledger, which is checked here too: the ledger row
/// for a finished run is covered in-process by `tests/bench_wired.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn a_built_in_runs_through_the_real_runner_over_the_pipe() {
    let data = tempfile::tempdir().unwrap();
    let pipe = format!(r"\\.\pipe\curve-bench-test-{}-realbench", std::process::id());
    let no_dump = data.path().join("no-such-dump.bin");
    let b = Benchd::spawn_with(
        &pipe,
        data.path(),
        &["--bridge-exe", env!("CARGO_BIN_EXE_cb-fake-bridge"), "--nvram-file", no_dump.to_str().unwrap()],
        &["--bench-no-load", "--bench-tick-ms", "10"],
    );
    let mut c = Client::connect(&b.pipe).await;
    // wait for the poller's first snapshot (the runner reads sensors from it)
    let mut have = false;
    for _ in 0..100 {
        if c.call("sensors.snapshot", json!({})).await.get("result").is_some() {
            have = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(have, "no sensors from the fake bridge");

    let t = c.ok("bench.tests", json!({})).await;
    let ids: Vec<&str> = t["builtin"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["catch", "screen", "idle", "vmap", "probe", "soak_light", "soak_idle", "soak_heavy"]);
    // bad params are -32602 from the runner's own validation, and the slot stays free
    assert_eq!(c.err("bench.run", json!({"test": "catch", "params": {"rounds": 0}})).await["code"], -32602);
    assert_eq!(c.err("bench.run", json!({"test": "nope"})).await["code"], err::NOT_FOUND);

    let run = c.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}, "profile": "C9"})).await;
    let run_id = run["run_id"].as_str().unwrap().to_string();
    assert!(run_id.starts_with("run-") && !run_id.starts_with("run-fake"), "{run_id}");
    // while it runs, a second one is Busy and names it
    let busy = c.err("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [4]}})).await;
    assert_eq!((busy["code"].as_i64(), busy["data"]["run_id"].as_str()), (Some(err::BUSY), Some(run_id.as_str())));

    let mut states = vec![];
    let mut last = Value::Null;
    for _ in 0..400 {
        if let Some(p) = c.note("bench.progress", Duration::from_millis(100)).await {
            assert_eq!(p["run_id"], run_id.as_str());
            states.push(p["state"].as_str().unwrap().to_string());
            if p["state"] != "running" {
                last = p;
                break;
            }
        }
    }
    assert_eq!(states.first().map(String::as_str), Some("running"), "{states:?}");
    assert_eq!(states.last().map(String::as_str), Some("passed"), "{states:?} {last}");
    assert_eq!(states.iter().filter(|s| *s != "running").count(), 1, "one terminal state");
    assert_eq!(last["test"], "catch");
    assert_eq!(last["pct"], 100.0);
    assert_eq!(last["result"]["outcome"], "finished");
    assert_eq!(last["result"]["sensors"], true);
    assert_eq!(last["result"]["cores"], json!([3]));

    // what the runner left on disk: the crumb log (with the poller's readings for core 3) and a journal that says "passed"
    let logs: Vec<PathBuf> = std::fs::read_dir(b.data.join("runs").join("catch")).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(logs.len(), 1, "{logs:?}");
    let text = std::fs::read_to_string(&logs[0]).unwrap();
    assert!(text.contains("eff=3060"), "{text}");
    assert!(text.lines().last().unwrap().contains("DONE"), "closed with the old tool's DONE line: {text}");
    let journal: Value = serde_json::from_slice(&std::fs::read(b.data.join("runs").join("journal").join(format!("{run_id}.json"))).unwrap()).unwrap();
    assert_eq!(journal["progress"]["state"], "passed");
    assert_eq!(journal["profile"], "C9");

    // stand-in flags: the run is real code but not a real test, so it is not a permanent ledger row
    assert!(c.ok("ledger.query", json!({"kind": "run"})).await["rows"].as_array().unwrap().is_empty());
    // the slot is free again
    let again = c.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [4]}})).await["run_id"].as_str().unwrap().to_string();
    c.ok("bench.stop", json!({"run_id": again})).await;
    assert_eq!(c.err("bench.stop", json!({"run_id": "run-nope"})).await["code"], err::NOT_FOUND);
}

/// A run the machine froze in the middle of: the journal still says `running` and the crumb log has no closing line. At the next
/// benchd start it is closed with the last crumb and written to the ledger, once, before any client connects.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_left_running_by_a_freeze_is_in_the_ledger_after_the_next_start() {
    use cb_bench::journal::{Journal, JournalEntry};
    let data = tempfile::tempdir().unwrap();
    // started two seconds ago: no real Kernel-Power 41 can have been logged since, so the reason is "interrupted"
    let started = (chrono::Local::now() - chrono::Duration::seconds(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    let cfg = cb_bench::BenchConfig::new(data.path().to_path_buf(), cb_bench::Topology::uniform(16, 2));
    let logs = cfg.runs_dir("catch");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("catch-C9-20261130-222501.log");
    std::fs::write(
        &log,
        "22:25:01.000 START profile=C9 cores=8,9 rounds=1 sensors=True\r\n22:25:02.000 round=1 core=8 phase=full sec=1 vid=1.2\r\n22:25:03.000 round=1 core=9 phase=burst sec=5 vid=1.1\r\n",
    )
    .unwrap();
    let progress = RunProgress {
        run_id: "run-crashed-1".into(),
        test: "catch".into(),
        state: RunState::Running,
        pct: 20.0,
        crumb: "round 1 core 9 burst sec 5".into(),
        started: started.clone(),
        ended: None,
        result: None,
    };
    Journal::new(cfg.journal_dir())
        .write(&JournalEntry { progress, profile: Some("C9".into()), params: json!({}), log: Some(log.to_string_lossy().to_string()), tool_pid: None })
        .unwrap();

    let no_dump = data.path().join("no-such-dump.bin");
    let flags = ["--bridge-exe", r"Z:\no\such\cb-bridge.exe", "--nvram-file", no_dump.to_str().unwrap()];
    for (n, label) in ["first", "second"].iter().enumerate() {
        let pipe = format!(r"\\.\pipe\curve-bench-test-{}-recover{n}", std::process::id());
        let b = Benchd::spawn_with(&pipe, data.path(), &flags, &["--bench-no-load"]);
        let mut c = Client::connect(&b.pipe).await;
        let all = c.ok("ledger.query", json!({"kind": "run"})).await["rows"].as_array().unwrap().clone();
        let crashed: Vec<&Value> = all.iter().filter(|r| r["id"] == "run-run-crashed-1").collect();
        assert_eq!(crashed.len(), 1, "{label} start: the crashed run is in the ledger once: {all:?}");
        assert_eq!(all.iter().filter(|r| r["data"]["interrupted"] == true).count(), 1, "only the planted run counts as interrupted: {all:?}");
        // The run this test starts below (a stand-in run: not written to the ledger) is stopped by the clean shutdown, not abandoned
        // mid-run: if it were abandoned, the second start would find it still running and add a second "interrupted" row.
        assert_eq!(all.len(), 1, "{label} start: {all:?}");
        let row = crashed[0];
        assert_eq!(row["id"], "run-run-crashed-1");
        assert_eq!(row["ts"], started.as_str());
        assert_eq!(row["profile"], "C9");
        assert_eq!(row["data"]["result"], "fail");
        assert_eq!(row["data"]["interrupted"], true);
        assert_eq!(row["data"]["reason"], "interrupted");
        assert_eq!(row["data"]["note"], "interrupted at round 1 core 9 burst sec 5");
        assert_eq!(row["data"]["detail"]["last_step"], json!({"round": 1, "core": 9, "phase": "burst", "sec": 5}));
        assert!(row["data"]["ended"].is_null());
        // nothing is running: the recovered run did not take the slot
        let ok = c.ok("bench.run", json!({"test": "catch", "params": {"rounds": 1, "cores": [3]}})).await;
        c.ok("bench.stop", json!({"run_id": ok["run_id"]})).await;
        let status = b.stop();
        assert!(status.success(), "{label}: {status:?}");
    }
    // and the journal now says the run is closed
    let j: Value = serde_json::from_slice(&std::fs::read(data.path().join("runs").join("journal").join("run-crashed-1.json")).unwrap()).unwrap();
    assert_eq!(j["progress"]["state"], "failed");
}

#[test]
fn the_bench_dev_flags_make_no_sense_with_the_fake_backends_and_are_refused() {
    // Private pipe and data folder, and stdin closed (--exit-on-stdin-eof): had a flag been accepted, this would not touch the real ones.
    let data = tempfile::tempdir().unwrap();
    let pipe = format!(r"\.\pipe\curve-bench-test-{}-badflags", std::process::id());
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_benchd"))
            .args(["run", "--console", "--pipe-name", &pipe, "--exit-on-stdin-eof", "--data-dir"])
            .arg(data.path())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    for args in [&["--fake", "--bench-no-load"][..], &["--fake", "--bench-tick-ms", "5"], &["--fake-bench", "--bench-no-load"]] {
        let (ok, stderr) = run(args);
        assert!(!ok, "{args:?} should be refused");
        assert!(stderr.contains("--bench-"), "{args:?}: {stderr}");
    }
    let (ok, stderr) = run(&["--bench-tick-ms", "soon"]);
    assert!(!ok && stderr.contains("whole number"), "{stderr}");
}
