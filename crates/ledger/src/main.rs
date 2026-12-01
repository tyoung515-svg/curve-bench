//! `cb-ledger`: inspect and import the Curve Bench ledger.
//!
//!   cb-ledger import <dir> [--db PATH] [--utc-offset +07:00] [--day1 YYYY-MM-DD]
//!   cb-ledger query [--kind run|event|profile] [--profile NAME] [--limit N] [--oldest-first] [--db PATH]
//!   cb-ledger count [--db PATH]
//!   cb-ledger timeline [--db PATH]
//!   cb-ledger retag <run-id> <profile> --reason TEXT --db PATH
//!   cb-ledger path
//!
//! `retag` appends a correction row (`kind: "event"`, `data.correction: "retag"`); the run row is never changed. It needs an
//! explicit `--db` so a correction is never written to the default ledger by accident.
//!
//! `<dir>` is the folder holding `old/runs`, `old/profiles` and `public/data/users/me/tune.json` (both
//! exports are read together so profiles described twice are merged). The default database is
//! `%ProgramData%\CurveBench\ledger.db`. Output is JSON on stdout; the import report is JSON too.

use cb_ledger::import::{import_dir, ImportOptions};
use cb_ledger::{default_path, Ledger, Query};
use chrono::{FixedOffset, NaiveDate};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!(
        "usage: cb-ledger import <dir> [--db PATH] [--utc-offset +07:00] [--day1 YYYY-MM-DD]\n       cb-ledger query [--kind K] [--profile P] [--limit N] [--oldest-first] [--db PATH]\n       cb-ledger count [--db PATH]\n       cb-ledger path"
    );
    std::process::exit(2)
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("cb-ledger: {msg}");
    std::process::exit(1)
}

fn parse_offset(s: &str) -> Option<FixedOffset> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
    FixedOffset::east_opt(sign * (h.parse::<i32>().ok()? * 3600 + m.parse::<i32>().ok()? * 60))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        usage()
    };
    let mut db: Option<PathBuf> = None;
    let mut reason: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut opts = ImportOptions::default();
    let mut q = Query::default();
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].clone();
        let val = |i: &mut usize| -> String {
            *i += 1;
            args.get(*i).cloned().unwrap_or_else(|| usage())
        };
        match flag.as_str() {
            "--db" => db = Some(PathBuf::from(val(&mut i))),
            "--utc-offset" => {
                opts.utc_offset = parse_offset(&val(&mut i)).unwrap_or_else(|| usage())
            }
            "--day1" => {
                opts.day1 =
                    NaiveDate::parse_from_str(&val(&mut i), "%Y-%m-%d").unwrap_or_else(|_| usage())
            }
            "--kind" => q.kind = Some(val(&mut i)),
            "--profile" => q.profile = Some(val(&mut i)),
            "--limit" => q.limit = Some(val(&mut i).parse().unwrap_or_else(|_| usage())),
            "--oldest-first" => q.oldest_first = true,
            "--reason" => reason = Some(val(&mut i)),
            s if s.starts_with("--") => usage(),
            _ => positional.push(flag),
        }
        i += 1;
    }
    let explicit_db = db.is_some();
    let path = db.unwrap_or_else(default_path);
    match cmd {
        "path" => println!("{}", path.display()),
        "import" => {
            let [dir] = positional.as_slice() else {
                usage()
            };
            let mut l = Ledger::open(&path).unwrap_or_else(|e| fail(e));
            let rep =
                import_dir(&mut l, std::path::Path::new(dir), &opts).unwrap_or_else(|e| fail(e));
            println!(
                "{}",
                serde_json::to_string_pretty(&rep).expect("report serialises")
            );
        }
        "query" => {
            let l = Ledger::open(&path).unwrap_or_else(|e| fail(e));
            let rows = l.query(&q).unwrap_or_else(|e| fail(e));
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "rows": rows }))
                    .expect("rows serialise")
            );
        }
        "count" => {
            let l = Ledger::open(&path).unwrap_or_else(|e| fail(e));
            let c = |k: Option<&str>| l.count(k).unwrap_or_else(|e| fail(e));
            println!(
                "{}",
                serde_json::json!({ "total": c(None), "run": c(Some("run")), "event": c(Some("event")), "profile": c(Some("profile")) })
            );
        }
        "timeline" => {
            let l = Ledger::open(&path).unwrap_or_else(|e| fail(e));
            let fmt = |v: Vec<(chrono::DateTime<chrono::Utc>, String)>| -> Vec<serde_json::Value> {
                v.into_iter().map(|(t, n)| serde_json::json!({"at": t.to_rfc3339(), "name": n})).collect()
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "cpu": fmt(l.profile_timeline().unwrap_or_else(|e| fail(e))),
                    "memory": fmt(l.memory_timeline().unwrap_or_else(|e| fail(e))),
                    "retags": l.retags().unwrap_or_else(|e| fail(e)),
                }))
                .expect("timeline serialises")
            );
        }
        "retag" => {
            let [target, to] = positional.as_slice() else {
                usage()
            };
            if !explicit_db {
                fail("retag writes a correction row: pass --db PATH explicitly");
            }
            let Some(reason) = reason else { usage() };
            let mut l = Ledger::open(&path).unwrap_or_else(|e| fail(e));
            let now = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
            let id = l.retag_run(target, to, &reason, &now).unwrap_or_else(|e| fail(e));
            println!("{}", serde_json::json!({ "appended": id }));
        }
        _ => usage(),
    }
}
