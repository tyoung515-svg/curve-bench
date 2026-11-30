//! JSON-RPC 2.0 client for benchd (docs/CONTRACTS.md, "Transport: app <-> benchd").
//!
//! One persistent connection, one JSON object per line. A reader task resolves
//! responses by id and hands notifications (no `id`) to a sink. Windows uses the
//! named pipe, Linux the unix socket.

use cb_types::RpcError;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// App-local error code (not in the contract): the helper is not reachable.
pub const HELPER_UNAVAILABLE: i64 = -33001;
/// App-local error code: the helper did not answer in time.
pub const HELPER_TIMEOUT: i64 = -33002;

const CALL_TIMEOUT: Duration = Duration::from_secs(20);

pub fn local_error(code: i64, message: impl Into<String>) -> RpcError {
    RpcError { code, message: message.into(), data: Some(json!({ "local": true })) }
}

pub fn unavailable(message: impl Into<String>) -> RpcError {
    local_error(HELPER_UNAVAILABLE, message)
}

/// Where benchd listens. `CB_PIPE` overrides it (tests, dev).
pub fn endpoint() -> String {
    if let Ok(p) = std::env::var("CB_PIPE") {
        if !p.is_empty() {
            return p;
        }
    }
    if cfg!(windows) { cb_types::PIPE_NAME.to_string() } else { cb_types::UNIX_SOCKET.to_string() }
}

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

#[cfg(windows)]
pub async fn open(path: &str) -> io::Result<Box<dyn Io>> {
    use tokio::net::windows::named_pipe::ClientOptions;
    // ERROR_PIPE_BUSY: every instance is in use right now; wait a moment and retry.
    const ERROR_PIPE_BUSY: i32 = 231;
    let mut tries = 0;
    loop {
        match ClientOptions::new().open(path) {
            Ok(c) => return Ok(Box::new(c)),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && tries < 20 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
pub async fn open(path: &str) -> io::Result<Box<dyn Io>> {
    Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;
pub type NotifySink = Arc<dyn Fn(String, Value) + Send + Sync>;

pub struct Conn {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    next: AtomicU64,
    alive: Arc<AtomicBool>,
}

impl Conn {
    /// Connects and starts the reader and writer tasks. `on_close` runs once when the link ends.
    pub async fn connect(path: &str, sink: NotifySink, on_close: Arc<dyn Fn() + Send + Sync>) -> io::Result<Arc<Conn>> {
        let io = open(path).await?;
        Ok(Self::from_io(io, sink, on_close))
    }

    pub fn from_io(io: Box<dyn Io>, sink: NotifySink, on_close: Arc<dyn Fn() + Send + Sync>) -> Arc<Conn> {
        let (rd, mut wr) = tokio::io::split(io);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let conn = Arc::new(Conn { tx, pending: pending.clone(), next: AtomicU64::new(1), alive: alive.clone() });

        // Writer: owns the write half, ends when the Conn (and so the sender) is dropped or a write fails.
        let alive_w = alive.clone();
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if wr.write_all(line.as_bytes()).await.is_err() || wr.write_all(b"\n").await.is_err() || wr.flush().await.is_err() {
                    alive_w.store(false, Ordering::SeqCst);
                    break;
                }
            }
        });

        // Reader: responses by id, everything else is a notification.
        tokio::spawn(async move {
            let mut lines = BufReader::new(rd).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(line) else { continue };
                dispatch(&msg, &pending, &sink);
            }
            alive.store(false, Ordering::SeqCst);
            let drained: Vec<_> = pending.lock().unwrap().drain().collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(unavailable("The helper closed the connection.")));
            }
            on_close();
        });

        conn
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        if !self.is_alive() {
            return Err(unavailable("The helper is not connected."));
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (otx, orx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, otx);
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        if self.tx.send(line).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(unavailable("The helper is not connected."));
        }
        match tokio::time::timeout(CALL_TIMEOUT, orx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(unavailable("The helper closed the connection.")),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(local_error(HELPER_TIMEOUT, format!("The helper did not answer {method} in time.")))
            }
        }
    }
}

