//! Supervision of the bridge process, against `cb-fake-bridge` (a tiny binary that speaks the bridge protocol).

use benchd::backends::*;
use benchd::bridge::{BridgeClient, BridgeConfig};
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

fn fake() -> &'static str {
    env!("CARGO_BIN_EXE_cb-fake-bridge")
}

fn client(args: &[&str]) -> BridgeClient {
    let mut cfg = BridgeConfig::new(fake());
    cfg.args = args.iter().map(|s| s.to_string()).collect();
    cfg.request_timeout = Duration::from_millis(1500);
    cfg.startup_timeout = Duration::from_millis(3000);
    BridgeClient::new(cfg)
}

fn lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).map(|t| t.lines().map(|l| l.to_string()).collect()).unwrap_or_default()
}

fn count_cmd(log: &Path, cmd: &str) -> usize {
    lines(log).iter().filter(|l| l.contains(&format!("\"cmd\":\"{cmd}\""))).count()
}

#[tokio::test]
async fn a_healthy_bridge_answers_every_read_command() {
    let c = client(&[]);
    assert_eq!(c.status(), BridgeStatus::Down, "not started yet");
    let hello = c.call(BridgeCmd::Hello, json!({})).await.unwrap();
    assert_eq!(hello["cores"], 16);
    assert_eq!(c.status(), BridgeStatus::Up);
    let probe = c.call(BridgeCmd::Probe, json!({})).await.unwrap();
    assert_eq!(probe["shaper_read"], false);
    let sensors = c.call(BridgeCmd::Sensors, json!({})).await.unwrap();
    assert!(sensors["readings"].as_array().unwrap().len() > 10);
    assert_eq!(c.call(BridgeCmd::CoRead, json!({})).await.unwrap()["co"].as_array().unwrap().len(), 16);
    assert_eq!(c.call(BridgeCmd::PboRead, json!({})).await.unwrap()["ppt_w"], 225.0);
    c.shutdown().await;
    assert_eq!(c.status(), BridgeStatus::Down);
    assert!(c.stderr_tail().iter().any(|l| l.contains("cb-fake-bridge: started")));
}

#[tokio::test]
async fn the_status_command_is_on_the_allowlist_and_answers_in_the_contract_shape() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("wire.log");
    let c = client(&["--log", log.to_str().unwrap()]);
    let v = c.call(BridgeCmd::Status, json!({})).await.unwrap();
    let r: cb_types::BridgeStatusReport = serde_json::from_value(v).unwrap();
    assert_eq!((r.pawnio.as_str(), r.hwinfo.state.as_str()), ("ok", "ok"));
    assert_eq!(count_cmd(&log, "status"), 1);
    // it is a read: asking again does not start another process
    c.call(BridgeCmd::Status, json!({})).await.unwrap();
    assert_eq!(count_cmd(&log, "hello"), 1);
    // and nothing that acts on HWiNFO exists on the wire
    for bad in ["hwinfo_restart", "restart_hwinfo", "status_fix", "kill"] {
        assert!(matches!(c.call_raw(bad, json!({})).await.unwrap_err(), BridgeError::NotAllowed(_)), "{bad}");
    }
    c.shutdown().await;
}

#[tokio::test]
async fn health_counts_restarts_and_remembers_giving_up() {
    // a bridge that never started has nothing to report but "down"
    let c = client(&[]);
    let h = c.health();
    assert_eq!((h.status, h.gave_up, h.restarts, h.ever_started, h.restarted_ago.is_none()), (BridgeStatus::Down, false, 0, false, true));
    c.call(BridgeCmd::Hello, json!({})).await.unwrap();
    let h = c.health();
    assert_eq!((h.status, h.gave_up, h.restarts, h.ever_started), (BridgeStatus::Up, false, 0, true));
    assert!(h.restarted_ago.is_none() && h.restarted_at.is_none(), "the first start is not a restart");
    c.shutdown().await;

    // one crash, one restart: counted, dated, and the bridge is up again
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("crashed");
    let c = client(&["--crash-after", "2", "--crash-marker", marker.to_str().unwrap()]);
    c.call(BridgeCmd::Sensors, json!({})).await.unwrap();
    c.call(BridgeCmd::CoRead, json!({})).await.unwrap();
    let h = c.health();
    assert_eq!((h.status, h.gave_up, h.restarts), (BridgeStatus::Up, false, 1));
    assert!(h.restarted_ago.unwrap() < Duration::from_secs(30));
    assert!(h.restarted_at.as_deref().is_some_and(|t| chrono::DateTime::parse_from_rfc3339(t).is_ok()));
    assert!(h.last_failure.is_some(), "why the first process died is kept");
    c.shutdown().await;

    // a second death: gave up, with the reason
    let c = client(&["--crash-after", "1"]);
    assert_eq!(c.call(BridgeCmd::Sensors, json!({})).await.unwrap_err(), BridgeError::Down);
    let h = c.health();
    assert_eq!((h.status, h.gave_up), (BridgeStatus::Down, true));
    assert!(h.last_failure.is_some());
    assert_eq!(h.restarts, 1, "the process that came back after the first death was counted");
}

