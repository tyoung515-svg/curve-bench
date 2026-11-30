//! Small shared helpers: timestamps, number formatting, an interruptible sleep.

use chrono::{DateTime, Local, SecondsFormat};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Now as an RFC 3339 string with the local offset, seconds precision (the wire format of `Ts`).
pub fn now_ts() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// `HH:mm:ss.fff` local time, the prefix of every crumb line.
pub fn crumb_clock() -> String {
    Local::now().format("%H:%M:%S%.3f").to_string()
}

/// `yyyyMMdd-HHmmss` for file names.
pub fn file_stamp() -> String {
    Local::now().format("%Y%m%d-%H%M%S").to_string()
}

pub fn parse_ts(s: &str) -> Option<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}

/// True when RFC 3339 timestamp `ts` is at or after `since`. Unparseable timestamps count as NOT later,
/// so a malformed event can never fail a run by accident.
pub fn ts_at_or_after(ts: &str, since: &str) -> bool {
    match (parse_ts(ts), parse_ts(since)) {
        (Some(a), Some(b)) => a >= b,
        _ => false,
    }
}

/// .NET `G5` formatting (what the original PowerShell crumbs used): up to 5 significant digits,
/// trailing zeros trimmed, scientific form only for very large or very small magnitudes.
pub fn fmt_g5(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    if !v.is_finite() {
        return v.to_string();
    }
    let exp = v.abs().log10().floor() as i32;
    if !(-5..5).contains(&exp) {
        let s = format!("{:.4e}", v); // d.dddde<exp>
        let (mant, e) = s.split_once('e').unwrap();
        let mant = mant.trim_end_matches('0').trim_end_matches('.');
        let e: i32 = e.parse().unwrap();
        return format!("{}E{}{:02}", mant, if e < 0 { '-' } else { '+' }, e.abs());
    }
    let decimals = (4 - exp).max(0) as usize;
    let s = format!("{:.*}", decimals, v);
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// A stop request that sleepers can wait on, so `bench.stop` takes effect within one wake-up
/// instead of one tick.
#[derive(Clone, Default)]
pub struct StopFlag(Arc<(Mutex<bool>, Condvar)>);

impl StopFlag {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn request(&self) {
        let (m, c) = &*self.0;
        *m.lock().unwrap() = true;
        c.notify_all();
    }
    pub fn is_set(&self) -> bool {
        *self.0 .0.lock().unwrap()
    }
    /// Sleep up to `d`; returns true when stop was requested (before or during the sleep).
    pub fn sleep(&self, d: Duration) -> bool {
        let (m, c) = &*self.0;
        let mut g = m.lock().unwrap();
        if *g {
            return true;
        }
        let deadline = std::time::Instant::now() + d;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                return *g;
            }
            let (ng, _) = c.wait_timeout(g, deadline - now).unwrap();
            g = ng;
            if *g {
                return true;
            }
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{:02x}", b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g5_matches_dotnet_samples_from_the_logs() {
        // Values and their .NET G5 text, taken from catch-test logs.
        for (v, s) in [
            (0.975, "0.975"),
            (11.364, "11.364"),
            (4007.9, "4007.9"),
            (5444.6, "5444.6"),
            (1.2464, "1.2464"),
            (0.99447, "0.99447"),
            (262.1, "262.1"),
            (258.27, "258.27"),
            (18.971, "18.971"),
            (51.125, "51.125"),
            (1.25, "1.25"),
            (50.75, "50.75"),
            (1.03, "1.03"),
            (8.5959, "8.5959"),
            (1700.0, "1700"),
            (1024.2, "1024.2"),
        ] {
            assert_eq!(fmt_g5(v), s, "value {v}");
        }
        assert_eq!(fmt_g5(1.234567), "1.2346");
        assert_eq!(fmt_g5(5444.55), "5444.6");
        assert_eq!(fmt_g5(123456.0), "1.2346E+05");
        assert_eq!(fmt_g5(0.0), "0");
    }

    #[test]
    fn stop_flag_wakes_sleepers() {
        let f = StopFlag::new();
        let f2 = f.clone();
        let t = std::thread::spawn(move || f2.sleep(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(30));
        let started = std::time::Instant::now();
        f.request();
        assert!(t.join().unwrap());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(f.sleep(Duration::from_secs(10)), "already-set flag returns at once");
    }

    #[test]
    fn ts_compare() {
        assert!(ts_at_or_after("2026-11-30T22:19:00+07:00", "2026-11-30T22:18:59+07:00"));
        assert!(!ts_at_or_after("2026-11-30T22:18:00+07:00", "2026-11-30T22:18:59+07:00"));
        // same instant, different offsets
        assert!(ts_at_or_after("2026-11-30T15:19:00+00:00", "2026-11-30T22:19:00+07:00"));
        assert!(!ts_at_or_after("garbage", "2026-11-30T22:19:00+07:00"));
    }
}
