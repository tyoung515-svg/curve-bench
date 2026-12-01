//! Backend hub: owns the benchd connection (or the fake), exposes the Tauri commands the
//! UI uses, and forwards notifications to the frontend as Tauri events.

use crate::fake::{Emit, Fake};
use crate::transport::{self, Conn, NotifySink};
use cb_types::RpcError;
use serde::Serialize;
use serde_json::Value;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};

pub const EVT_STATUS: &str = "cb:backend-status";

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BackendStatus {
    /// "real" | "fake"
    pub mode: &'static str,
    /// "connecting" (no attempt finished yet) | "connected" | "down"
    pub state: &'static str,
    pub error: Option<String>,
    pub endpoint: String,
    /// Bumps on every new connection (or fake start). The UI re-bootstraps when it changes.
    pub generation: u64,
}

struct Inner {
    fake_on: bool,
    conn: Option<Arc<Conn>>,
    fake_task: Option<tauri::async_runtime::JoinHandle<()>>,
    status: BackendStatus,
}

pub struct Hub {
    app: AppHandle,
    inner: Mutex<Inner>,
    connect_lock: tokio::sync::Mutex<()>,
    fake: Arc<Fake>,
}

/// Notification names benchd sends, as Tauri event names (Tauri allows only letters, digits and `-/:_`).
pub fn event_name(method: &str) -> Option<&'static str> {
    match method {
        "sensors.update" => Some("cb:sensors-update"),
        "events.new" => Some("cb:events-new"),
        "bench.progress" => Some("cb:bench-progress"),
        "status.update" => Some("cb:status-update"),
        _ => None,
    }
}

impl Hub {
    pub fn new(app: AppHandle) -> Arc<Hub> {
        let handle = app.clone();
        let emit: Emit = Arc::new(move |method, params| {
            if let Some(name) = event_name(method) {
                let _ = handle.emit(name, params);
            }
        });
        Arc::new(Hub {
            app,
            inner: Mutex::new(Inner {
                fake_on: false,
                conn: None,
                fake_task: None,
                status: BackendStatus { mode: "real", state: "connecting", error: None, endpoint: transport::endpoint(), generation: 0 },
            }),
            connect_lock: tokio::sync::Mutex::new(()),
            fake: Fake::new(emit),
        })
    }

