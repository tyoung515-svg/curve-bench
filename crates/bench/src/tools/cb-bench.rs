//! Read-only command line for looking at what the bench runner left behind. It starts no tests and no tools.
//!
//!   cb-bench report <crumb-log-dir> [N]   what `core-catch.ps1 -Report` printed: the last N (default 3) crumb logs,
//!                                         and for any that stopped mid-run, the last breadcrumbs
//!   cb-bench parse <crumb-log-file>       one log's summary
//!   cb-bench topology                     the core -> logical CPU map the per-core tests will pin to (read-only OS query)

use cb_bench::crumb::{self, CrumbLog, Outcome};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("report") => {
            let Some(dir) = args.get(1) else { return usage() };
            let n = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(3);
            match crumb::report(std::path::Path::new(dir), n) {
                Ok(reports) if reports.is_empty() => println!("No crumb logs yet"),
                Ok(reports) => {
                    for r in reports {
                        let s = &r.summary;
                        println!("{}  {} lines  {}", r.file, s.lines, if s.finished_cleanly() { "finished cleanly".to_string() } else { outcome_text(s.outcome).to_string() });
                        if !r.last_lines.is_empty() {
                            println!("  last breadcrumbs:");
                            for l in &r.last_lines {
                                println!("    {l}");
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("cannot read {dir}: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("parse") => {
            let Some(file) = args.get(1) else { return usage() };
            match CrumbLog::read(std::path::Path::new(file)) {
                Ok(log) => {
                    let s = log.summary();
                    println!("test={} profile={} outcome={:?} lines={} steps={} rounds={}/{} cores={} elapsed={:.1}s unparsed={}",
                        s.test, s.profile.as_deref().unwrap_or("-"), s.outcome, s.lines, s.steps, s.rounds_complete,
                        s.rounds_planned.map(|r| r.to_string()).unwrap_or_else(|| "-".into()), s.cores.len(), s.elapsed_secs, log.unparsed);
                    if let Some(l) = s.last_step {
                        println!("last step: round={:?} core={:?} phase={} sec={}", l.round, l.core, l.phase, l.sec);
                    }
                }
                Err(e) => {
                    eprintln!("cannot read {file}: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("topology") => match cb_bench::Topology::detect() {
            Ok(t) => {
                println!("{} cores, {} logical CPUs; default per-core order {:?}", t.core_count(), t.logical_count(), t.default_core_order());
                for (i, c) in t.cores.iter().enumerate() {
                    println!("  core {i}: logical CPUs {c:?}");
                }
            }
            Err(e) => {
                eprintln!("cannot read the CPU topology: {e}");
                std::process::exit(1);
            }
        },
        _ => usage(),
    }
}

fn outcome_text(o: Outcome) -> &'static str {
    match o {
        Outcome::Finished => "finished cleanly",
        Outcome::Stopped => "STOPPED by request",
        Outcome::Aborted => "ABORTED by the runner",
        Outcome::Interrupted => "STOPPED MID-RUN",
    }
}

fn usage() {
    eprintln!("usage: cb-bench report <crumb-log-dir> [N] | cb-bench parse <crumb-log-file> | cb-bench topology");
    std::process::exit(2);
}
