//! The recipe engine: launch an external tool, watch its log, decide pass or fail.
//!
//! * Only log text written AFTER the launch counts. Files that already match `done.log_glob` are snapshotted first;
//!   a pre-existing file is read from where it ended (append) or from the start (rewritten), so a stale
//!   "CoreCycler finished!" from last week can never pass today's run.
//! * Lines are examined in order. A `fail.patterns` match before the `done.pattern` line fails the run at once (the
//!   tool is killed). After the done line, fail patterns are ignored.
//! * `fail.whea` / `fail.unclean_shutdown` ask the `Events` backend every few seconds, and once more before a pass.
//! * The run ends at the tool's exit, at `timeout_min`, or on stop. In every case the whole process tree is killed.
//! * `result.pattern` matches are collected (capture group 1 when present, else the whole match).

use crate::backends::{ChildProcess, Events};
use crate::builtin::Finish;
use crate::config::BenchConfig;
use crate::progress::{Reporter, RunTap};
use crate::recipe::{compile_recipe, Compiled};
use crate::util::StopFlag;
use cb_types::{Event, EventKind, Recipe, RunState};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

pub struct RecipeEnv {
    pub cfg: Arc<BenchConfig>,
    pub spawner: Arc<dyn crate::backends::Spawner>,
    pub events: Arc<dyn Events>,
}

// ---------------------------------------------------------------------------------------------------------------------
// Log watching

struct Baseline {
    len: u64,
    mtime: Option<SystemTime>,
    prefix: Vec<u8>,
}

struct Tail {
    offset: u64,
    carry: Vec<u8>,
}

pub struct LogWatcher {
    pattern: String,
    baseline: HashMap<PathBuf, Baseline>,
    tails: HashMap<PathBuf, Tail>,
}

const PREFIX_BYTES: usize = 256;

fn read_prefix(path: &Path, n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    match std::fs::File::open(path).and_then(|mut f| f.read(&mut buf)) {
        Ok(k) => {
            buf.truncate(k);
            buf
        }
        Err(_) => Vec::new(),
    }
}

fn matches(pattern: &str) -> Vec<PathBuf> {
    // glob wants forward slashes on every platform we support; Windows accepts them in paths
    let p = if cfg!(windows) { pattern.replace('\\', "/") } else { pattern.to_string() };
    match glob::glob(&p) {
        Ok(it) => it.flatten().filter(|p| p.is_file()).collect(),
        Err(_) => Vec::new(),
    }
}

impl LogWatcher {
    /// Snapshot what already matches. Call BEFORE launching the tool.
    pub fn new(pattern: String) -> Self {
        let mut baseline = HashMap::new();
        for p in matches(&pattern) {
            if let Ok(m) = std::fs::metadata(&p) {
                baseline.insert(p.clone(), Baseline { len: m.len(), mtime: m.modified().ok(), prefix: read_prefix(&p, PREFIX_BYTES) });
            }
        }
        LogWatcher { pattern, baseline, tails: HashMap::new() }
    }

    /// New complete lines since the last call (plus the unterminated last line when `flush`).
    pub fn poll(&mut self, flush: bool) -> Vec<(PathBuf, String)> {
        let mut out = Vec::new();
        let mut paths = matches(&self.pattern);
        paths.sort();
        for p in paths {
            let Ok(meta) = std::fs::metadata(&p) else { continue };
            let len = meta.len();
            if !self.tails.contains_key(&p) {
                let start = match self.baseline.get(&p) {
                    None => 0,
                    Some(b) => {
                        if b.len == len && b.mtime == meta.modified().ok() {
                            continue; // untouched since before the launch
                        }
                        let now_prefix = read_prefix(&p, b.prefix.len());
                        if len >= b.len && now_prefix == b.prefix {
                            b.len // appended to
                        } else {
                            0 // rewritten
                        }
                    }
                };
                self.tails.insert(p.clone(), Tail { offset: start, carry: Vec::new() });
            }
            let tail = self.tails.get_mut(&p).unwrap();
            if len < tail.offset {
                tail.offset = 0;
                tail.carry.clear();
            }
            if len > tail.offset {
                let mut f = match std::fs::File::open(&p) {
                    Ok(f) => f,
                    Err(_) => continue,
                };
                if f.seek(SeekFrom::Start(tail.offset)).is_err() {
                    continue;
                }
                let mut buf = Vec::new();
                if f.take(len - tail.offset).read_to_end(&mut buf).is_err() {
                    continue;
                }
                tail.offset += buf.len() as u64;
                tail.carry.extend_from_slice(&buf);
            }
            while let Some(i) = tail.carry.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = tail.carry.drain(..=i).collect();
                out.push((p.clone(), decode_line(&line)));
            }
            if flush && !tail.carry.is_empty() {
                let line = std::mem::take(&mut tail.carry);
                out.push((p.clone(), decode_line(&line)));
            }
        }
        out
    }

    pub fn files_read(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tails.keys().map(|p| p.to_string_lossy().to_string()).collect();
        v.sort();
        v
    }
}