#[tokio::test]
async fn nothing_off_the_allowlist_ever_reaches_the_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("wire.log");
    let c = client(&["--log", log.to_str().unwrap()]);
    c.call(BridgeCmd::Sensors, json!({})).await.unwrap();
    for bad in ["set_co", "co_write", "pbo_write", "shaper_write", "smu_send", "write", "exec", "", "SENSORS", "sensors\n{\"cmd\":\"set_co\"}", "quit"] {
        let e = c.call_raw(bad, json!({})).await.unwrap_err();
        assert!(matches!(e, BridgeError::NotAllowed(_)), "{bad:?} -> {e:?}");
    }
    c.shutdown().await;
    let wire = lines(&log);
    assert!(!wire.is_empty());
    for l in &wire {
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        let cmd = v["cmd"].as_str().unwrap();
        assert!(["hello", "sensors", "status", "quit"].contains(&cmd), "unexpected command on the wire: {l}");
    }
    assert!(!wire.iter().any(|l| l.contains("set_co") || l.contains("co_write") || l.contains("write")), "no write command was sent");
}

#[tokio::test]
async fn a_refusal_or_unknown_cmd_answer_is_not_a_death() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("wire.log");
    let c = client(&["--log", log.to_str().unwrap()]);
    let e = c.call(BridgeCmd::ShaperRead, json!({})).await.unwrap_err();
    match e {
        BridgeError::Command { status, .. } => assert_eq!(status.as_deref(), Some("UNKNOWN_CMD")),
        other => panic!("{other:?}"),
    }
    assert_eq!(c.status(), BridgeStatus::Up);
    c.call(BridgeCmd::CoRead, json!({})).await.unwrap();
    assert_eq!(count_cmd(&log, "hello"), 1, "the bridge was not restarted");
    c.shutdown().await;
}

#[tokio::test]
async fn it_restarts_once_and_retries_transparently() {
    let dir = tempfile::tempdir().unwrap();
    let (log, marker) = (dir.path().join("wire.log"), dir.path().join("crashed"));
    // The first process answers hello + 1 request, then dies on the next one. Its replacement behaves.
    let c = client(&["--log", log.to_str().unwrap(), "--crash-after", "2", "--crash-marker", marker.to_str().unwrap()]);
    let mut notices = c.take_notices().unwrap();
    c.call(BridgeCmd::Sensors, json!({})).await.unwrap();
    // This request hits the crash. The caller sees a normal answer.
    let v = c.call(BridgeCmd::CoRead, json!({})).await.unwrap();
    assert_eq!(v["co"].as_array().unwrap().len(), 16);
    assert!(marker.exists(), "the first process did crash");
    assert_eq!(count_cmd(&log, "hello"), 2, "two processes were started");
    assert_eq!(c.status(), BridgeStatus::Up);
    assert_eq!(notices.try_recv().unwrap(), BridgeNotice::Restarted);
    // and it keeps working
    c.call(BridgeCmd::PboRead, json!({})).await.unwrap();
    c.shutdown().await;
}

