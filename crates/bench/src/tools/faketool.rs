//! A stand-in for CoreCycler and friends, used by the recipe-engine tests. It does no CPU work.
//!
//!   cb-bench-faketool --log <file> --mode <done|error|hang|exit0|exit3|linger> [--lines N] [--delay-ms D]
//!                     [--done-text T] [--spawn-child <pidfile>]
//!
//! It appends `--lines` lines to the log (one per `--delay-ms`), then does what `--mode` says:
//!   done    write the done text and exit 0
//!   error   write `ERROR: simulated failure`, then hang (the engine must kill it)
//!   hang    write nothing more and sleep for ever (timeout and stop tests)
//!   exit0   exit 0 without writing the done text
//!   exit3   exit 3 without writing the done text
//!   linger  write the done text, then sleep for ever (the engine must kill it after the grace period)
//! `--spawn-child <pidfile>` first starts a hanging copy of itself and writes its pid to the file, to test that
//! killing the tool kills what it started.

use std::io::Write;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let log = get("--log").expect("--log");
    let mode = get("--mode").unwrap_or_else(|| "done".into());
    let lines: u32 = get("--lines").and_then(|v| v.parse().ok()).unwrap_or(3);
    let delay = Duration::from_millis(get("--delay-ms").and_then(|v| v.parse().ok()).unwrap_or(10));
    let done_text = get("--done-text").unwrap_or_else(|| "CoreCycler finished!".into());

    if let Some(pidfile) = get("--spawn-child") {
        let exe = std::env::current_exe().unwrap();
        let child = std::process::Command::new(exe)
            .args(["--log", &format!("{log}.child"), "--mode", "hang", "--lines", "0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn child");
        std::fs::write(pidfile, child.id().to_string()).unwrap();
        std::mem::forget(child);
    }

    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&log).expect("open log");
    let mut write = |s: &str| {
        writeln!(f, "{s}").unwrap();
        f.flush().unwrap();
    };
    for i in 1..=lines {
        write(&format!("12:00:{i:02} - step {i}/{lines}"));
        std::thread::sleep(delay);
    }
    let hang = || loop {
        std::thread::sleep(Duration::from_secs(3600));
    };
    match mode.as_str() {
        "done" => {
            write(&done_text);
        }
        "error" => {
            write("ERROR: simulated failure at core 3");
            hang();
        }
        "hang" => hang(),
        "exit0" => {}
        "exit3" => std::process::exit(3),
        "linger" => {
            write(&done_text);
            hang();
        }
        other => {
            eprintln!("unknown mode {other}");
            std::process::exit(2);
        }
    }
}
