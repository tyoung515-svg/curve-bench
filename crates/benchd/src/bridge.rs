//! Supervisor and JSON-line client for `cb-bridge.exe` (docs/CONTRACTS.md, "Transport: benchd <-> cb-bridge").
//!
//! * One request in flight at a time (the bridge is a single stdin/stdout pipe), serialized by a mutex.
//! * The allowlist is enforced here before anything is written (`limits::BRIDGE_ALLOWLIST`), on top of the type-level
//!   guarantee that [`BridgeCmd`] has no write commands. cb-bridge enforces the same list on its side.
//! * If the process dies, hangs past the timeout or talks nonsense it is killed and restarted ONCE and the request is
//!   retried (every bridge command is a read). A second death means `Down`: status "down", error -32005, and a notice
//!   so benchd records a `bridge_down` event.
//! * Choice beyond the contract: a bridge that then stays healthy for `healthy_reset` (default 10 min) earns its restart
//!   back, so a service that runs for weeks is not lost to two crashes a month apart.

use crate::backends::*;
use crate::limits;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, Mutex};

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Per request. A bridge that does not answer in this time is killed and counted as a death.
    pub request_timeout: Duration,
    /// For the `hello` handshake after a spawn (LibreHardwareMonitor can take a while to enumerate).
    pub startup_timeout: Duration,
    /// Restarts allowed before `Down` (CONTRACTS: once).
    pub max_restarts: u32,
    /// A process that has lived this long since its handshake gets the restart budget back.
    pub healthy_reset: Duration,
}

impl BridgeConfig {
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        BridgeConfig {
            exe: exe.into(),
            args: vec![],
            cwd: None,
            request_timeout: Duration::from_secs(10),
            startup_timeout: Duration::from_secs(30),
            max_restarts: 1,
            healthy_reset: Duration::from_secs(600),
        }
    }
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
    since: Instant,
}

struct Inner {
    proc: Option<Proc>,
    restarts_used: u32,
    ever_started: bool,
    down: bool,
}

/// What the status lamp needs; kept apart from `Inner` (a tokio mutex held across requests) so `health()` never waits for one.
#[derive(Default)]
struct HealthLog {
    gave_up: bool,
    ever_started: bool,
    restarts: u32,
    restarted: Option<(Instant, String)>,
    last_failure: Option<String>,
}

pub struct BridgeClient {
    cfg: BridgeConfig,
    inner: Mutex<Inner>,
    up: Arc<AtomicBool>,
    next_id: AtomicU64,
    notices_tx: mpsc::UnboundedSender<BridgeNotice>,
    notices_rx: StdMutex<Option<mpsc::UnboundedReceiver<BridgeNotice>>>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    health: StdMutex<HealthLog>,
}

enum Failure {
    Died(String),
    Timeout,
}

