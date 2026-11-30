//! Catch-test breadcrumb logs (written by an earlier PowerShell script, `core-catch.ps1`). The script writes one line per
//! second, flushed to disk, naming the core under test; after a freeze the last line says whose turn it
//! was. This module ports its `-Report` mode (finished cleanly vs STOPPED MID-RUN) and lets the analyzer
//! ask "was a catch test running at time T, and on which core?".
//!
//! Line format (local time of day, no date):
//!   `13:23:37.890 START profile=C8 cores=8,9,... rounds=4 sensors=True`
//!   `13:23:37.917 round=1 core=8 phase=full sec=1 vid=1.245 eff=17.233 tctl=51.625 vdd=1.1199`
//!   `13:23:26.354 round=1 complete`
//!   `13:23:26.356  DONE all rounds finished, no freeze`
//! The date comes from the file name `catch-<profile>-YYYYMMDD-HHMMSS.log`.

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};

#[derive(Debug, Clone, PartialEq)]
pub struct Crumb {
    pub time: DateTime<Utc>,
    pub round: Option<u32>,
    pub core: Option<u32>,
    pub phase: Option<String>,
    pub sec: Option<u32>,
    /// The line as written, minus the time stamp.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CrumbLog {
    pub profile: String,
    pub start: DateTime<Utc>,
    pub rounds: Option<u32>,
    pub cores: Vec<u32>,
    pub last: Option<Crumb>,
    /// The script's ` DONE ` line was written, so the run ended by itself.
    pub finished: bool,
    /// Last few raw lines, for reports (the script's `-Report` shows the last 4).
    pub tail: Vec<String>,
    pub line_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CrumbError {
    NoStartLine,
    BadStartTime(String),
    BadFileName(String),
}

impl std::fmt::Display for CrumbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CrumbError::NoStartLine => write!(f, "catch log has no START line"),
            CrumbError::BadStartTime(s) => write!(f, "catch log START time not readable: {s:?}"),
            CrumbError::BadFileName(s) => {
                write!(f, "catch log file name has no YYYYMMDD-HHMMSS stamp: {s:?}")
            }
        }
    }
}
impl std::error::Error for CrumbError {}

/// `catch-C8-20261130-132337.log` (or `.excerpt.log`) -> local start date.
pub fn date_from_file_name(name: &str) -> Result<NaiveDate, CrumbError> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    // find "-YYYYMMDD-HHMMSS" anywhere in the name
    let b = base.as_bytes();
    for i in 0..b.len().saturating_sub(15) {
        let w = &base[i..];
        if w.as_bytes()[0] == b'-'
            && w.len() >= 16
            && w.as_bytes()[9] == b'-'
            && w[1..9].bytes().all(|c| c.is_ascii_digit())
            && w[10..16].bytes().all(|c| c.is_ascii_digit())
        {
            let y: i32 = w[1..5].parse().unwrap();
            let m: u32 = w[5..7].parse().unwrap();
            let d: u32 = w[7..9].parse().unwrap();
            if let Some(date) = NaiveDate::from_ymd_opt(y, m, d) {
                return Ok(date);
            }
        }
    }
    Err(CrumbError::BadFileName(name.to_string()))
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=");
    let start = line.find(&pat)? + pat.len();
    let rest = &line[start..];
    Some(rest.split_whitespace().next().unwrap_or(""))
}

/// Parse a catch log. `date` is the local date the run started (see [`date_from_file_name`]);
/// `offset` is the PC's local UTC offset. Runs that cross midnight roll the date forward.
pub fn parse_catch_log(
    text: &str,
    date: NaiveDate,
    offset: FixedOffset,
) -> Result<CrumbLog, CrumbError> {
    let mut day = date;
    let mut prev_tod: Option<NaiveTime> = None;
    let mut log: Option<CrumbLog> = None;
    let mut all: Vec<String> = Vec::new();
    let mut line_count = 0usize;

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        line_count += 1;
        all.push(line.to_string());
        // "HH:MM:SS.mmm rest"
        let Some((stamp, rest)) = line.split_once(' ') else {
            continue;
        };
        let Ok(tod) = NaiveTime::parse_from_str(stamp, "%H:%M:%S%.3f") else {
            continue;
        };
        if let Some(p) = prev_tod {
            if tod < p {
                day = day.succ_opt().unwrap_or(day);
            }
        }
        prev_tod = Some(tod);
        let Some(local) = offset.from_local_datetime(&day.and_time(tod)).single() else {
            continue;
        };
        let time = local.with_timezone(&Utc);
        let rest_trim = rest.trim_start();

        if rest_trim.starts_with("START ") {
            let profile = field(rest_trim, "profile").unwrap_or("").to_string();
            let rounds = field(rest_trim, "rounds").and_then(|v| v.parse().ok());
            let cores = field(rest_trim, "cores")
                .map(|c| c.split(',').filter_map(|x| x.parse().ok()).collect())
                .unwrap_or_default();
            log = Some(CrumbLog {
                profile,
                start: time,
                rounds,
                cores,
                last: None,
                finished: false,
                tail: vec![],
                line_count: 0,
            });
            continue;
        }
        let Some(l) = log.as_mut() else { continue };
        if rest.contains(" DONE ") || rest_trim.starts_with("DONE ") {
            l.finished = true;
        }
        l.last = Some(Crumb {
            time,
            round: field(rest_trim, "round").and_then(|v| v.parse().ok()),
            core: field(rest_trim, "core").and_then(|v| v.parse().ok()),
            phase: field(rest_trim, "phase").map(str::to_string),
            sec: field(rest_trim, "sec").and_then(|v| v.parse().ok()),
            text: rest_trim.to_string(),
        });
    }
    let mut l = log.ok_or(CrumbError::NoStartLine)?;
    l.line_count = line_count;
    let skip = all.len().saturating_sub(4);
    l.tail = all.split_off(skip);
    Ok(l)
}