fn dispatch(msg: &Value, pending: &Pending, sink: &NotifySink) {
    let id = msg.get("id").and_then(|v| v.as_u64());
    if let Some(id) = id {
        if msg.get("result").is_some() || msg.get("error").is_some() {
            let tx = pending.lock().unwrap().remove(&id);
            if let Some(tx) = tx {
                let r = match msg.get("error") {
                    Some(e) if !e.is_null() => Err(serde_json::from_value::<RpcError>(e.clone())
                        .unwrap_or_else(|_| local_error(-32603, format!("malformed error from helper: {e}")))),
                    _ => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = tx.send(r);
            }
            return;
        }
    }
    if msg.get("id").is_none_or(|v| v.is_null()) {
        if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
            sink(method.to_string(), msg.get("params").cloned().unwrap_or(Value::Null));
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::ServerOptions;

    fn pipe_name(tag: &str) -> String {
        format!(r"\\.\pipe\curve-bench-test-{}-{}", std::process::id(), tag)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn call_response_and_notification_over_named_pipe() {
        let name = pipe_name("a");
        let server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
        tokio::spawn(async move {
            server.connect().await.unwrap();
            let (rd, mut wr) = tokio::io::split(server);
            let mut lines = BufReader::new(rd).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                let req: Value = serde_json::from_str(&line).unwrap();
                let id = req["id"].clone();
                // a notification first, then the response
                let note = json!({"jsonrpc":"2.0","method":"events.new","params":{"id":"x"}});
                wr.write_all(format!("{note}\n").as_bytes()).await.unwrap();
                let resp = if req["method"] == "tune.set_co" {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":"NotInV1","data":{"v":1}}})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"result":{"v":1,"echo":req["method"]}})
                };
                wr.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
            }
        });

        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen2 = seen.clone();
        let closed = Arc::new(AtomicBool::new(false));
        let closed2 = closed.clone();
        let conn = Conn::connect(
            &name,
            Arc::new(move |m, p| seen2.lock().unwrap().push((m, p))),
            Arc::new(move || closed2.store(true, Ordering::SeqCst)),
        )
        .await
        .unwrap();

        let ok = conn.call("system.info", json!({})).await.unwrap();
        assert_eq!(ok["echo"], "system.info");
        assert_eq!(ok["v"], 1);

        let err = conn.call("tune.set_co", json!({})).await.unwrap_err();
        assert_eq!(err.code, cb_types::err::NOT_IN_V1);

        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|(m, p)| m == "events.new" && p["id"] == "x"));
        assert!(conn.is_alive());
        assert!(!closed.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_pipe_is_an_error_not_a_hang() {
        let r = open(&pipe_name("nobody-home")).await;
        assert!(r.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_going_away_fails_pending_calls_and_marks_dead() {
        let name = pipe_name("b");
        let server = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
        tokio::spawn(async move {
            server.connect().await.unwrap();
            // read one line, then drop the pipe without answering
            let mut lines = BufReader::new(server).lines();
            let _ = lines.next_line().await;
        });
        let closed = Arc::new(AtomicBool::new(false));
        let closed2 = closed.clone();
        let conn = Conn::connect(&name, Arc::new(|_, _| {}), Arc::new(move || closed2.store(true, Ordering::SeqCst))).await.unwrap();
        let e = conn.call("system.info", json!({})).await.unwrap_err();
        assert_eq!(e.code, HELPER_UNAVAILABLE);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!conn.is_alive());
        assert!(closed.load(Ordering::SeqCst));
        let e2 = conn.call("system.info", json!({})).await.unwrap_err();
        assert_eq!(e2.code, HELPER_UNAVAILABLE);
    }
}
