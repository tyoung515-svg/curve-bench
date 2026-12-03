//! `benchd` command line.
//!
//!   benchd run --console [options]   foreground run for development and tests
//!   benchd import-ledger <dir> [options]   import the old JSON ledgers into ledger.db
//!   benchd service                   entry point the Windows Service Control Manager starts (not for humans)
//!   benchd install   [--owner-sid SID] [--dry-run] [--no-start]   register the CurveBench service (elevated)
//!   benchd uninstall [--dry-run]                                  stop and remove it, keeping the data folder (elevated)
//!   benchd version

use benchd::ledger_real::import_ledger;
use benchd::paths::DataDir;
use benchd::run::{run_daemon, Endpoint, RunOptions};
use benchd::util;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
benchd - Curve Bench privileged helper

USAGE
  benchd run --console [options]
  benchd import-ledger <dir> [--data-dir DIR] [--db PATH] [--utc-offset +07:00] [--day1 YYYY-MM-DD]
  benchd service
  benchd install [--owner-sid SID] [--dry-run] [--no-start]
  benchd uninstall [--dry-run]
  benchd version
  benchd llm-bench [--mode cpu|gpu|both|split] [--download] [--url http://127.0.0.1:PORT] [--runs N]
                   [--prefill-tokens N] [--decode-tokens N] [--model F.gguf] [--server PATH] [--models-dir DIR] [--json]
                   [--price-kwh 0.15]  (adds electricity $ per 1M input / cached / output tokens)
                   LLM bench (docs/LLM-BENCH.md): the built-in model, or --url to link your own server

run --console options
  --pipe-name NAME        Windows pipe, default \\\\.\\pipe\\curve-bench (use \\\\.\\pipe\\curve-bench-test-<pid> for tests)
  --socket PATH           Linux unix socket, default /run/curve-bench/benchd.sock
  --data-dir DIR          default %ProgramData%\\CurveBench (Linux /var/lib/curve-bench)
  --fake                  all backends answer from fixtures/json (no hardware). Without it the real backends run:
                          cb-bios, the Windows event log, the SQLite ledger and the supervised cb-bridge
  --bridge PATH           bridge executable (same as --bridge-exe)
  --bridge-exe PATH       bridge executable (default <benchd folder>\\cb-bridge\\cb-bridge.exe; with --fake the in-process fake)
  --bridge-arg ARG        argument for the bridge, repeatable
  --bridge-timeout-ms N   per-request bridge timeout (default 10000)
  --owner-sid SID         user allowed on the pipe besides SYSTEM and Administrators (default: owner.sid, else you)
  --layouts-dir DIR       BIOS layout files (default <benchd folder>\\layouts, then the repo's layouts\\, then the copies in cb-bios)
  --nvram-file PATH       read the BIOS settings from a saved dump (file, or folder of dumps) instead of firmware; needs no elevation
  --fake-bench            real mode only: use the stand-in bench runner (pretends; its runs are not written to the ledger)
  --bench-no-load         real mode only: the real bench runner with a load driver that generates no CPU load (for tests;
                          its runs are not written to the ledger)
  --bench-tick-ms N       real mode only: milliseconds per test step instead of 950 (shorter, never heavier; for tests;
                          its runs are not written to the ledger)
  --corecycler-dir DIR    folder holding script-corecycler.ps1, for the shipped CoreCycler recipe (default: env CB_CORECYCLER_DIR)
  --cinebench-r23-exe F   Cinebench R23's Cinebench.exe, for the shipped recipe (default: env CB_CINEBENCH_R23_EXE)
  --fake-events-ms N      fake mode: emit a fixture event every N ms
  --fake-run-secs N       fake mode: a fake bench run passes after N seconds (default 30)
  --poll-ms N             sensor poll period (default 1000, minimum 250)
  --stats-persist-secs N  how often stats.json is written (default 60)
  --watchdog-secs N       how often the run deadline is checked (default 5)
  --status-ms N           how often the status lamps are re-checked and pushed to status.subscribe clients (default 2000, minimum 50)
  --exit-on-stdin-eof     shut down cleanly when stdin closes (for test harnesses)

import-ledger: <dir> is the ledger-export folder (it holds old\\ and public\\). The database is <data dir>\\ledger.db unless --db
  is given. Safe to run again (rows that exist are skipped) and while the service runs. --utc-offset and --day1 only matter
  for the phone document's 'Day N, HH:MM' stamps; the defaults are this PC's local offset and 2026-11-29.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("run") => cmd_run(&args[1..]),
        Some("import-ledger") => cmd_import_ledger(&args[1..]),
        Some("service") => cmd_service(),
        Some("install") => cmd_install(&args[1..]),
        Some("uninstall") => cmd_uninstall(&args[1..]),
        Some("llm-bench") => cmd_llm_bench(&args[1..]),
        #[cfg(windows)]
        Some("lz-probe") => {
            // read-only bring-up check of the Intel Level Zero Sysman path: two samples one second apart (usage / power are deltas)
            match benchd::win_levelzero::global() {
                Ok(l) => {
                    print!("{}", l.report());
                    for pass in 0..2 {
                        if pass == 1 {
                            std::thread::sleep(std::time::Duration::from_secs(1));
                        }
                        for r in l.readings(0) {
                            println!("  [{pass}] {} = {} {}  ({})", r["id"].as_str().unwrap_or(""), r["value"], r["unit"].as_str().unwrap_or(""), r["device"].as_str().unwrap_or(""));
                        }
                    }
                }
                Err(e) => println!("Level Zero: {e}"),
            }
            Ok(())
        }
        #[cfg(windows)]
        Some("smu-probe") => {
            // read-only bring-up check of the PawnIO SMU path: benchd smu-probe <cores> <ccds>
            let n = |i: usize, d: u32| args.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
            if benchd::intel_core::is_intel() {
                // Intel: no SMU; show what the IntelMSR path reads instead (one sample; power needs two)
                let cores: Vec<Vec<u32>> = (0..n(1, 8)).map(|c| vec![c]).collect();
                match benchd::win_intel::IntelSensors::open(&cores) {
                    Ok(i) => {
                        print!("{}", i.report(&cores));
                        for r in i.readings(&cores, &|v| v, 0) {
                            println!("  {} = {} {}  {}", r["id"].as_str().unwrap_or(""), r["value"], r["unit"].as_str().unwrap_or(""), r["label"].as_str().unwrap_or(""));
                        }
                    }
                    Err(e) => println!("IntelMSR: {e}"),
                }
            } else {
                print!("{}", benchd::win_pawnio::probe_report(n(1, 16), n(2, 2)));
            }
            Ok(())
        }
        #[cfg(windows)]
        Some("pm-dump") => {
            // read-only: raw PM table samples for mapping a table layout. benchd pm-dump <samples> <interval ms> <out.jsonl>
            let samples = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(60);
            let interval = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(1000);
            let out = args.get(3).cloned().unwrap_or_else(|| "pm-dump.jsonl".into());
            benchd::win_pawnio::pm_dump(samples, interval, std::path::Path::new(&out)).map(|s| print!("{s}"))
        }
        #[cfg(windows)]
        Some("sio-probe") => {
            // read-only bring-up check of the PawnIO LpcIO (Super I/O) path
            print!("{}", benchd::win_lpcio::probe_report());
            Ok(())
        }
        Some("version") | Some("--version") | Some("-V") => {
            println!("benchd {}", benchd::VERSION);
            Ok(())
        }
        Some("help") | Some("--help") | Some("-h") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    };
    match code {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("benchd: {e}");
            ExitCode::from(1)
        }
    }
}

