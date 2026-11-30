//! `cb-events`: dump contract Events from the Windows event log or from exported XML.
//!
//!   cb-events list [--hours N | --since RFC3339] [--profile NAME] [--catch-dir DIR] [--timeline]
//!   cb-events list --xml FILE [--xml FILE ...]       replay exported `wevtutil qe /f:xml` files
//!   cb-events watch [--profile NAME]                 print events as they arrive (Ctrl-C to stop)
//!
//! Read-only. Output is JSON (one array for `list`, one object per line for `watch`).

use cb_events::analyze::{analyze_records, AnalyzerConfig, ProfileTag};
use cb_events::crumb::{parse_catch_log_named, CrumbLog};
use cb_events::record::{parse_record, split_events};
use chrono::{DateTime, Duration, Utc};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!("usage: cb-events list [--hours N | --since RFC3339] [--profile NAME] [--catch-dir DIR] [--timeline] [--xml FILE]...\n       cb-events watch [--profile NAME]");
    std::process::exit(2)
}

fn load_crumbs(dir: &PathBuf, cfg: &AnalyzerConfig) -> Vec<CrumbLog> {
    let mut logs = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return logs;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with("catch-") || !(name.ends_with(".log") || name.ends_with(".txt")) {
            continue;
        }
        match std::fs::read_to_string(e.path())
            .map_err(|e| e.to_string())
            .and_then(|t| {
                parse_catch_log_named(&name, &t, cfg.utc_offset).map_err(|e| e.to_string())
            }) {
            Ok(l) => logs.push(l),
            Err(err) => eprintln!("skipping {name}: {err}"),
        }
    }
    logs
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        usage()
    };
    let mut hours: Option<f64> = None;
    let mut since: Option<DateTime<Utc>> = None;
    let mut profile: Option<String> = None;
    let mut catch_dir: Option<PathBuf> = None;
    let mut xml_files: Vec<PathBuf> = Vec::new();
    let mut timeline = false;
    let mut i = 1;
    while i < args.len() {
        let next = |i: &mut usize| -> String {
            *i += 1;
            args.get(*i).cloned().unwrap_or_else(|| usage())
        };
        match args[i].as_str() {
            "--hours" => hours = next(&mut i).parse().ok().or_else(|| usage()),
            "--since" => {
                since = DateTime::parse_from_rfc3339(&next(&mut i))
                    .ok()
                    .map(|t| t.with_timezone(&Utc))
                    .or_else(|| usage())
            }
            "--profile" => profile = Some(next(&mut i)),
            "--catch-dir" => catch_dir = Some(PathBuf::from(next(&mut i))),
            "--xml" => xml_files.push(PathBuf::from(next(&mut i))),
            "--timeline" => timeline = true,
            _ => usage(),
        }
        i += 1;
    }
    let mut cfg = AnalyzerConfig::default();
    if let Some(p) = profile {
        cfg.profile = ProfileTag::Fixed(p);
    }
    if let Some(d) = &catch_dir {
        cfg.crumbs = Some(load_crumbs(d, &cfg));
    }

    match cmd {
        "list" => {
            let since = since
                .or_else(|| hours.map(|h| Utc::now() - Duration::seconds((h * 3600.0) as i64)));
            let mut xmls: Vec<String> = Vec::new();
            if xml_files.is_empty() {
                #[cfg(windows)]
                {
                    use cb_events::LogSource;
                    match cb_events::winlog::WindowsLog::new().and_then(|mut w| w.query(since)) {
                        Ok(x) => xmls = x,
                        Err(e) => {
                            eprintln!("event log read failed: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    eprintln!("no Windows event log here; use --xml FILE");
                    std::process::exit(1);
                }
            } else {
                for f in &xml_files {
                    match std::fs::read_to_string(f) {
                        Ok(t) => xmls.extend(split_events(&t).into_iter().map(str::to_string)),
                        Err(e) => {
                            eprintln!("{}: {e}", f.display());
                            std::process::exit(1);
                        }
                    }
                }
            }
            let mut recs = Vec::new();
            let mut bad = 0;
            for x in &xmls {
                match parse_record(x) {
                    Ok(r) if since.is_none_or(|s| r.time >= s) => recs.push(r),
                    Ok(_) => {}
                    Err(_) => bad += 1,
                }
            }
            let a = analyze_records(cfg, recs);
            eprintln!(
                "{} records read, {} unparsable, {} events",
                a.records,
                bad,
                a.events.len()
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&a.events).expect("events serialise")
            );
            if timeline {
                for t in &a.timeline {
                    eprintln!("{}  {:?}  {}", t.time.to_rfc3339(), t.kind, t.text);
                }
            }
        }
        "watch" => {
            #[cfg(windows)]
            {
                use cb_events::Watcher;
                let src = match cb_events::winlog::WindowsLog::new() {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("cannot subscribe: {e}");
                        std::process::exit(1);
                    }
                };
                let mut w = Watcher::new(src, cfg);
                loop {
                    match w.step(std::time::Duration::from_secs(5), Utc::now()) {
                        Ok(evs) => {
                            for e in evs {
                                println!(
                                    "{}",
                                    serde_json::to_string(&e).expect("event serialises")
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("watch failed: {e}");
                            std::process::exit(1);
                        }
                    }
                }
            }
            #[cfg(not(windows))]
            {
                eprintln!("watch needs the Windows event log");
                std::process::exit(1);
            }
        }
        _ => usage(),
    }
}
