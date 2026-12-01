//! Progress reporting for one run: throttled `RunProgress` notifications plus the journal file.

use crate::backends::ProgressSink;
use crate::error::Result;
use crate::journal::{Journal, JournalEntry};
use crate::util::now_ts;
use cb_types::{RunProgress, RunState};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Inner {
    entry: JournalEntry,
    last_emit: Option<Instant>,
    last_journal: Instant,
    /// The last state sent to the sink: what `current()` (and so `status()` and `wait()`) reports. A terminal state is
    /// only visible here once its notification has gone out.
    published: RunProgress,
}

pub struct Reporter {
    sink: Arc<dyn ProgressSink>,
    journal: Arc<Journal>,
    interval: Duration,
    inner: Mutex<Inner>,
}

const JOURNAL_REFRESH: Duration = Duration::from_secs(10);

impl Reporter {
    /// Create the run's record (state `running`) and write it to the journal. The caller sends the first notification with `emit_current` (outside any lock of its own).
    pub fn start(
        sink: Arc<dyn ProgressSink>,
        journal: Arc<Journal>,
        interval: Duration,
        run_id: &str,
        test: &str,
        profile: Option<&str>,
        params: Value,
    ) -> Result<Arc<Reporter>> {
        let entry = JournalEntry {
            progress: RunProgress {
                run_id: run_id.to_string(),
                test: test.to_string(),
                state: RunState::Running,
                pct: 0.0,
                crumb: "starting".into(),
                started: now_ts(),
                ended: None,
                result: None,
            },
            profile: profile.map(|s| s.to_string()),
            params,
            log: None,
            tool_pid: None,
        };
        journal.write(&entry)?;
        let r = Arc::new(Reporter { sink, journal, interval, inner: Mutex::new(Inner { published: entry.progress.clone(), entry, last_emit: None, last_journal: Instant::now() }) });
        Ok(r)
    }

    /// The latest progress that was sent to the sink.
    pub fn current(&self) -> RunProgress {
        self.inner.lock().unwrap().published.clone()
    }

    pub fn started(&self) -> String {
        self.inner.lock().unwrap().entry.progress.started.clone()
    }

    pub fn set_log(&self, path: &std::path::Path) {
        let mut g = self.inner.lock().unwrap();
        g.entry.log = Some(path.to_string_lossy().to_string());
        let _ = self.journal.write(&g.entry);
    }

    pub fn set_pid(&self, pid: u32) {
        let mut g = self.inner.lock().unwrap();
        g.entry.tool_pid = Some(pid);
        let _ = self.journal.write(&g.entry);
    }

    /// New percent and crumb text. Sent to the sink at most once per `interval`.
    pub fn update(&self, pct: f64, crumb: String) {
        self.update_inner(pct, crumb, None);
    }

    /// Like [`Reporter::update`], and the run's `result` becomes `{"live": live}` until the run ends (overnight soaks: cycle, phase,
    /// elapsed and remaining time; see `cb_types::SoakLive`). The terminal state replaces it.
    pub fn update_live(&self, pct: f64, crumb: String, live: Value) {
        self.update_inner(pct, crumb, Some(live));
    }

    fn update_inner(&self, pct: f64, crumb: String, live: Option<Value>) {
        let mut g = self.inner.lock().unwrap();
        g.entry.progress.pct = pct.clamp(0.0, 100.0);
        g.entry.progress.crumb = crumb;
        if let Some(l) = live {
            g.entry.progress.result = Some(serde_json::json!({ "live": l }));
        }
        if g.last_journal.elapsed() >= JOURNAL_REFRESH {
            g.last_journal = Instant::now();
            let _ = self.journal.write(&g.entry);
        }
        let due = g.last_emit.map(|t| t.elapsed() >= self.interval).unwrap_or(true);
        if due {
            g.last_emit = Some(Instant::now());
            let p = g.entry.progress.clone();
            g.published = p.clone();
            drop(g);
            self.sink.emit(&p);
        }
    }

    /// Terminal state: journal, then notification. Always sent.
    pub fn finish(&self, state: RunState, pct: Option<f64>, crumb: Option<String>, result: Value) -> RunProgress {
        let p = self.finish_record(state, pct, crumb, result);
        self.emit_current();
        p
    }

    /// Terminal state and journal, without the notification (the runner frees its slot first, then `emit_current`).
    pub fn finish_record(&self, state: RunState, pct: Option<f64>, crumb: Option<String>, result: Value) -> RunProgress {
        let mut g = self.inner.lock().unwrap();
        g.entry.progress.state = state;
        if let Some(p) = pct {
            g.entry.progress.pct = p;
        }
        if let Some(c) = crumb {
            g.entry.progress.crumb = c;
        }
        g.entry.progress.ended = Some(now_ts());
        g.entry.progress.result = Some(result);
        let _ = self.journal.write(&g.entry);
        g.entry.progress.clone()
    }

    /// Send the current state to the sink (the first `running` notification, and the terminal one).
    pub fn emit_current(&self) {
        let mut g = self.inner.lock().unwrap();
        g.last_emit = Some(Instant::now());
        let p = g.entry.progress.clone();
        g.published = p.clone();
        drop(g);
        self.sink.emit(&p);
    }
}

/// What the recipe engine needs from whoever is watching a run: when it began, the tool's pid, and progress. The run's own
/// [`Reporter`] is one; an overnight soak puts its own between the engine and the reporter so that the engine's per-iteration
/// numbers become the soak's.
pub trait RunTap: Send + Sync {
    /// RFC 3339 time events are counted from.
    fn started(&self) -> String;
    fn set_pid(&self, pid: u32);
    fn update(&self, pct: f64, crumb: String);
}

impl RunTap for Reporter {
    fn started(&self) -> String {
        Reporter::started(self)
    }
    fn set_pid(&self, pid: u32) {
        Reporter::set_pid(self, pid)
    }
    fn update(&self, pct: f64, crumb: String) {
        Reporter::update(self, pct, crumb)
    }
}