impl BridgeClient {
    pub fn new(cfg: BridgeConfig) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        BridgeClient {
            cfg,
            inner: Mutex::new(Inner { proc: None, restarts_used: 0, ever_started: false, down: false }),
            up: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            notices_tx: tx,
            notices_rx: StdMutex::new(Some(rx)),
            stderr_tail: Arc::new(StdMutex::new(VecDeque::new())),
            health: StdMutex::new(HealthLog::default()),
        }
    }

    /// The last lines the bridge wrote to stderr (diagnostics for a `bridge_down` event).
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail.lock().unwrap().iter().cloned().collect()
    }

    /// Raw entry for tests and diagnostics: sends `cmd` only if it is on the allowlist. `quit` is allowlisted but is
    /// reserved for `shutdown`, so it is refused here.
    pub async fn call_raw(&self, cmd: &str, args: Value) -> Result<Value, BridgeError> {
        if !limits::bridge_cmd_allowed(cmd) || cmd == "quit" {
            return Err(BridgeError::NotAllowed(cmd.to_string()));
        }
        let mut g = self.inner.lock().await;
        self.request(&mut g, cmd, args).await
    }

    fn spawn_proc(&self) -> std::io::Result<Proc> {
        let mut cmd = Command::new(&self.cfg.exe);
        cmd.args(&self.cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &self.cfg.cwd {
            cmd.current_dir(cwd);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = BufReader::new(child.stdout.take().expect("piped")).lines();
        let stderr = child.stderr.take().expect("piped");
        let tail = self.stderr_tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                log_info!("cb-bridge: {l}");
                let mut t = tail.lock().unwrap();
                if t.len() >= 50 {
                    t.pop_front();
                }
                t.push_back(l);
            }
        });
        Ok(Proc { child, stdin, stdout, since: Instant::now() })
    }

    /// One request/response on a live process. `Ok(Ok(result))` = answered ok; `Ok(Err(..))` = answered ok:false (process fine);
    /// `Err(Failure)` = the process is not usable any more.
    async fn exchange(&self, p: &mut Proc, cmd: &str, args: Value, timeout: Duration) -> Result<Result<Value, BridgeError>, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut line = serde_json::to_string(&json!({"id": id, "cmd": cmd, "args": args})).expect("request serializes");
        line.push('\n');
        let deadline = tokio::time::Instant::now() + timeout;
        match tokio::time::timeout_at(deadline, async {
            p.stdin.write_all(line.as_bytes()).await?;
            p.stdin.flush().await
        })
        .await
        {
            Err(_) => return Err(Failure::Timeout),
            Ok(Err(e)) => return Err(Failure::Died(format!("write to bridge failed: {e}"))),
            Ok(Ok(())) => {}
        }
        loop {
            let next = match tokio::time::timeout_at(deadline, p.stdout.next_line()).await {
                Err(_) => return Err(Failure::Timeout),
                Ok(r) => r,
            };
            let text = match next {
                Ok(Some(t)) => t,
                Ok(None) => return Err(Failure::Died("bridge closed its stdout (exited)".into())),
                Err(e) => return Err(Failure::Died(format!("read from bridge failed: {e}"))),
            };
            let v: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => {
                    log_warn!("cb-bridge sent a non-JSON line on stdout, ignored: {}", text.chars().take(120).collect::<String>());
                    continue;
                }
            };
            if v.get("id").and_then(|i| i.as_u64()) != Some(id) {
                log_warn!("cb-bridge answered an unexpected id, ignored");
                continue;
            }
            return Ok(if v.get("ok").and_then(|o| o.as_bool()) == Some(true) {
                Ok(v.get("result").cloned().unwrap_or(Value::Null))
            } else {
                Err(BridgeError::Command {
                    error: v.get("error").and_then(|e| e.as_str()).unwrap_or("unknown bridge error").to_string(),
                    status: v.get("status").and_then(|s| s.as_str()).map(|s| s.to_string()),
                })
            });
        }
    }

    async fn kill(p: &mut Proc) {
        let _ = p.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), p.child.wait()).await;
    }

    /// Account for a death. Returns true when the bridge is now `Down`.
    fn on_death(&self, g: &mut Inner, why: &str, lived: Option<Duration>) -> bool {
        self.health.lock().unwrap().last_failure = Some(why.to_string());
        if lived.is_some_and(|l| l >= self.cfg.healthy_reset) {
            g.restarts_used = 0;
        }
        if g.restarts_used < self.cfg.max_restarts {
            g.restarts_used += 1;
            log_warn!("cb-bridge failed ({why}); restarting it ({}/{})", g.restarts_used, self.cfg.max_restarts);
            false
        } else {
            g.down = true;
            self.health.lock().unwrap().gave_up = true;
            self.up.store(false, Ordering::SeqCst);
            log_warn!("cb-bridge failed again ({why}); giving up, bridge is down");
            let _ = self.notices_tx.send(BridgeNotice::Down(why.to_string()));
            true
        }
    }

    async fn request(&self, g: &mut Inner, cmd: &str, args: Value) -> Result<Value, BridgeError> {
        // At most: first try, one retry on the restarted process. A third failure is impossible because the budget is gone.
        let mut last_timeout = false;
        for _ in 0..(self.cfg.max_restarts + 2) {
            if g.down {
                return Err(if last_timeout { BridgeError::Timeout } else { BridgeError::Down });
            }
            // Make sure a process exists and has answered `hello`.
            if g.proc.is_none() {
                match self.spawn_proc() {
                    Err(e) => {
                        last_timeout = false;
                        self.on_death(g, &format!("could not start {}: {e}", self.cfg.exe.display()), None);
                        continue;
                    }
                    Ok(mut p) => {
                        match self.exchange(&mut p, "hello", json!({}), self.cfg.startup_timeout).await {
                            Ok(_) => {
                                // `ok:false` to hello still means the process is alive and speaks the protocol.
                                p.since = Instant::now();
                                g.proc = Some(p);
                                self.up.store(true, Ordering::SeqCst);
                                {
                                    let mut h = self.health.lock().unwrap();
                                    if g.ever_started {
                                        h.restarts += 1;
                                        h.restarted = Some((Instant::now(), crate::util::now_ts()));
                                    }
                                    h.ever_started = true;
                                }
                                if g.ever_started {
                                    let _ = self.notices_tx.send(BridgeNotice::Restarted);
                                }
                                g.ever_started = true;
                            }
                            Err(f) => {
                                Self::kill(&mut p).await;
                                last_timeout = matches!(f, Failure::Timeout);
                                let why = match f {
                                    Failure::Died(w) => w,
                                    Failure::Timeout => "no answer to hello".to_string(),
                                };
                                self.up.store(false, Ordering::SeqCst);
                                self.on_death(g, &why, None);
                                continue;
                            }
                        }
                    }
                }
            }
            let p = g.proc.as_mut().expect("process present");
            match self.exchange(p, cmd, args.clone(), self.cfg.request_timeout).await {
                Ok(answer) => {
                    self.up.store(true, Ordering::SeqCst);
                    return answer;
                }
                Err(f) => {
                    let lived = p.since.elapsed();
                    let mut dead = g.proc.take().expect("process present");
                    Self::kill(&mut dead).await;
                    self.up.store(false, Ordering::SeqCst);
                    last_timeout = matches!(f, Failure::Timeout);
                    let why = match f {
                        Failure::Died(w) => w,
                        Failure::Timeout => format!("no answer to {cmd} within {:?}", self.cfg.request_timeout),
                    };
                    self.on_death(g, &why, Some(lived));
                }
            }
        }
        Err(if last_timeout { BridgeError::Timeout } else { BridgeError::Down })
    }
}

