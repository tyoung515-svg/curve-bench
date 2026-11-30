//! Per-client connection handling: newline-delimited JSON-RPC over any byte stream (named pipe, unix socket, or an in-memory duplex in tests).
//!
//! One task reads lines; each request runs in its own task (bounded per client) so a slow `tune.live` cannot hold up `bench.stop`.
//! A single writer task owns the write half; responses and notifications both go through its queue.

use crate::daemon::{Daemon, Session};
use crate::dispatch::dispatch;
use crate::limits;
use crate::rpc::{self, RpcFail, INVALID_REQUEST, PARSE_ERROR};
use cb_types::RpcRequest;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Semaphore};

#[derive(Debug)]
pub enum LineError {
    TooLong,
    Io(std::io::Error),
}

/// Read one `\n`-terminated line of at most `max` bytes. `Ok(None)` at a clean EOF.
pub async fn read_line_limited<R: AsyncBufRead + Unpin>(r: &mut R, max: usize) -> Result<Option<Vec<u8>>, LineError> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let avail = r.fill_buf().await.map_err(LineError::Io)?;
        if avail.is_empty() {
            return Ok(if buf.is_empty() { None } else { Some(buf) });
        }
        match avail.iter().position(|&b| b == b'\n') {
            Some(i) => {
                if buf.len() + i > max {
                    return Err(LineError::TooLong);
                }
                buf.extend_from_slice(&avail[..i]);
                r.consume(i + 1);
                return Ok(Some(buf));
            }
            None => {
                let n = avail.len();
                if buf.len() + n > max {
                    return Err(LineError::TooLong);
                }
                buf.extend_from_slice(avail);
                r.consume(n);
            }
        }
    }
}

fn error_line(id: Value, code: i64, msg: &str) -> String {
    rpc::to_line(&rpc::response(id, Err(RpcFail::new(code, msg))))
}

/// Handle one request line. `None` for a notification (a request without `id`): it is executed and not answered.
pub async fn handle_line(d: &Arc<Daemon>, s: &Arc<Session>, line: &[u8]) -> Option<String> {
    let text = match std::str::from_utf8(line) {
        Ok(t) => t.trim(),
        Err(_) => return Some(error_line(Value::Null, PARSE_ERROR, "request is not valid UTF-8")),
    };
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return Some(error_line(Value::Null, PARSE_ERROR, &format!("parse error: {e}"))),
    };
    if v.is_array() {
        return Some(error_line(Value::Null, INVALID_REQUEST, "batch requests are not supported"));
    }
    let id_for_error = v.get("id").cloned().unwrap_or(Value::Null);
    let req: RpcRequest = match serde_json::from_value(v) {
        Ok(r) => r,
        Err(e) => return Some(error_line(id_for_error, INVALID_REQUEST, &format!("invalid request: {e}"))),
    };
    if req.jsonrpc != rpc::JSONRPC {
        return Some(error_line(id_for_error, INVALID_REQUEST, "jsonrpc must be \"2.0\""));
    }
    let id = req.id.clone();
    // Run in its own task so a panic inside a handler becomes an error response, not a dead connection.
    let (dd, ss, method, params) = (d.clone(), s.clone(), req.method.clone(), req.params);
    let res = match tokio::spawn(async move { dispatch(&dd, &ss, &method, params).await }).await {
        Ok(r) => r,
        Err(e) => {
            log_warn!("handler for {} panicked: {e}", req.method);
            Err(RpcFail::internal("internal error"))
        }
    };
    id.map(|id| rpc::to_line(&rpc::response(id, res)))
}

/// Serve one connected client until it disconnects.
pub async fn serve_connection<S>(stream: S, d: Arc<Daemon>)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (rd, mut wr) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::channel::<String>(256);
    let session = Session::new(d.hub.new_id(), tx);
    d.hub.add(session.clone());
    log_info!("client {} connected ({} connected)", session.id, d.hub.count());

    let writer = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if wr.write_all(line.as_bytes()).await.is_err() || wr.write_all(b"\n").await.is_err() || wr.flush().await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });

    let inflight = Arc::new(Semaphore::new(limits::MAX_INFLIGHT_PER_CLIENT));
    let mut reader = BufReader::new(rd);
    let mut shutdown = d.shutdown_signal();
    loop {
        let next = tokio::select! {
            r = read_line_limited(&mut reader, limits::MAX_LINE_BYTES) => r,
            _ = shutdown.changed() => break,
        };
        match next {
            Ok(Some(line)) => {
                if line.iter().all(|b| b.is_ascii_whitespace()) {
                    continue;
                }
                let permit = match inflight.clone().acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let (dd, ss) = (d.clone(), session.clone());
                tokio::spawn(async move {
                    if let Some(resp) = handle_line(&dd, &ss, &line).await {
                        ss.send(resp).await;
                    }
                    drop(permit);
                });
            }
            Ok(None) => break,
            Err(LineError::TooLong) => {
                log_warn!("client {} sent a line over {} bytes; closing", session.id, limits::MAX_LINE_BYTES);
                session.send(error_line(Value::Null, INVALID_REQUEST, "request line too long")).await;
                break;
            }
            Err(LineError::Io(_)) => break,
        }
    }
    d.hub.remove(session.id);
    log_info!("client {} disconnected", session.id);
    drop(session);
    // In-flight handlers still hold senders; the writer ends once they are done. Do not wait forever for a stuck one.
    let _ = tokio::time::timeout(Duration::from_secs(3), writer).await;
}