/// Parse using the date in the file name.
pub fn parse_catch_log_named(
    file_name: &str,
    text: &str,
    offset: FixedOffset,
) -> Result<CrumbLog, CrumbError> {
    parse_catch_log(text, date_from_file_name(file_name)?, offset)
}

#[derive(Debug, Clone, PartialEq)]
pub enum CatchState<'a> {
    /// Time is before the run or after it ended cleanly.
    NotRunning,
    /// The run was in progress at that time and had not finished (its last crumb is returned).
    /// If the machine stopped, this is the core under test.
    Running(&'a Crumb),
}

impl CrumbLog {
    /// Was this log's run unfinished and in progress at `t`? A run that never wrote DONE covers the
    /// time from START to its last crumb plus `slack` (the crumb is written once a second).
    pub fn state_at(&self, t: DateTime<Utc>, slack: Duration) -> CatchState<'_> {
        let Some(last) = &self.last else {
            return CatchState::NotRunning;
        };
        if t >= self.start && t <= last.time + slack && !self.finished {
            return CatchState::Running(last);
        }
        CatchState::NotRunning
    }

    /// The run never finished and its breadcrumbs overlap `[lo, hi]` (start no later than `hi`, last
    /// breadcrumb no earlier than `lo`): the machine stopped while this test was mid-run.
    pub fn unfinished_within(&self, lo: DateTime<Utc>, hi: DateTime<Utc>) -> bool {
        !self.finished && self.start <= hi && self.last.as_ref().is_some_and(|c| c.time >= lo)
    }

    /// Port of `core-catch.ps1 -Report`: one header line, plus the last breadcrumbs when stopped mid-run.
    pub fn report(&self, name: &str) -> String {
        let mut s = format!(
            "{}  {} lines  {}",
            name,
            self.line_count,
            if self.finished {
                "finished cleanly"
            } else {
                "STOPPED MID-RUN"
            }
        );
        if !self.finished {
            s.push_str("\n  last breadcrumbs:");
            for l in &self.tail {
                s.push_str("\n    ");
                s.push_str(l);
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    #[test]
    fn file_name_dates() {
        assert_eq!(
            date_from_file_name("catch-C8-20261130-132337.log")
                .unwrap()
                .to_string(),
            "2026-11-30"
        );
        assert_eq!(
            date_from_file_name(r"C:\x\catch-C8-smoke-20261130-132249.log")
                .unwrap()
                .to_string(),
            "2026-11-30"
        );
        assert_eq!(
            date_from_file_name("catch-C9-20261130-202144.excerpt.log")
                .unwrap()
                .to_string(),
            "2026-11-30"
        );
        assert!(date_from_file_name("catch.log").is_err());
    }

    #[test]
    fn midnight_rolls_the_date() {
        let t = "23:59:58.000 START profile=X cores=1 rounds=1 sensors=True\r\n23:59:59.000 round=1 core=1 phase=full sec=1\r\n00:00:01.000 round=1 core=1 phase=full sec=2\r\n";
        let l = parse_catch_log(t, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap(), off()).unwrap();
        assert_eq!(
            l.last.unwrap().time.to_rfc3339(),
            "2026-11-30T17:00:01+00:00"
        );
    }

    #[test]
    fn needs_a_start_line() {
        assert_eq!(
            parse_catch_log(
                "garbage",
                NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
                off()
            ),
            Err(CrumbError::NoStartLine)
        );
    }
}