#[async_trait]
impl HwBridge for BridgeClient {
    async fn call(&self, cmd: BridgeCmd, args: Value) -> Result<Value, BridgeError> {
        self.call_raw(cmd.wire(), args).await
    }

    fn status(&self) -> BridgeStatus {
        if self.up.load(Ordering::SeqCst) { BridgeStatus::Up } else { BridgeStatus::Down }
    }

    fn health(&self) -> BridgeHealth {
        let h = self.health.lock().unwrap();
        BridgeHealth {
            status: self.status(),
            gave_up: h.gave_up,
            restarts: h.restarts,
            restarted_ago: h.restarted.as_ref().map(|(t, _)| t.elapsed()),
            restarted_at: h.restarted.as_ref().map(|(_, s)| s.clone()),
            last_failure: h.last_failure.clone(),
            ever_started: h.ever_started,
        }
    }

    async fn shutdown(&self) {
        let mut g = self.inner.lock().await;
        g.down = true; // no restarts while shutting down
        if let Some(mut p) = g.proc.take() {
            // `quit` is on the allowlist; this is the only place it is sent.
            let _ = self.exchange(&mut p, "quit", json!({}), Duration::from_secs(2)).await;
            if tokio::time::timeout(Duration::from_secs(2), p.child.wait()).await.is_err() {
                Self::kill(&mut p).await;
            }
        }
        self.up.store(false, Ordering::SeqCst);
    }

    fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<BridgeNotice>> {
        self.notices_rx.lock().unwrap().take()
    }
}