/// Minimal flag reader: `--name value` pairs and bare switches, in any order.
struct Flags {
    args: Vec<String>,
}

impl Flags {
    fn value(&self, name: &str) -> Result<Option<String>, String> {
        match self.args.iter().position(|a| a == name) {
            None => Ok(None),
            Some(i) => self.args.get(i + 1).cloned().map(Some).ok_or_else(|| format!("{name} needs a value")),
        }
    }
    fn values(&self, name: &str) -> Result<Vec<String>, String> {
        let mut out = vec![];
        let mut i = 0;
        while i < self.args.len() {
            if self.args[i] == name {
                out.push(self.args.get(i + 1).cloned().ok_or_else(|| format!("{name} needs a value"))?);
                i += 1;
            }
            i += 1;
        }
        Ok(out)
    }
    fn switch(&self, name: &str) -> bool {
        self.args.iter().any(|a| a == name)
    }
    fn number(&self, name: &str) -> Result<Option<u64>, String> {
        self.value(name)?.map(|v| v.parse::<u64>().map_err(|_| format!("{name} needs a whole number, got {v:?}"))).transpose()
    }
    /// Reject anything that is not a known flag, so a typo is an error and not a silently ignored option.
    fn check_known(&self, with_value: &[&str], switches: &[&str]) -> Result<(), String> {
        let mut i = 0;
        while i < self.args.len() {
            let a = self.args[i].as_str();
            if with_value.contains(&a) {
                i += 2;
            } else if switches.contains(&a) {
                i += 1;
            } else {
                return Err(format!("unknown option {a:?}\n\n{USAGE}"));
            }
        }
        Ok(())
    }
}