fn decode_line(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    s.trim_start_matches('\u{feff}').trim_end_matches(['\r', '\n']).to_string()
}

/// A log line shortened for the progress crumb: control characters and ANSI escapes removed, 160 characters at most.
pub fn crumb_from_line(line: &str) -> String {
    let mut s = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // skip ESC [ ... letter
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if !c.is_control() {
            s.push(c);
        }
    }
    let t = s.trim();
    if t.chars().count() > 160 {
        t.chars().take(160).collect::<String>() + "..."
    } else {
        t.to_string()
    }
}

// -------------------------------------------------------------------------------------------------------------------
// Line scanning

/// What the log lines seen so far say. Rules: lines are examined in order; a `fail` pattern before the `done` line
/// fails the run; after the `done` line, fail patterns are ignored; `result` matches are collected throughout.
#[derive(Default, Debug)]
pub struct Scan {
    pub done_line: Option<String>,
    pub fail_line: Option<String>,
    pub matches: Vec<String>,
    pub last_line: String,
}

pub fn scan_line(c: &Compiled, s: &mut Scan, line: &str) {
    if !line.trim().is_empty() {
        s.last_line = line.to_string();
    }
    if s.done_line.is_none() {
        if c.fail.iter().any(|r| r.is_match(line)) {
            s.fail_line = Some(line.to_string());
            return;
        }
        if c.done.as_ref().map(|r| r.is_match(line)).unwrap_or(false) {
            s.done_line = Some(line.to_string());
        }
    }
    if let Some(r) = &c.result {
        if let Some(m) = r.captures(line) {
            s.matches.push(m.get(1).or_else(|| m.get(0)).map(|x| x.as_str().to_string()).unwrap_or_default());
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Engine

enum End {
    Done,
    Fail { reason: &'static str, detail: String },
    Stopped,
    Timeout,
}

pub fn resolve_glob(cwd: &Path, glob: &str) -> String {
    let g = Path::new(glob);
    if g.is_absolute() || glob.starts_with('/') || glob.starts_with('\\') {
        glob.to_string()
    } else {
        // glob metacharacters in the cwd itself ([ ] * ?) would be read as patterns: escape them
        let base = glob::Pattern::escape(&cwd.to_string_lossy().replace('\\', "/"));
        format!("{}/{}", base.trim_end_matches('/'), glob)
    }
}

fn whea_or_shutdown(events: &[Event], c: &Compiled) -> Option<(&'static str, String, Vec<Event>)> {
    let whea: Vec<Event> = events.iter().filter(|e| c.whea && matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal)).cloned().collect();
    if !whea.is_empty() {
        let d = whea.iter().map(|e| e.title.clone()).collect::<Vec<_>>().join("; ");
        return Some(("whea", d, whea));
    }
    let unclean: Vec<Event> = events.iter().filter(|e| c.unclean_shutdown && e.kind == EventKind::UncleanShutdown).cloned().collect();
    if !unclean.is_empty() {
        return Some(("unclean_shutdown", unclean[0].title.clone(), unclean));
    }
    None
}

pub fn execute(env: &RecipeEnv, reporter: &Arc<Reporter>, stop: &StopFlag, recipe: &Recipe) -> Finish {
    execute_tap(env, &**reporter, stop, recipe)
}

/// [`execute`] for any watcher of the run (the overnight soak runs one recipe over and over, each time through its own tap).
pub fn execute_tap(env: &RecipeEnv, reporter: &dyn RunTap, stop: &StopFlag, recipe: &Recipe) -> Finish {
    let early = |reason: &str, msg: String| Finish {
        state: RunState::Failed,
        pct: None,
        crumb: msg.clone(),
        result: json!({"recipe": recipe.id, "tool": recipe.tool, "outcome": "not_started", "reason": reason, "message": msg}),
    };
    let c: Compiled = match compile_recipe(recipe) {
        Ok(c) => c,
        Err(e) => return early("invalid_recipe", e.to_string()),
    };
    let cwd = PathBuf::from(&recipe.launch.cwd);
    if !cwd.is_dir() {
        return early("cwd_missing", format!("working directory {} does not exist", recipe.launch.cwd));
    }
    let timeout = env.cfg.timeout_unit * recipe.timeout_min;
    let grace = env.cfg.poll * 10;
    let mut watcher = c.log_glob.as_deref().map(|g| LogWatcher::new(resolve_glob(&cwd, g)));
    let started_ts = reporter.started();

    let t0 = Instant::now();
    let mut child: Box<dyn ChildProcess> = match env.spawner.spawn(&recipe.launch) {
        Ok(ch) => ch,
        Err(e) => return early("spawn_failed", format!("could not start {}: {e}", recipe.launch.exe)),
    };
    reporter.set_pid(child.id());
    let pid = child.id();

    let mut scan = Scan::default();
    let mut matched_line: Option<String> = None;
    let mut done_at: Option<Instant> = None;
    let mut exit_code: Option<i32> = None;
    let mut events_found: Vec<Event> = Vec::new();
    let mut last_events: Option<Instant> = None;

    let end = loop {
        if stop.is_set() {
            break End::Stopped;
        }
        let exited = child.try_wait().ok().flatten();
        let mut fail_line: Option<String> = None;
        if let Some(w) = watcher.as_mut() {
            for (_, line) in w.poll(exited.is_some()) {
                scan_line(&c, &mut scan, &line);
                if scan.fail_line.is_some() {
                    fail_line = scan.fail_line.clone();
                    break;
                }
            }
        }
        let done_hit = scan.done_line.is_some();
        if matched_line.is_none() {
            matched_line = scan.done_line.clone();
        }
        if let Some(l) = fail_line {
            matched_line = Some(l.clone());
            break End::Fail { reason: "fail_pattern", detail: l };
        }
        if done_hit && done_at.is_none() {
            done_at = Some(Instant::now());
        }
        if (c.whea || c.unclean_shutdown) && (last_events.map(|t| t.elapsed() >= env.cfg.events_poll).unwrap_or(true) || exited.is_some()) {
            last_events = Some(Instant::now());
            let evs = env.events.events_since(&started_ts);
            if let Some((reason, detail, found)) = whea_or_shutdown(&evs, &c) {
                events_found = found;
                break End::Fail { reason, detail };
            }
        }
        if let Some(code) = exited {
            exit_code = Some(code);
            if done_hit || (watcher.is_none() && code == 0) {
                break End::Done;
            }
            if watcher.is_none() {
                break End::Fail { reason: "exit_code", detail: format!("exited with code {code}") };
            }
            break End::Fail { reason: "exited_without_done", detail: format!("the tool exited (code {code}) without writing the done pattern") };
        }
        if done_at.map(|t| t.elapsed() >= grace).unwrap_or(false) {
            break End::Done;
        }
        if t0.elapsed() >= timeout {
            break End::Timeout;
        }
        let pct = (t0.elapsed().as_secs_f64() / timeout.as_secs_f64().max(1e-9) * 100.0).min(99.0);
        let crumb = if scan.last_line.is_empty() { "running (no log output yet)".to_string() } else { crumb_from_line(&scan.last_line) };
        reporter.update(pct, crumb);
        if stop.sleep(env.cfg.poll) {
            break End::Stopped;
        }
    };

    // whatever happened, nothing the tool started may keep running
    let kill_error = child.kill_tree().err().map(|e| e.to_string());

    // a pass still needs a clean event log
    let mut end = end;
    if matches!(end, End::Done) && (c.whea || c.unclean_shutdown) {
        let evs = env.events.events_since(&started_ts);
        if let Some((reason, detail, found)) = whea_or_shutdown(&evs, &c) {
            events_found = found;
            end = End::Fail { reason, detail };
        }
    }

    let seconds = (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let matches_found = scan.matches.clone();
    let value = matches_found.last().and_then(|m| m.trim().replace(',', "").parse::<f64>().ok());
    let mut result = json!({
        "recipe": recipe.id, "tool": recipe.tool, "pid": pid, "seconds": seconds,
        "exit_code": exit_code, "matched_line": matched_line.as_deref().map(crumb_from_line),
        "matches": matches_found, "value": value,
        "log_files": watcher.as_ref().map(|w| w.files_read()).unwrap_or_default(),
        "whea": events_found.iter().filter(|e| matches!(e.kind, EventKind::WheaCorrected | EventKind::WheaFatal)).collect::<Vec<_>>(),
        "events": events_found,
        "kill_error": kill_error,
        "last_line": crumb_from_line(&scan.last_line),
    });
    match end {
        End::Done => {
            result["outcome"] = json!("finished");
            result["reason"] = json!("none");
            Finish { state: RunState::Passed, pct: Some(100.0), crumb: value.map(|v| format!("finished, result {v}")).unwrap_or_else(|| "finished".into()), result }
        }
        End::Fail { reason, detail } => {
            result["outcome"] = json!("failed");
            result["reason"] = json!(reason);
            result["detail"] = json!(crumb_from_line(&detail));
            Finish { state: RunState::Failed, pct: None, crumb: format!("failed: {}", crumb_from_line(&detail)), result }
        }
        End::Timeout => {
            result["outcome"] = json!("failed");
            result["reason"] = json!("timeout");
            result["detail"] = json!(format!("no result after {} min", recipe.timeout_min));
            Finish { state: RunState::Failed, pct: None, crumb: format!("timed out after {} min", recipe.timeout_min), result }
        }
        End::Stopped => {
            result["outcome"] = json!("stopped");
            result["reason"] = json!("stopped");
            Finish { state: RunState::Stopped, pct: None, crumb: "stopped".into(), result }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn crumb_text_is_clean_and_short() {
        assert_eq!(crumb_from_line("\u{1b}[35mERROR: There has been an error\u{1b}[0m\r"), "ERROR: There has been an error");
        let long = "x".repeat(300);
        assert_eq!(crumb_from_line(&long).chars().count(), 163);
        assert_eq!(crumb_from_line("tab\there"), "tabhere");
    }

    #[test]
    fn watcher_ignores_old_content_follows_appends_and_rereads_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.log");
        std::fs::write(&old, "CoreCycler finished!\nold line\n").unwrap();
        let app = dir.path().join("appended.log");
        std::fs::write(&app, "A start of a file that already exists with some length to compare against\n").unwrap();
        let rew = dir.path().join("rewritten.log");
        std::fs::write(&rew, "CB 100.00 (0.00)\n").unwrap();

        let pat = format!("{}/*.log", dir.path().to_string_lossy().replace('\\', "/"));
        let mut w = LogWatcher::new(pat);
        assert!(w.poll(false).is_empty(), "nothing is new yet");

        // a new file, an append, a rewrite
        let new = dir.path().join("new.log");
        std::fs::write(&new, "line one\nline two\npartial").unwrap();
        let mut f = std::fs::OpenOptions::new().append(true).open(&app).unwrap();
        f.write_all(b"appended line\n").unwrap();
        drop(f);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&rew, "CB 200.00 (0.00)\nsecond\n").unwrap();

        let lines: Vec<String> = w.poll(false).into_iter().map(|(_, l)| l).collect();
        assert!(lines.contains(&"line one".to_string()) && lines.contains(&"line two".to_string()));
        assert!(!lines.contains(&"partial".to_string()), "unterminated last line waits");
        assert!(lines.contains(&"appended line".to_string()));
        assert!(!lines.iter().any(|l| l.starts_with("A start")), "old part of an appended file is not re-read");
        assert!(lines.contains(&"CB 200.00 (0.00)".to_string()) && lines.contains(&"second".to_string()), "rewritten file is read from the start");
        assert!(!lines.contains(&"CoreCycler finished!".to_string()), "stale done line ignored");

        // finish the partial line
        let mut f = std::fs::OpenOptions::new().append(true).open(&new).unwrap();
        f.write_all(b" done\n").unwrap();
        drop(f);
        let lines: Vec<String> = w.poll(false).into_iter().map(|(_, l)| l).collect();
        assert_eq!(lines, vec!["partial done"]);
        // flush returns an unterminated tail
        let mut f = std::fs::OpenOptions::new().append(true).open(&new).unwrap();
        f.write_all(b"tail with no newline").unwrap();
        drop(f);
        assert!(w.poll(false).is_empty());
        assert_eq!(w.poll(true).into_iter().map(|(_, l)| l).collect::<Vec<_>>(), vec!["tail with no newline"]);
    }

    fn scan_file(path: &std::path::Path, c: &Compiled) -> Scan {
        let mut s = Scan::default();
        let bytes = std::fs::read(path).unwrap();
        for line in String::from_utf8_lossy(&bytes).lines() {
            scan_line(c, &mut s, line);
            if s.fail_line.is_some() {
                break;
            }
        }
        s
    }


    #[test]
    fn shipped_corecycler_recipe_against_the_real_logs_when_available() {
        let Ok(dir) = std::env::var("CB_CORECYCLER_LOGS") else {
            eprintln!("skipped: CB_CORECYCLER_LOGS is not set");
            return;
        };
        let dir = std::path::Path::new(&dir);
        if !dir.is_dir() {
            eprintln!("skipped: no CoreCycler logs (set CB_CORECYCLER_LOGS)");
            return;
        }
        let c = compile_recipe(&crate::shipped::corecycler(Path::new("C:/x"))).unwrap();
        // the two completed runs (C6 evening, C7): done line found, nothing matched as a failure
        for name in ["CoreCycler_2026-11-29_20-58-33_YCRUNCHER_AUTO.log", "CoreCycler_2026-11-30_11-58-31_YCRUNCHER_AUTO.log"] {
            let s = scan_file(&dir.join(name), &c);
            assert!(s.fail_line.is_none(), "{name}: {:?}", s.fail_line);
            assert!(s.done_line.as_deref().unwrap().ends_with("CoreCycler finished!"), "{name}");
        }
        // runs that were cut short: no done line, so a tool that exits like that is "exited without done"
        for name in ["CoreCycler_2026-11-29_19-31-25.log", "CoreCycler_2026-11-29_19-33-31_YCRUNCHER_AUTO.log", "CoreCycler_2026-11-29_19-34-15_YCRUNCHER_AUTO.log"] {
            let s = scan_file(&dir.join(name), &c);
            assert!(s.done_line.is_none() && s.fail_line.is_none(), "{name}");
        }
        // and the pattern does fire on what CoreCycler prints for a core error (script-corecycler.ps1 line 9963)
        let mut s = Scan::default();
        scan_line(&c, &mut s, "ERROR: There has been an error while running YCRUNCHER!");
        assert!(s.fail_line.is_some());
    }

    #[test]
    fn shipped_r23_recipe_against_the_real_console_capture_when_available() {
        let Ok(dir) = std::env::var("CB_R23_LOGS") else {
            eprintln!("skipped: CB_R23_LOGS is not set");
            return;
        };
        let p = std::path::Path::new(&dir).join("r23-C3-multi-p1.log");
        if !p.is_file() {
            eprintln!("skipped: no R23 capture log (set CB_R23_LOGS)");
            return;
        }
        let c = compile_recipe(&crate::shipped::cinebench_r23(Path::new("C:/R23/Cinebench.exe"), Path::new("C:/t/s.ps1"), Path::new("C:/t/o.log"))).unwrap();
        let s = scan_file(&p, &c);
        assert!(s.fail_line.is_none());
        assert_eq!(s.done_line.as_deref().map(str::trim_end), Some("CB 40396.70 (0.00)"));
        assert_eq!(s.matches, vec!["40396.70"], "exactly one score line");
    }

    #[test]
    fn fail_before_done_fails_and_fail_after_done_is_ignored() {
        let c = compile_recipe(&crate::shipped::corecycler(Path::new("C:/x"))).unwrap();
        let mut s = Scan::default();
        for l in ["Progress 1/16", "ERROR: core 3", "12:17:35 - CoreCycler finished!"] {
            scan_line(&c, &mut s, l);
            if s.fail_line.is_some() {
                break;
            }
        }
        assert_eq!(s.fail_line.as_deref(), Some("ERROR: core 3"));
        assert!(s.done_line.is_none(), "scanning stops at the failure");
        let mut s = Scan::default();
        for l in ["Progress 1/16", "12:17:35 - CoreCycler finished!", "ERROR: noise after the end"] {
            scan_line(&c, &mut s, l);
        }
        assert!(s.fail_line.is_none());
        assert!(s.done_line.is_some());
    }

    #[test]
    fn glob_resolution_and_bom() {
        let g = resolve_glob(Path::new("C:/tools/Core[1]"), "logs/CoreCycler_*.log");
        assert!(g.ends_with("/logs/CoreCycler_*.log"));
        assert!(g.contains("Core[[]1[]]"), "metacharacters in the cwd are escaped: {g}");
        // An absolute pattern is used as-is; what counts as absolute is the host OS's rule.
        #[cfg(windows)]
        assert_eq!(resolve_glob(Path::new("C:/x"), "C:/abs/*.log"), "C:/abs/*.log");
        #[cfg(unix)]
        assert_eq!(resolve_glob(Path::new("/x"), "/abs/*.log"), "/abs/*.log");
        assert_eq!(decode_line("\u{feff}CB 1\r\n".as_bytes()), "CB 1");
    }
}
