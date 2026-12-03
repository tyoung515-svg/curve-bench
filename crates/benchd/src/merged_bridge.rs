//! The native bridge plus an optional plug-in bridge (the C# cb-bridge with LibreHardwareMonitor / HWiNFO on Windows).
//!
//! The native bridge answers everything; the plug-in only adds sensor readings whose ids the native bridge does not have
//! (board fans and voltages, DIMM and drive temperatures, per-core VID from HWiNFO), and the HWiNFO part of `status`.
//! SMU reads (CO, PBO, probe) always come from the native bridge. If the plug-in is missing, slow or down, the native
//! readings still go out: a plug-in can never take the monitor down.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::backends::{BridgeCmd, BridgeError, BridgeHealth, BridgeNotice, BridgeStatus, HwBridge};

pub struct MergedBridge {
    native: Arc<dyn HwBridge>,
    plugin: Arc<dyn HwBridge>,
    /// The plug-in's last good sensors answer and when it arrived.
    last: Arc<Mutex<Option<(Instant, Value)>>>,
    /// A plug-in sensors call is running (at most one at a time; a slow plug-in is never sent a queue of them).
    busy: Arc<AtomicBool>,
    /// Bumped each time a plug-in sensors call ends, so a poll can wait for the one in flight.
    done_tx: Arc<watch::Sender<u64>>,
    done_rx: watch::Receiver<u64>,
}

/// How long the native answer waits for the plug-in's sensors before going out without fresh ones.
const PLUGIN_WAIT: Duration = Duration::from_millis(1500);
/// A plug-in answer older than this is not merged (the plug-in is slow or down: its ids are left out, not stale).
const PLUGIN_MAX_AGE: Duration = Duration::from_secs(5);

impl MergedBridge {
    pub fn new(native: Arc<dyn HwBridge>, plugin: Arc<dyn HwBridge>) -> Self {
        let (tx, rx) = watch::channel(0u64);
        MergedBridge { native, plugin, last: Arc::new(Mutex::new(None)), busy: Arc::new(AtomicBool::new(false)), done_tx: Arc::new(tx), done_rx: rx }
    }

    /// Start a plug-in sensors call unless one is running. The call runs to its end in its own task and is never
    /// cancelled: dropping a call part way (as a timeout around it would) kills a plug-in that is still starting
    /// (LibreHardwareMonitor takes seconds), and the next poll would start it again, for ever.
    fn start_plugin_sensors(&self, args: Value) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (plugin, last, busy, done) = (self.plugin.clone(), self.last.clone(), self.busy.clone(), self.done_tx.clone());
        tokio::spawn(async move {
            if let Ok(v) = plugin.call(BridgeCmd::Sensors, args).await {
                *last.lock().unwrap() = Some((Instant::now(), v));
            }
            busy.store(false, Ordering::SeqCst);
            done.send_modify(|n| *n += 1);
        });
    }

    fn fresh_plugin_answer(&self) -> Option<Value> {
        self.last.lock().unwrap().as_ref().filter(|(at, _)| at.elapsed() <= PLUGIN_MAX_AGE).map(|(_, v)| v.clone())
    }
}

/// Native readings first; then each plug-in reading whose id is not already there.
pub fn merge_readings(native: Value, plugin: Option<Value>) -> Value {
    let mut out: Vec<Value> = native.get("readings").and_then(Value::as_array).cloned().unwrap_or_default();
    let have: HashSet<String> = out.iter().filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_string)).collect();
    if let Some(p) = plugin.as_ref().and_then(|p| p.get("readings")).and_then(Value::as_array) {
        out.extend(p.iter().filter(|r| r.get("id").and_then(Value::as_str).is_some_and(|id| !have.contains(id))).cloned());
    }
    json!({ "readings": out })
}

#[async_trait]
impl HwBridge for MergedBridge {
    async fn call(&self, cmd: BridgeCmd, args: Value) -> Result<Value, BridgeError> {
        match cmd {
            BridgeCmd::Sensors => {
                let deadline = tokio::time::Instant::now() + PLUGIN_WAIT;
                let mut done = self.done_rx.clone();
                done.borrow_and_update();
                self.start_plugin_sensors(args.clone());
                let native = self.native.call(BridgeCmd::Sensors, args).await?;
                // wait (bounded) for the call in flight, ours or one an earlier poll started; then take the last good
                // answer if it is recent
                if self.busy.load(Ordering::SeqCst) {
                    let _ = tokio::time::timeout_at(deadline, done.changed()).await;
                }
                Ok(merge_readings(native, self.fresh_plugin_answer()))
            }
            BridgeCmd::Status => {
                // pawnio fields from the native bridge, HWiNFO from the plug-in when it answers
                let mut s = self.native.call(BridgeCmd::Status, args.clone()).await?;
                // its own task, so a slow answer is abandoned, never cancelled (see start_plugin_sensors)
                let plugin = self.plugin.clone();
                let call = tokio::spawn(async move { plugin.call(BridgeCmd::Status, args).await });
                if let Ok(Ok(Ok(p))) = tokio::time::timeout(PLUGIN_WAIT, call).await {
                    if let Some(h) = p.get("hwinfo") {
                        s["hwinfo"] = h.clone();
                    }
                }
                Ok(s)
            }
            other => self.native.call(other, args).await,
        }
    }