fn cmd_run(args: &[String]) -> Result<(), String> {
    let f = Flags { args: args.to_vec() };
    f.check_known(
        &[
            "--pipe-name", "--socket", "--data-dir", "--bridge", "--bridge-exe", "--bridge-arg", "--bridge-timeout-ms", "--owner-sid",
            "--fake-events-ms", "--fake-run-secs", "--poll-ms", "--stats-persist-secs", "--watchdog-secs", "--layouts-dir", "--nvram-file",
            "--bench-tick-ms", "--corecycler-dir", "--cinebench-r23-exe", "--status-ms",
        ],
        &["--console", "--fake", "--fake-bench", "--bench-no-load", "--exit-on-stdin-eof"],
    )?;
    if !f.switch("--console") {
        return Err("`run` needs --console. The service is started by Windows (`benchd service`); see `benchd install`.".into());
    }
    let data_dir = f.value("--data-dir")?.map(DataDir::new).unwrap_or_else(DataDir::default_for_os);
    let endpoint = match (f.value("--pipe-name")?, f.value("--socket")?) {
        (Some(_), Some(_)) => return Err("give --pipe-name or --socket, not both".into()),
        (Some(n), None) => Endpoint::Pipe(n),
        (None, Some(p)) => Endpoint::Unix(PathBuf::from(p)),
        (None, None) => Endpoint::default_for_os(),
    };
    let mut o = RunOptions::new(data_dir, endpoint);
    o.fake = f.switch("--fake");
    o.fake_bench = f.switch("--fake-bench");
    if o.fake_bench && o.fake {
        return Err("--fake-bench is for a real run; --fake already uses the stand-in bench runner".into());
    }
    o.bench_no_load = f.switch("--bench-no-load");
    o.bench_tick_ms = f.number("--bench-tick-ms")?;
    if o.fake && (o.bench_no_load || o.bench_tick_ms.is_some()) {
        return Err("--bench-no-load and --bench-tick-ms are for a real run; --fake already uses the stand-in bench runner".into());
    }
    if o.fake_bench && (o.bench_no_load || o.bench_tick_ms.is_some()) {
        return Err("--bench-no-load and --bench-tick-ms configure the real bench runner; --fake-bench replaces it".into());
    }
    o.corecycler_dir = f.value("--corecycler-dir")?.map(PathBuf::from);
    o.cinebench_r23_exe = f.value("--cinebench-r23-exe")?.map(PathBuf::from);
    o.layouts_dir = f.value("--layouts-dir")?.map(PathBuf::from);
    o.nvram_file = f.value("--nvram-file")?.map(PathBuf::from);
    o.bridge_exe = match (f.value("--bridge-exe")?, f.value("--bridge")?) {
        (Some(_), Some(_)) => return Err("give --bridge or --bridge-exe, not both".into()),
        (a, b) => a.or(b).map(PathBuf::from),
    };
    o.bridge_args = f.values("--bridge-arg")?;
    o.bridge_request_timeout_ms = f.number("--bridge-timeout-ms")?;
    o.owner_sid = f.value("--owner-sid")?;
    o.fake_events_ms = f.number("--fake-events-ms")?;
    if let Some(s) = f.number("--fake-run-secs")? {
        o.fake_run_secs = s;
    }
    o.poll_ms = f.number("--poll-ms")?;
    o.stats_persist_secs = f.number("--stats-persist-secs")?;
    o.watchdog_secs = f.number("--watchdog-secs")?;
    o.status_ms = f.number("--status-ms")?;
    o.allow_current_user = true;
    o.print_ready = true;
    let exit_on_eof = f.switch("--exit-on-stdin-eof");

    // Console log: stderr, and a file in the data folder when it is writable.
    let _ = o.data_dir.ensure();
    util::init_log(Some(&o.data_dir.log_file()), true);

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| format!("cannot start the async runtime: {e}"))?;
    rt.block_on(async move {
        let stop = async move {
            let ctrl_c = tokio::signal::ctrl_c();
            let eof = async {
                if exit_on_eof {
                    use tokio::io::AsyncReadExt;
                    let mut sink = [0u8; 256];
                    let mut stdin = tokio::io::stdin();
                    while matches!(stdin.read(&mut sink).await, Ok(n) if n > 0) {}
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! { _ = ctrl_c => {}, _ = eof => {} }
        };
        run_daemon(o, stop).await
    })
}

/// `benchd import-ledger <dir>`: the one-time import of the two old JSON ledgers (see cb-ledger's importer).
fn cmd_import_ledger(args: &[String]) -> Result<(), String> {
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")) else {
        return Err(format!("import-ledger needs the ledger-export folder\n\n{USAGE}"));
    };
    let f = Flags { args: args[1..].to_vec() };
    f.check_known(&["--data-dir", "--db", "--utc-offset", "--day1"], &[])?;
    let data_dir = f.value("--data-dir")?.map(DataDir::new).unwrap_or_else(DataDir::default_for_os);
    let db = f.value("--db")?.map(PathBuf::from).unwrap_or_else(|| data_dir.ledger_db());
    let mut opts = cb_ledger::import::ImportOptions::default();
    if let Some(o) = f.value("--utc-offset")? {
        opts.utc_offset = util::parse_utc_offset(&o).ok_or_else(|| format!("--utc-offset needs a value like +07:00, got {o:?}"))?;
    }
    if let Some(d) = f.value("--day1")? {
        opts.day1 = chrono::NaiveDate::parse_from_str(&d, "%Y-%m-%d").map_err(|_| format!("--day1 needs YYYY-MM-DD, got {d:?}"))?;
    }
    let report = import_ledger(&db, std::path::Path::new(dir), &opts)?;
    eprintln!("ledger: {}", db.display());
    println!("{}", serde_json::to_string_pretty(&report).map_err(|e| format!("cannot print the report: {e}"))?);
    Ok(())
}

