//! `cb-fake-bridge`: a stand-in for `cb-bridge.exe` that speaks the bridge protocol (docs/CONTRACTS.md, "Transport: benchd <-> cb-bridge")
//! and answers from the fixtures. It exists to test benchd's supervision, restart and allowlist. Dev/test only; not shipped.
//!
//! Flags (all optional):
//!   --crash-after N      exit(3) when request number N+1 arrives, without answering it (N=0: die on the first request)
//!   --crash-marker FILE  with --crash-after: only crash when FILE does not exist, and create it when crashing
//!                        (so the first process crashes and the restarted one behaves)
//!   --hang-after N       after answering N requests, stop answering (sleep forever); for timeout tests
//!   --log FILE           append every received line to FILE (tests assert the allowlist kept writes off the wire)
//!   --exit-at-start      exit(4) before reading anything

use benchd::fakes::fake_bridge_answer;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| -> Option<String> { args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned() };
    let crash_after: Option<u64> = flag("--crash-after").and_then(|s| s.parse().ok());
    let crash_marker = flag("--crash-marker");
    let hang_after: Option<u64> = flag("--hang-after").and_then(|s| s.parse().ok());
    let log_path = flag("--log");
    if args.iter().any(|a| a == "--exit-at-start") {
        eprintln!("cb-fake-bridge: exiting at start as asked");
        std::process::exit(4);
    }
    // Only crash when the marker (if any) is absent.
    let crash_armed = crash_after.is_some() && crash_marker.as_ref().is_none_or(|m| !std::path::Path::new(m).exists());

    eprintln!("cb-fake-bridge: started (pid {})", std::process::id());
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut answered: u64 = 0;
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(p) = &log_path {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
        if crash_armed && answered >= crash_after.unwrap() {
            if let Some(m) = &crash_marker {
                let _ = std::fs::write(m, b"crashed");
            }
            eprintln!("cb-fake-bridge: crashing as asked");
            std::process::exit(3);
        }
        if let Some(h) = hang_after {
            if answered >= h {
                eprintln!("cb-fake-bridge: hanging as asked");
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
            }
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("cb-fake-bridge: bad json: {e}");
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let cmd = req.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        let resp = match fake_bridge_answer(cmd, answered) {
            Ok(result) => json!({"id": id, "ok": true, "result": result}),
            Err((error, Some(status))) => json!({"id": id, "ok": false, "error": error, "status": status}),
            Err((error, None)) => json!({"id": id, "ok": false, "error": error}),
        };
        answered += 1;
        let mut out = stdout.lock();
        let _ = writeln!(out, "{}", resp);
        let _ = out.flush();
        if cmd == "quit" {
            break;
        }
    }
}