    fn status(&self) -> BridgeStatus {
        self.native.status()
    }

    fn health(&self) -> BridgeHealth {
        self.native.health()
    }

    async fn shutdown(&self) {
        self.plugin.shutdown().await;
        self.native.shutdown().await;
    }

    fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<BridgeNotice>> {
        self.native.take_notices()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_wins_plugin_fills_gaps() {
        let native = json!({ "readings": [ {"id":"cpu.tctl","value":50.0}, {"id":"gpu.0.temp","value":40.0} ] });
        let plugin = json!({ "readings": [ {"id":"cpu.tctl","value":99.0}, {"id":"fan.cpu.rpm","value":900.0} ] });
        let m = merge_readings(native.clone(), Some(plugin));
        let ids: Vec<(&str, f64)> = m["readings"].as_array().unwrap().iter().map(|r| (r["id"].as_str().unwrap(), r["value"].as_f64().unwrap())).collect();
        assert_eq!(ids, [("cpu.tctl", 50.0), ("gpu.0.temp", 40.0), ("fan.cpu.rpm", 900.0)]);
        assert_eq!(merge_readings(native, None)["readings"].as_array().unwrap().len(), 2, "no plug-in: native only");
    }

    /// A bridge whose every call takes `delay` and counts calls started and calls that ran to their end.
    struct Slow {
        delay: Duration,
        started: std::sync::atomic::AtomicU32,
        finished: Arc<std::sync::atomic::AtomicU32>,
        readings: Value,
    }

    #[async_trait]
    impl HwBridge for Slow {
        async fn call(&self, _cmd: BridgeCmd, _args: Value) -> Result<Value, BridgeError> {
            self.started.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.finished.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "readings": self.readings.clone() }))
        }
        fn status(&self) -> BridgeStatus {
            BridgeStatus::Up
        }
        fn health(&self) -> BridgeHealth {
            BridgeHealth::from_status(BridgeStatus::Up)
        }
        async fn shutdown(&self) {}
        fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<BridgeNotice>> {
            None
        }
    }

    fn slow(ms: u64, readings: Value) -> Arc<Slow> {
        Arc::new(Slow { delay: Duration::from_millis(ms), started: 0.into(), finished: Arc::new(0.into()), readings })
    }

    fn ids(v: &Value) -> Vec<String> {
        v["readings"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_plugin_slower_than_the_wait_is_not_cancelled_and_its_answer_is_merged_on_a_later_poll() {
        let native = slow(10, json!([{ "id": "cpu.tctl", "value": 50.0 }]));
        // starting LibreHardwareMonitor: 4 s, well past PLUGIN_WAIT
        let plugin = slow(4000, json!([{ "id": "fan.cpu.rpm", "value": 900.0 }]));
        let m = MergedBridge::new(native, plugin.clone());

        let first = m.call(BridgeCmd::Sensors, json!({})).await.unwrap();
        assert_eq!(ids(&first), ["cpu.tctl"], "the native answer goes out without waiting for the plug-in");
        tokio::time::sleep(Duration::from_millis(500)).await;
        let second = m.call(BridgeCmd::Sensors, json!({})).await.unwrap();
        assert_eq!(ids(&second), ["cpu.tctl"]);
        assert_eq!(plugin.started.load(Ordering::SeqCst), 1, "a running plug-in call is not sent another one");

        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(plugin.finished.load(Ordering::SeqCst), 1, "the slow call ran to its end (never cancelled)");
        let third = m.call(BridgeCmd::Sensors, json!({})).await.unwrap();
        assert_eq!(ids(&third), ["cpu.tctl", "fan.cpu.rpm"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_quick_plugin_is_merged_in_the_same_poll_and_an_old_answer_is_dropped() {
        let native = slow(10, json!([{ "id": "cpu.tctl", "value": 50.0 }]));
        let plugin = slow(200, json!([{ "id": "fan.cpu.rpm", "value": 900.0 }]));
        let m = MergedBridge::new(native, plugin.clone());
        let got = m.call(BridgeCmd::Sensors, json!({})).await.unwrap();
        assert_eq!(ids(&got), ["cpu.tctl", "fan.cpu.rpm"]);

        // the plug-in then hangs: past PLUGIN_MAX_AGE its ids are left out rather than shown stale
        let hung = MergedBridge::new(slow(10, json!([{ "id": "cpu.tctl", "value": 50.0 }])), slow(60_000, json!([])));
        *hung.last.lock().unwrap() = Some((Instant::now(), json!({ "readings": [{ "id": "fan.cpu.rpm", "value": 1.0 }] })));
        assert_eq!(ids(&hung.call(BridgeCmd::Sensors, json!({})).await.unwrap()), ["cpu.tctl", "fan.cpu.rpm"]);
        tokio::time::sleep(PLUGIN_MAX_AGE + Duration::from_secs(1)).await;
        assert_eq!(ids(&hung.call(BridgeCmd::Sensors, json!({})).await.unwrap()), ["cpu.tctl"]);
    }
}