    /// Start-up: choose fake or real, and keep the real link alive.
    pub fn run(self: &Arc<Self>, start_fake: bool) {
        if start_fake {
            self.set_fake(true);
        }
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let want = {
                    let g = me.inner.lock().unwrap();
                    !g.fake_on && g.conn.as_ref().is_none_or(|c| !c.is_alive())
                };
                if want {
                    let _ = me.ensure_connected().await;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    pub fn status(&self) -> BackendStatus {
        self.inner.lock().unwrap().status.clone()
    }

    fn publish(&self, mut g: std::sync::MutexGuard<'_, Inner>, mutate: impl FnOnce(&mut BackendStatus)) {
        let before = g.status.clone();
        mutate(&mut g.status);
        let after = g.status.clone();
        drop(g);
        if before != after {
            let _ = self.app.emit(EVT_STATUS, after);
        }
    }

    pub fn set_fake(self: &Arc<Self>, on: bool) {
        let mut g = self.inner.lock().unwrap();
        if let Some(t) = g.fake_task.take() {
            t.abort();
        }
        g.fake_on = on;
        let gen = g.status.generation + 1;
        if on {
            // the real link, if any, is simply not used while the demo is on
            self.fake.reset_subscriptions();
            g.fake_task = Some(self.fake.start());
            self.publish(g, |s| {
                s.mode = "fake";
                s.state = "connected";
                s.error = None;
                s.endpoint = "built-in demo data".to_string();
                s.generation = gen;
            });
        } else {
            let alive = g.conn.as_ref().is_some_and(|c| c.is_alive());
            self.publish(g, |s| {
                s.mode = "real";
                s.endpoint = transport::endpoint();
                s.generation = gen;
                s.state = if alive { "connected" } else { "connecting" };
                s.error = None;
            });
        }
    }

    fn on_close(self: &Arc<Self>) {
        let mut g = self.inner.lock().unwrap();
        if g.conn.as_ref().is_some_and(|c| !c.is_alive()) {
            g.conn = None;
        }
        if g.fake_on {
            return;
        }
        self.publish(g, |s| {
            s.state = "down";
            s.error = Some("The helper closed the connection.".to_string());
        });
    }

    /// Returns a live connection, connecting first if needed.
    pub async fn ensure_connected(self: &Arc<Self>) -> Result<Arc<Conn>, RpcError> {
        if let Some(c) = self.inner.lock().unwrap().conn.clone().filter(|c| c.is_alive()) {
            return Ok(c);
        }
        let _one_at_a_time = self.connect_lock.lock().await;
        if let Some(c) = self.inner.lock().unwrap().conn.clone().filter(|c| c.is_alive()) {
            return Ok(c);
        }
        let endpoint = transport::endpoint();
        let app = self.app.clone();
        let sink: NotifySink = Arc::new(move |method, params| {
            if let Some(name) = event_name(&method) {
                let _ = app.emit(name, params);
            }
        });
        let me = self.clone();
        let on_close: Arc<dyn Fn() + Send + Sync> = Arc::new(move || me.on_close());
        match Conn::connect(&endpoint, sink, on_close).await {
            Ok(c) => {
                let mut g = self.inner.lock().unwrap();
                g.conn = Some(c.clone());
                if !g.fake_on {
                    let gen = g.status.generation + 1;
                    self.publish(g, |s| {
                        s.mode = "real";
                        s.state = "connected";
                        s.error = None;
                        s.endpoint = endpoint.clone();
                        s.generation = gen;
                    });
                }
                Ok(c)
            }
            Err(e) => {
                let msg = describe_connect_error(&endpoint, &e);
                let g = self.inner.lock().unwrap();
                if !g.fake_on {
                    let m = msg.clone();
                    self.publish(g, |s| {
                        s.state = "down";
                        s.error = Some(m);
                        s.endpoint = endpoint.clone();
                    });
                }
                Err(transport::unavailable(msg))
            }
        }
    }

    pub async fn rpc(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, RpcError> {
        if self.inner.lock().unwrap().fake_on {
            return self.fake.call(method, params);
        }
        let conn = self.ensure_connected().await?;
        conn.call(method, params).await
    }
}

fn describe_connect_error(endpoint: &str, e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => format!("Helper not running (nothing is listening at {endpoint})."),
        ErrorKind::PermissionDenied => format!("The helper refused the connection at {endpoint} (access denied)."),
        _ => format!("Could not reach the helper at {endpoint}: {e}"),
    }
}

// ---------- Tauri commands ----------

#[tauri::command]
pub async fn rpc(hub: State<'_, Arc<Hub>>, method: String, params: Option<Value>) -> Result<Value, RpcError> {
    hub.inner().rpc(&method, params.unwrap_or(Value::Null)).await
}

#[tauri::command]
pub fn backend_status(hub: State<'_, Arc<Hub>>) -> BackendStatus {
    hub.status()
}

/// Retry now (the supervisor also retries every 2 s).
#[tauri::command]
pub async fn backend_retry(hub: State<'_, Arc<Hub>>) -> Result<BackendStatus, RpcError> {
    let hub = hub.inner().clone();
    let _ = hub.ensure_connected().await;
    Ok(hub.status())
}

#[tauri::command]
pub fn backend_set_fake(hub: State<'_, Arc<Hub>>, enabled: bool) -> BackendStatus {
    hub.inner().set_fake(enabled);
    hub.status()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_names_are_valid_tauri_event_names() {
        for m in ["sensors.update", "events.new", "bench.progress", "status.update"] {
            let n = event_name(m).unwrap();
            assert!(n.chars().all(|c| c.is_ascii_alphanumeric() || "-/:_".contains(c)), "{n}");
        }
        assert!(event_name("whatever").is_none());
    }

    #[test]
    fn missing_helper_message_names_the_endpoint() {
        let e = std::io::Error::from(ErrorKind::NotFound);
        let m = describe_connect_error(r"\\.\pipe\curve-bench", &e);
        assert!(m.contains("Helper not running") && m.contains("curve-bench"));
    }
}