#[cfg(windows)]
fn cmd_service() -> Result<(), String> {
    benchd::service::run_as_service()
}
#[cfg(not(windows))]
fn cmd_service() -> Result<(), String> {
    Err("`service` is the Windows Service Control Manager entry. On Linux systemd runs `benchd run --console`; see packaging/linux/curve-bench.service".into())
}

#[cfg(windows)]
fn cmd_install(args: &[String]) -> Result<(), String> {
    let f = Flags { args: args.to_vec() };
    f.check_known(&["--owner-sid"], &["--dry-run", "--no-start"])?;
    benchd::service::install(&benchd::service::InstallOptions { owner_sid: f.value("--owner-sid")?, dry_run: f.switch("--dry-run"), no_start: f.switch("--no-start") })
}
#[cfg(not(windows))]
fn cmd_install(_args: &[String]) -> Result<(), String> {
    Err("`install` registers the Windows service. On Linux use the systemd unit in packaging/linux/".into())
}

#[cfg(windows)]
fn cmd_uninstall(args: &[String]) -> Result<(), String> {
    let f = Flags { args: args.to_vec() };
    f.check_known(&[], &["--dry-run"])?;
    benchd::service::uninstall(f.switch("--dry-run"))
}
#[cfg(not(windows))]
fn cmd_uninstall(_args: &[String]) -> Result<(), String> {
    Err("`uninstall` removes the Windows service. On Linux use systemctl and your package manager".into())
}

