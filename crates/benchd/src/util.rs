//! Small shared helpers: timestamps, ids, atomic file writes, and a tiny logger.
//! (No logging framework on purpose: the service has two needs, stderr in console mode and a file in service mode.)

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// RFC 3339 timestamp with the local offset, second resolution (the wire format in CONTRACTS).
pub fn now_ts() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// `+07:00`, `-05:30`, `+7` (hours, optional minutes) to an offset. `None` for anything else.
pub fn parse_utc_offset(s: &str) -> Option<chrono::FixedOffset> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !digits(h) || !digits(m) {
        return None;
    }
    let (h, m) = (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?);
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    chrono::FixedOffset::east_opt(sign * (h * 3600 + m * 60))
}

/// Seconds since the Unix epoch.
pub fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// A process-unique id such as `run-1764590000-7`. The seconds part keeps ids unique across restarts.
pub fn new_id(prefix: &str) -> String {
    format!("{}-{}-{}", prefix, unix_secs(), ID_COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Write `bytes` to `path` atomically: write a sibling temp file, flush, then rename over the target.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// ---------- logger ----------

struct LogState {
    file: Option<File>,
    stderr: bool,
}

fn log_state() -> &'static Mutex<LogState> {
    static S: OnceLock<Mutex<LogState>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(LogState { file: None, stderr: true }))
}

/// Configure the logger. In service mode there is no console, so pass a file. The file is rotated once (`.1`) when over 5 MiB.
pub fn init_log(file: Option<&Path>, stderr: bool) {
    let mut st = log_state().lock().unwrap();
    st.stderr = stderr;
    if let Some(p) = file {
        if let Ok(md) = std::fs::metadata(p) {
            if md.len() > 5 * 1024 * 1024 {
                let _ = std::fs::rename(p, p.with_extension("log.1"));
            }
        }
        st.file = OpenOptions::new().create(true).append(true).open(p).ok();
    }
}

pub fn log(level: &str, msg: &str) {
    let line = format!("{} {:<5} {}", now_ts(), level, msg);
    let mut st = log_state().lock().unwrap();
    if st.stderr {
        eprintln!("{line}");
    }
    if let Some(f) = st.file.as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

#[macro_export]
macro_rules! log_info { ($($a:tt)*) => { $crate::util::log("INFO", &format!($($a)*)) } }
#[macro_export]
macro_rules! log_warn { ($($a:tt)*) => { $crate::util::log("WARN", &format!($($a)*)) } }
#[macro_export]
macro_rules! log_error { ($($a:tt)*) => { $crate::util::log("ERROR", &format!($($a)*)) } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_is_rfc3339_with_offset() {
        let t = now_ts();
        assert!(chrono::DateTime::parse_from_rfc3339(&t).is_ok(), "{t}");
    }

    #[test]
    fn utc_offsets() {
        assert_eq!(parse_utc_offset("+07:00").unwrap().local_minus_utc(), 7 * 3600);
        assert_eq!(parse_utc_offset("-05:30").unwrap().local_minus_utc(), -(5 * 3600 + 1800));
        assert_eq!(parse_utc_offset("+7").unwrap().local_minus_utc(), 7 * 3600);
        for bad in ["", "07:00", "Z", "+25:00", "+07:61", "+ab", "++1"] {
            assert!(parse_utc_offset(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn ids_are_unique() {
        assert_ne!(new_id("x"), new_id("x"));
    }

    #[test]
    fn atomic_write_replaces() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.json");
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        // no temp files left behind
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
}
