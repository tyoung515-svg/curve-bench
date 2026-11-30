//! Linux counterpart of tests/pipe.rs, reduced to the essentials: benchd on a unix socket, all-fake backends.
//! UNTESTED: written on a Windows PC and never compiled for a Linux target. Run it on the Linux side.

#![cfg(unix)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader as StdBufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[tokio::test(flavor = "multi_thread")]
async fn core_methods_over_a_unix_socket() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("benchd.sock");
    let data = dir.path().join("data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_benchd"))
        .args(["run", "--console", "--fake", "--socket"])
        .arg(&sock)
        .arg("--data-dir")
        .arg(&data)
        .arg("--exit-on-stdin-eof")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start benchd");
    let mut first = String::new();
    StdBufReader::new(child.stdout.take().unwrap()).read_line(&mut first).unwrap();
    assert!(first.starts_with("LISTENING"), "{first}");

    // mode 0660: owner and group only
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o660, "socket mode {mode:o}");

    let stream = UnixStream::connect(&sock).await.unwrap();
    let (rd, mut wr) = tokio::io::split(stream);
    let mut lines = BufReader::new(rd).lines();
    for (id, method) in [(1u64, "system.info"), (2, "sensors.snapshot"), (3, "tune.live"), (4, "tune.set_co"), (5, "no.such")] {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {}}).to_string();
        wr.write_all(req.as_bytes()).await.unwrap();
        wr.write_all(b"\n").await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], id);
        match method {
            "tune.set_co" => assert_eq!(v["error"]["code"], -32001),
            "no.such" => assert_eq!(v["error"]["code"], -32601),
            _ => assert_eq!(v["result"]["v"], 1, "{method}: {v}"),
        }
    }
    drop(wr);
    drop(child.stdin.take());
    let _ = child.wait();
}