/// `benchd llm-bench`: the LLM bench from the command line (docs/LLM-BENCH.md). Runs as any user; no service needed.
fn cmd_llm_bench(args: &[String]) -> Result<(), String> {
    use benchd::llmbench::{self as lb, Params};
    let f = Flags { args: args.to_vec() };
    let json_out = f.switch("--json");
    let mut say = |m: &str| {
        if !json_out {
            eprintln!("  {m}")
        }
    };
    let num = |name: &str, v: Option<String>, d: usize| -> Result<usize, String> {
        v.map(|x| x.parse().map_err(|_| format!("{name} needs a number"))).transpose().map(|o| o.unwrap_or(d))
    };
    let d = Params::default();
    let p = Params {
        runs: num("--runs", f.value("--runs")?, d.runs)?.max(1),
        prefill_tokens: num("--prefill-tokens", f.value("--prefill-tokens")?, d.prefill_tokens)?,
        decode_tokens: num("--decode-tokens", f.value("--decode-tokens")?, d.decode_tokens)?,
    };
    let o = lb::RunOpts {
        mode: f.value("--mode")?,
        url: f.value("--url")?,
        model_name: f.value("--model-name")?,
        model: f.value("--model")?.map(PathBuf::from),
        models_dir: f.value("--models-dir")?.map(PathBuf::from),
        server: f.value("--server")?.map(PathBuf::from),
        download: f.switch("--download"),
        params: p.clone(),
    };
    let results = lb::run(&o, &mut say)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "llm_bench": results })).unwrap());
        return Ok(());
    }
    println!();
    println!("{:<8} {:>16} {:>12} {:>16} {:>10} {:>12} {:>11} {:>6} {:>12}", "target", "prefill tok/s", "TTFT ms", "decode tok/s", "watts", "tok/s/W", "eff. GiB/s", "MBU", "kWh/1M tok");
    for r in &results {
        let name = r.get("mode").and_then(|v| v.as_str()).unwrap_or("linked");
        let cell = |k: &str, dp: usize| -> String {
            let m = r.pointer(&format!("/result/{k}/median")).and_then(|v| v.as_f64());
            let sp = r.pointer(&format!("/result/{k}/spread_pct")).and_then(|v| v.as_f64());
            m.map_or("-".to_string(), |v| format!("{v:.dp$}{}", sp.map_or(String::new(), |s| format!(" ±{:.0}%", s / 2.0))))
        };
        let gbs = r.pointer("/result/decode_gibs_est").and_then(|v| v.as_f64()).map_or("-".to_string(), |g| format!("{g:.1}"));
        let mbu = r.pointer("/result/mbu_pct_est").and_then(|v| v.as_f64()).map_or("-".to_string(), |m| format!("{m:.0}%"));
        println!("{:<8} {:>16} {:>12} {:>16} {:>10} {:>12} {:>11} {:>6} {:>12}", name, cell("prefill_tps", 0), cell("ttft_ms", 0), cell("decode_tps", 1), cell("decode_power_w", 0), cell("decode_tps_per_w", 2), gbs, mbu, cell("decode_kwh_per_mtok", 3));
    }
    if let Some(price) = f.value("--price-kwh")?.map(|v| v.parse::<f64>().map_err(|_| "--price-kwh needs a number")).transpose()? {
        println!("\nelectricity cost per 1M tokens at {price}/kWh (GPU board or CPU package energy only):");
        println!("{:<8} {:>12} {:>14} {:>12}", "target", "input", "cached input", "output");
        for r in &results {
            let name = r.get("mode").and_then(|v| v.as_str()).unwrap_or("linked");
            let d = |k: &str| r.pointer(&format!("/result/energy_kwh_per_mtok/{k}/median")).and_then(|v| v.as_f64()).map_or("-".to_string(), |kwh| format!("{:.4}", kwh * price));
            println!("{:<8} {:>12} {:>14} {:>12}", name, d("input"), d("cached_input"), d("output"));
        }
    }
    let what = if results.iter().any(|r| r["target"] == "linked") {
        "linked server: its own model, comparable only with itself".to_string()
    } else {
        let models: Vec<&str> = results.iter().filter_map(|r| r.get("model").and_then(|m| m.as_str())).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        format!("bench set {} ({})", lb::BENCH_SET, models.join(", "))
    };
    println!("\nmedian of {} runs (± = half the min-max spread); {what}.", p.runs);
    Ok(())
}
