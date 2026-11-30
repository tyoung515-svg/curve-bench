//! Crumb logs: the write-through, line-per-second record a load test leaves on disk so that, after a freeze or an
//! unclean shutdown, the next boot knows which core and which step was running.
//!
//! The line format is the one `core-catch.ps1` wrote, so the logs that script left behind still parse:
//!
//! ```text
//! 20:21:44.194 START profile=C9 cores=8,9,10,11,12,13,14,15,0,1,2,3,4,5,6,7 rounds=12 sensors=True
//! 20:21:44.237 round=1 core=8 phase=full sec=1 vid=0.975 eff=11.364 tctl=50.75 vdd=1.1021
//! 20:22:19.774 round=1 complete   (written after the last core of a round)
//! 22:18:48.166  DONE all rounds finished, no freeze
//! ```
//!
//! Lines end in CRLF (as the PowerShell tool wrote them). A log with no DONE line was cut short: the last step line
//! is the thing that was running. New lines this crate adds (`STOPPED`, `ABORT`) never contain " DONE ", so a reader
//! that only looks for DONE still reports them as not finished cleanly.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------------------------------
// Writer

pub struct CrumbWriter {
    file: File,
    path: PathBuf,
}

impl CrumbWriter {
    /// Create `<dir>/<test>-<profile>-<yyyyMMdd-HHmmss>.log`, write-through. Fails if it already exists.
    pub fn create(dir: &Path, test: &str, profile: &str) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let name = format!("{}-{}-{}.log", sanitize(test), sanitize(profile), crate::util::file_stamp());
        Self::create_named(dir.join(name))
    }

    pub fn create_named(path: PathBuf) -> io::Result<Self> {
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_WRITE_THROUGH, as the original FileStream used
            o.custom_flags(0x8000_0000);
        }
        let file = o.open(&path)?;
        Ok(CrumbWriter { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write `HH:mm:ss.fff <text>\r\n` and flush it to the disk (FlushFileBuffers / fsync) before returning.
    pub fn line(&mut self, text: &str) -> io::Result<()> {
        let s = format!("{} {}\r\n", crate::util::crumb_clock(), text);
        self.file.write_all(s.as_bytes())?;
        self.file.sync_all()
    }
}

/// Keep file names safe: letters, digits, `.`, `_`, `-` only.
pub fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    if t.is_empty() {
        "X".into()
    } else {
        t
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Parser

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub round: Option<u32>,
    pub core: Option<u32>,
    pub phase: String,
    pub sec: u32,
    /// Everything else on the line: vid, eff, tctl, vdd, errs ...
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Start { test: String, profile: Option<String>, cores: Vec<u32>, rounds: Option<u32>, sensors: Option<bool> },
    Step(Step),
    RoundComplete { round: u32 },
    Done { text: String },
    Stopped { text: String },
    Abort { text: String },
    Note { text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// `HH:mm:ss.fff`
    pub time: String,
    pub entry: Entry,
}

/// `HH:mm:ss.fff` -> seconds since midnight.
fn clock_secs(t: &str) -> Option<f64> {
    let b = t.as_bytes();
    if b.len() != 12 || b[2] != b':' || b[5] != b':' || b[8] != b'.' {
        return None;
    }
    let h: f64 = t[0..2].parse().ok()?;
    let m: f64 = t[3..5].parse().ok()?;
    let s: f64 = t[6..8].parse().ok()?;
    let ms: f64 = t[9..12].parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s + ms / 1000.0)
}

pub fn parse_line(raw: &str) -> Option<Line> {
    let raw = raw.trim_end_matches(['\r', '\n']);
    if raw.len() < 13 || clock_secs(&raw[..12]).is_none() || raw.as_bytes()[12] != b' ' {
        return None;
    }
    let time = raw[..12].to_string();
    let rest = raw[13..].trim();
    let entry = if rest.starts_with("START") {
        let kv = key_values(rest);
        Entry::Start {
            test: kv.get("test").cloned().unwrap_or_else(|| "catch".into()),
            profile: kv.get("profile").cloned(),
            cores: kv.get("cores").map(|c| c.split(',').filter_map(|x| x.parse().ok()).collect()).unwrap_or_default(),
            rounds: kv.get("rounds").and_then(|r| r.parse().ok()),
            sensors: kv.get("sensors").map(|s| s.eq_ignore_ascii_case("true")),
        }
    } else if rest.starts_with("DONE") {
        Entry::Done { text: rest.to_string() }
    } else if rest.starts_with("STOPPED") {
        Entry::Stopped { text: rest.to_string() }
    } else if rest.starts_with("ABORT") {
        Entry::Abort { text: rest.to_string() }
    } else if let Some(r) = rest.strip_prefix("round=").and_then(|r| r.strip_suffix(" complete")) {
        match r.trim().parse() {
            Ok(round) => Entry::RoundComplete { round },
            Err(_) => Entry::Note { text: rest.to_string() },
        }
    } else if rest.starts_with("round=") || rest.starts_with("phase=") {
        let mut kv = key_values(rest);
        let phase = kv.remove("phase");
        let sec = kv.remove("sec").and_then(|s| s.parse().ok());
        match (phase, sec) {
            (Some(phase), Some(sec)) => Entry::Step(Step {
                round: kv.remove("round").and_then(|v| v.parse().ok()),
                core: kv.remove("core").and_then(|v| v.parse().ok()),
                phase,
                sec,
                fields: kv.into_iter().filter(|(_, v)| !v.is_empty()).collect(),
            }),
            _ => Entry::Note { text: rest.to_string() },
        }
    } else {
        Entry::Note { text: rest.to_string() }
    };
    Some(Line { time, entry })
}

fn key_values(s: &str) -> BTreeMap<String, String> {
    s.split_whitespace().filter_map(|t| t.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A DONE line: every step ran, nothing froze.
    Finished,
    /// A STOPPED line: someone pressed stop.
    Stopped,
    /// An ABORT line: the runner ended it (WHEA, temperature, a compute mismatch).
    Aborted,
    /// No closing line: the machine froze, lost power, or the process died. The last step names the core.
    Interrupted,
}

#[derive(Debug, Clone)]
pub struct CrumbLog {
    pub lines: Vec<Line>,
    /// Lines that did not parse at all (a torn last line after power loss counts here).
    pub unparsed: usize,
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub test: String,
    pub profile: Option<String>,
    pub outcome: Outcome,
    pub lines: usize,
    pub steps: usize,
    pub rounds_planned: Option<u32>,
    pub rounds_complete: u32,
    /// Cores seen in step lines, in order of first appearance.
    pub cores: Vec<u32>,
    pub first_time: Option<String>,
    pub last_time: Option<String>,
    /// Seconds from the first to the last line (handles one midnight).
    pub elapsed_secs: f64,
    /// The last step line: what was running when the log ended.
    pub last_step: Option<Step>,
    pub closing_text: Option<String>,
}

impl CrumbLog {
    pub fn parse(text: &str) -> CrumbLog {
        let mut lines = Vec::new();
        let mut unparsed = 0;
        for raw in text.lines() {
            if raw.trim().is_empty() {
                continue;
            }
            match parse_line(raw) {
                Some(l) => lines.push(l),
                None => unparsed += 1,
            }
        }
        CrumbLog { lines, unparsed }
    }

    pub fn read(path: &Path) -> io::Result<CrumbLog> {
        let bytes = std::fs::read(path)?;
        Ok(CrumbLog::parse(&String::from_utf8_lossy(&bytes)))
    }

    pub fn summary(&self) -> Summary {
        let mut s = Summary {
            test: "catch".into(),
            profile: None,
            outcome: Outcome::Interrupted,
            lines: self.lines.len(),
            steps: 0,
            rounds_planned: None,
            rounds_complete: 0,
            cores: Vec::new(),
            first_time: self.lines.first().map(|l| l.time.clone()),
            last_time: self.lines.last().map(|l| l.time.clone()),
            elapsed_secs: 0.0,
            last_step: None,
            closing_text: None,
        };
        let mut day_offset = 0.0;
        let mut prev: Option<f64> = None;
        let mut first: Option<f64> = None;
        let mut last = 0.0;
        for l in &self.lines {
            if let Some(t) = clock_secs(&l.time) {
                if let Some(p) = prev {
                    if t + day_offset < p {
                        day_offset += 86400.0;
                    }
                }
                let abs = t + day_offset;
                prev = Some(abs);
                first.get_or_insert(abs);
                last = abs;
            }
            match &l.entry {
                Entry::Start { test, profile, rounds, .. } => {
                    s.test = test.clone();
                    s.profile = profile.clone();
                    s.rounds_planned = *rounds;
                }
                Entry::Step(st) => {
                    s.steps += 1;
                    if let Some(c) = st.core {
                        if !s.cores.contains(&c) {
                            s.cores.push(c);
                        }
                    }
                    s.last_step = Some(st.clone());
                }
                Entry::RoundComplete { .. } => s.rounds_complete += 1,
                Entry::Done { text } => {
                    s.outcome = Outcome::Finished;
                    s.closing_text = Some(text.clone());
                }
                Entry::Stopped { text } => {
                    s.outcome = Outcome::Stopped;
                    s.closing_text = Some(text.clone());
                }
                Entry::Abort { text } => {
                    s.outcome = Outcome::Aborted;
                    s.closing_text = Some(text.clone());
                }
                Entry::Note { .. } => {}
            }
        }
        s.elapsed_secs = first.map(|f| last - f).unwrap_or(0.0);
        s
    }
}

impl Summary {
    /// "Passed" in the old sense: ran to the DONE line.
    pub fn finished_cleanly(&self) -> bool {
        self.outcome == Outcome::Finished
    }
}

#[derive(Debug, Clone)]
pub struct LogReport {
    pub file: String,
    pub summary: Summary,
    /// The last four raw lines, shown when the log did not finish cleanly (as `core-catch.ps1 -Report` did).
    pub last_lines: Vec<String>,
}

/// What `core-catch.ps1 -Report` printed: the newest `last_n` crumb logs in `dir`, and for each one that stopped
/// mid-run, its last breadcrumbs. Oldest first.
pub fn report(dir: &Path, last_n: usize) -> io::Result<Vec<LogReport>> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        if p.extension().map(|x| x == "log").unwrap_or(false) {
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            files.push((t, p));
        }
    }
    files.sort();
    let skip = files.len().saturating_sub(last_n);
    let mut out = Vec::new();
    for (_, p) in files.into_iter().skip(skip) {
        let text = String::from_utf8_lossy(&std::fs::read(&p)?).to_string();
        let log = CrumbLog::parse(&text);
        let summary = log.summary();
        let last_lines = if summary.finished_cleanly() {
            vec![]
        } else {
            let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            all[all.len().saturating_sub(4)..].iter().map(|s| s.to_string()).collect()
        };
        out.push(LogReport { file: p.file_name().unwrap().to_string_lossy().to_string(), summary, last_lines });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMOKE: &str = include_str!("../tests/data/catch-C8-smoke-20261130-132249.log");
    const C9_EXCERPT: &str = include_str!("../tests/data/catch-C9-20261130-202144.excerpt.log");
    const C8_EXCERPT: &str = include_str!("../tests/data/catch-C8-20261130-132337.excerpt.log");

    /// Full real logs are not in the repository; set `CB_CATCH_LOGS` to a folder holding them. Tests that need them skip when it is unset.
    fn real_log(name: &str) -> Option<String> {
        let dir = std::env::var("CB_CATCH_LOGS").ok()?;
        let p = Path::new(&dir).join(name);
        std::fs::read(p).ok().map(|b| String::from_utf8_lossy(&b).to_string())
    }

    #[test]
    fn parses_a_line_with_sensors() {
        let l = parse_line("20:21:44.237 round=1 core=8 phase=full sec=1 vid=0.975 eff=11.364 tctl=50.75 vdd=1.1021\r\n").unwrap();
        assert_eq!(l.time, "20:21:44.237");
        let Entry::Step(s) = l.entry else { panic!() };
        assert_eq!((s.round, s.core, s.phase.as_str(), s.sec), (Some(1), Some(8), "full", 1));
        assert_eq!(s.fields["vid"], "0.975");
        assert_eq!(s.fields["tctl"], "50.75");
        assert_eq!(s.fields["vdd"], "1.1021");
    }

    #[test]
    fn parses_start_done_round_complete() {
        let l = parse_line("20:21:44.194 START profile=C9 cores=8,9,10,11,12,13,14,15,0,1,2,3,4,5,6,7 rounds=12 sensors=True").unwrap();
        assert_eq!(
            l.entry,
            Entry::Start {
                test: "catch".into(),
                profile: Some("C9".into()),
                cores: vec![8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7],
                rounds: Some(12),
                sensors: Some(true)
            }
        );
        assert!(matches!(parse_line("22:18:48.164 round=12 complete").unwrap().entry, Entry::RoundComplete { round: 12 }));
        assert!(matches!(parse_line("22:18:48.166  DONE all rounds finished, no freeze").unwrap().entry, Entry::Done { .. }));
        // a step with no sensor columns (Sense returned '') and a trailing space, as the PowerShell wrote it
        let l = parse_line("13:00:01.000 round=1 core=3 phase=rest sec=2 ").unwrap();
        let Entry::Step(s) = l.entry else { panic!() };
        assert!(s.fields.is_empty());
        // garbage and torn lines are not entries
        assert!(parse_line("").is_none());
        assert!(parse_line("22:18:4").is_none());
        assert!(parse_line("not a log line at all").is_none());
    }

    #[test]
    fn smoke_log_is_a_pass() {
        let s = CrumbLog::parse(SMOKE).summary();
        assert_eq!(s.outcome, Outcome::Finished);
        assert!(s.finished_cleanly());
        assert_eq!(s.profile.as_deref(), Some("C8-smoke"));
        assert_eq!(s.rounds_planned, Some(1));
        assert_eq!(s.rounds_complete, 1);
        assert_eq!(s.cores, vec![8]);
        assert_eq!(s.lines, 41);
        assert_eq!(s.steps, 38); // 8 + 16 + 8 + 6
        assert_eq!(s.last_step.unwrap().phase, "rest");
        // 13:22:49.809 -> 13:23:26.356
        assert!((s.elapsed_secs - 36.547).abs() < 0.01, "{}", s.elapsed_secs);
    }

    #[test]
    fn c9_excerpt_is_a_pass_and_c8_excerpt_is_cut_short() {
        let c9 = CrumbLog::parse(C9_EXCERPT).summary();
        assert!(c9.finished_cleanly());
        assert_eq!(c9.profile.as_deref(), Some("C9"));
        assert_eq!(c9.rounds_planned, Some(12));
        assert_eq!(c9.closing_text.as_deref(), Some("DONE all rounds finished, no freeze"));
        let c8 = CrumbLog::parse(C8_EXCERPT).summary();
        assert_eq!(c8.outcome, Outcome::Interrupted);
        let last = c8.last_step.unwrap();
        assert_eq!((last.round, last.core, last.phase.as_str(), last.sec), (Some(4), Some(7), "rest", 6));
    }

    #[test]
    fn full_real_logs_when_available() {
        let Some(c9) = real_log("catch-C9-20261130-202144.log") else {
            eprintln!("skipped: real catch logs not found (set CB_CATCH_LOGS)");
            return;
        };
        let s = CrumbLog::parse(&c9).summary();
        assert_eq!(s.outcome, Outcome::Finished, "C9 must parse as a pass");
        assert_eq!(s.lines, 7310);
        assert_eq!(s.rounds_planned, Some(12));
        assert_eq!(s.rounds_complete, 12);
        assert_eq!(s.cores, vec![8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7]);
        // 192 core-passes x 38 steps, plus START, 12 round markers, DONE
        assert_eq!(s.steps, 12 * 16 * 38);
        assert_eq!(s.lines, 1 + s.steps + 12 + 1);
        assert!((s.elapsed_secs - 7023.972).abs() < 0.01, "{}", s.elapsed_secs); // 20:21:44.194 -> 22:18:48.166
        let c8_log = CrumbLog::parse(&real_log("catch-C8-20261130-132337.log").unwrap());
        assert_eq!(c8_log.unparsed, 0);
        let c8 = c8_log.summary();
        assert_eq!(c8.outcome, Outcome::Interrupted);
        assert_eq!(c8.rounds_planned, Some(4));
        assert_eq!(c8.rounds_complete, 3);
        let last = c8.last_step.unwrap();
        assert_eq!((last.round, last.core, last.phase.as_str(), last.sec), (Some(4), Some(7), "rest", 6));
        let smoke = CrumbLog::parse(&real_log("catch-C8-smoke-20261130-132249.log").unwrap()).summary();
        assert!(smoke.finished_cleanly());
    }

    #[test]
    fn midnight_wrap_in_elapsed() {
        let t = "23:59:58.000 START profile=X cores=0 rounds=1 sensors=False\r\n00:00:02.500 round=1 core=0 phase=rest sec=1\r\n";
        let s = CrumbLog::parse(t).summary();
        assert!((s.elapsed_secs - 4.5).abs() < 1e-6);
    }

    #[test]
    fn writer_round_trips_and_report_flags_a_stopped_log() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = CrumbWriter::create(dir.path(), "catch", "C9 test/1").unwrap();
        assert!(w.path().file_name().unwrap().to_string_lossy().starts_with("catch-C9_test_1-"));
        w.line("START profile=C9 cores=1,2 rounds=1 sensors=False").unwrap();
        w.line("round=1 core=1 phase=full sec=1").unwrap();
        w.line("round=1 core=1 phase=full sec=2").unwrap();
        let bytes = std::fs::read(w.path()).unwrap();
        assert!(bytes.windows(2).any(|p| p == b"\r\n"), "CRLF line ends");
        let log = CrumbLog::parse(&String::from_utf8(bytes).unwrap());
        assert_eq!(log.lines.len(), 3);
        let rep = report(dir.path(), 3).unwrap();
        assert_eq!(rep.len(), 1);
        assert_eq!(rep[0].summary.outcome, Outcome::Interrupted);
        assert_eq!(rep[0].last_lines.len(), 3);
        assert!(rep[0].last_lines[2].ends_with("round=1 core=1 phase=full sec=2"));
        w.line(" DONE all rounds finished, no freeze").unwrap();
        let rep = report(dir.path(), 3).unwrap();
        assert!(rep[0].summary.finished_cleanly());
        assert!(rep[0].last_lines.is_empty());
    }

    #[test]
    fn stopped_and_abort_lines_do_not_look_like_done() {
        let t = "10:00:00.000 START profile=X cores=0 rounds=1 sensors=False\r\n10:00:01.000 round=1 core=0 phase=full sec=1\r\n10:00:02.000 STOPPED by request\r\n";
        let s = CrumbLog::parse(t).summary();
        assert_eq!(s.outcome, Outcome::Stopped);
        assert!(!t.contains(" DONE "));
        let t = "10:00:00.000 START profile=X cores=0 rounds=1 sensors=False\r\n10:00:02.000 ABORT whea: 1 event(s)\r\n";
        assert_eq!(CrumbLog::parse(t).summary().outcome, Outcome::Aborted);
    }
}