#[tokio::test]
async fn a_second_death_means_down() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("wire.log");
    // Every process answers hello and dies on its first real request.
    let c = client(&["--log", log.to_str().unwrap(), "--crash-after", "1"]);
    let mut notices = c.take_notices().unwrap();
    let e = c.call(BridgeCmd::Sensors, json!({})).await.unwrap_err();
    assert_eq!(e, BridgeError::Down);
    assert_eq!(c.status(), BridgeStatus::Down);
    assert_eq!(count_cmd(&log, "hello"), 2, "one start and exactly one restart");
    // a Restarted notice came first (the second process did come up), then Down
    assert_eq!(notices.try_recv().unwrap(), BridgeNotice::Restarted);
    assert!(matches!(notices.try_recv().unwrap(), BridgeNotice::Down(_)));
    // Down is sticky and cheap: no more spawning
    let t = Instant::now();
    assert_eq!(c.call(BridgeCmd::CoRead, json!({})).await.unwrap_err(), BridgeError::Down);
    assert!(t.elapsed() < Duration::from_millis(200));
    assert_eq!(count_cmd(&log, "hello"), 2);
    // and every error maps to the contract's -32005
    assert_eq!(benchd::rpc::RpcFail::from(BridgeError::Down).code, cb_types::err::BRIDGE_DOWN);
}

#[tokio::test]
async fn a_hung_bridge_is_killed_and_the_call_times_out() {
    let mut cfg = BridgeConfig::new(fake());
    cfg.args = vec!["--hang-after".into(), "1".into()]; // answers hello, then goes silent
    cfg.request_timeout = Duration::from_millis(300);
    cfg.startup_timeout = Duration::from_millis(2000);
    let c = BridgeClient::new(cfg);
    let t = Instant::now();
    let e = c.call(BridgeCmd::Sensors, json!({})).await.unwrap_err();
    assert!(matches!(e, BridgeError::Timeout | BridgeError::Down), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    assert_eq!(c.status(), BridgeStatus::Down);
    assert_eq!(benchd::rpc::RpcFail::from(e).code, cb_types::err::BRIDGE_DOWN);
}

#[tokio::test]
async fn a_bridge_that_cannot_start_is_down_not_a_crash() {
    let mut cfg = BridgeConfig::new("Z:\\definitely\\not\\here\\cb-bridge.exe");
    cfg.request_timeout = Duration::from_millis(500);
    let c = BridgeClient::new(cfg);
    let mut notices = c.take_notices().unwrap();
    assert_eq!(c.call(BridgeCmd::Hello, json!({})).await.unwrap_err(), BridgeError::Down);
    assert_eq!(c.status(), BridgeStatus::Down);
    assert!(matches!(notices.try_recv().unwrap(), BridgeNotice::Down(why) if why.contains("could not start")));
}

#[tokio::test]
async fn a_bridge_that_exits_at_start_is_down_after_one_retry() {
    let c = client(&["--exit-at-start"]);
    assert_eq!(c.call(BridgeCmd::Hello, json!({})).await.unwrap_err(), BridgeError::Down);
    assert_eq!(c.status(), BridgeStatus::Down);
}

#[tokio::test]
async fn a_long_healthy_run_earns_the_restart_back() {
    // Each process dies on its 3rd line (hello, one request, then the crash). With a healthy period of 200 ms between
    // crashes, every crash finds a fresh restart budget, so three crashes in a row are all survived.
    let mut cfg = BridgeConfig::new(fake());
    cfg.args = vec!["--crash-after".into(), "2".into()];
    cfg.request_timeout = Duration::from_millis(1500);
    cfg.healthy_reset = Duration::from_millis(200);
    let c = BridgeClient::new(cfg);
    for round in 0..3 {
        c.call(BridgeCmd::Sensors, json!({})).await.unwrap_or_else(|e| panic!("round {round}: {e:?}"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.call(BridgeCmd::Sensors, json!({})).await.unwrap_or_else(|e| panic!("round {round} after crash: {e:?}"));
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(c.status(), BridgeStatus::Up);
    c.shutdown().await;

    // Without the healthy period the same crashes exhaust the budget.
    let mut cfg = BridgeConfig::new(fake());
    cfg.args = vec!["--crash-after".into(), "2".into()];
    cfg.request_timeout = Duration::from_millis(1500);
    cfg.healthy_reset = Duration::from_secs(3600);
    let c = BridgeClient::new(cfg);
    let mut failed = false;
    for _ in 0..6 {
        if c.call(BridgeCmd::Sensors, json!({})).await.is_err() {
            failed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(failed, "with no healthy period the bridge ends up down");
    assert_eq!(c.status(), BridgeStatus::Down);
}
