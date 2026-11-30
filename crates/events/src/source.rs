//! Where event XML comes from. [`LogSource`] is the seam benchd uses: the Windows implementation
//! (`winlog::WindowsLog`, EvtQuery / EvtSubscribe / EvtRender) reads the real logs, [`FakeSource`] feeds
//! canned XML in tests, and [`Watcher`] ties a source to an [`Analyzer`].

use crate::analyze::{Analyzer, AnalyzerConfig};
use crate::record::{parse_record, split_events, LogRecord};
use cb_types::Event;
use chrono::{DateTime, Utc};
use std::collections::{HashSet, VecDeque};
use std::time::Duration;

pub const CHANNEL_SYSTEM: &str = "System";
pub const CHANNEL_KWHEA_ERRORS: &str = "Microsoft-Windows-Kernel-WHEA/Errors";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError(pub String);

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for SourceError {}

pub trait LogSource {
    /// Records at or after `since` (UTC), oldest first per channel, as event XML.
    fn query(&mut self, since: Option<DateTime<Utc>>) -> Result<Vec<String>, SourceError>;
    /// Records that arrived since the last call; waits up to `timeout` when nothing is ready.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<String>, SourceError>;
}

/// XPath for the System channel: only the providers and ids this crate reads.
pub fn system_xpath(since: Option<DateTime<Utc>>) -> String {
    let providers = "(Provider[@Name='Microsoft-Windows-WHEA-Logger']) \
        or (Provider[@Name='Microsoft-Windows-Kernel-Power'] and (EventID=41 or EventID=42 or EventID=107 or EventID=109)) \
        or (Provider[@Name='EventLog'] and (EventID=6005 or EventID=6006 or EventID=6008)) \
        or (Provider[@Name='User32'] and EventID=1074) \
        or (Provider[@Name='Microsoft-Windows-Kernel-General'] and (EventID=1 or EventID=12 or EventID=13)) \
        or (Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1)";
    match since {
        Some(t) => format!(
            "*[System[({providers}) and TimeCreated[@SystemTime>='{}']]]",
            t.format("%Y-%m-%dT%H:%M:%S%.3fZ")
        ),
        None => format!("*[System[{providers}]]"),
    }
}

/// XPath for `Microsoft-Windows-Kernel-WHEA/Errors` (every record there is a hardware error).
pub fn kwhea_xpath(since: Option<DateTime<Utc>>) -> String {
    match since {
        Some(t) => format!(
            "*[System[TimeCreated[@SystemTime>='{}']]]",
            t.format("%Y-%m-%dT%H:%M:%S%.3fZ")
        ),
        None => "*".to_string(),
    }
}

/// Canned source for tests and for replaying exported XML.
#[derive(Debug, Default)]
pub struct FakeSource {
    history: Vec<String>,
    live: VecDeque<Vec<String>>,
}

impl FakeSource {
    pub fn new(history: Vec<String>) -> Self {
        FakeSource {
            history,
            live: VecDeque::new(),
        }
    }

    /// Concatenated or one-per-line XML, as `wevtutil qe /f:xml` writes it.
    pub fn from_xml_text(text: &str) -> Self {
        Self::new(split_events(text).into_iter().map(str::to_string).collect())
    }

    /// Queue a batch that the next `poll` returns.
    pub fn queue_live(&mut self, batch: Vec<String>) {
        self.live.push_back(batch);
    }
}

impl LogSource for FakeSource {
    fn query(&mut self, since: Option<DateTime<Utc>>) -> Result<Vec<String>, SourceError> {
        let Some(since) = since else {
            return Ok(self.history.clone());
        };
        Ok(self
            .history
            .iter()
            .filter(|x| parse_record(x).map(|r| r.time >= since).unwrap_or(true))
            .cloned()
            .collect())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<String>, SourceError> {
        Ok(self.live.pop_front().unwrap_or_default())
    }
}

/// Source + analyzer: what benchd runs. `start` answers `events.list`, `step` feeds `events.subscribe`.
pub struct Watcher<S: LogSource> {
    source: S,
    analyzer: Analyzer,
    seen: HashSet<(String, u64)>,
    order: VecDeque<(String, u64)>,
    /// Records that could not be parsed (kept short, for diagnostics).
    pub skipped: Vec<String>,
}

impl<S: LogSource> Watcher<S> {
    pub fn new(source: S, cfg: AnalyzerConfig) -> Self {
        Watcher {
            source,
            analyzer: Analyzer::new(cfg),
            seen: HashSet::new(),
            order: VecDeque::new(),
            skipped: vec![],
        }
    }

    pub fn analyzer(&self) -> &Analyzer {
        &self.analyzer
    }

    pub fn analyzer_mut(&mut self) -> &mut Analyzer {
        &mut self.analyzer
    }

    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    fn parse_new(&mut self, xmls: Vec<String>) -> Vec<LogRecord> {
        let mut recs = Vec::new();
        for x in xmls {
            match parse_record(&x) {
                Ok(r) => {
                    let key = (r.channel.clone(), r.record_id);
                    if self.seen.insert(key.clone()) {
                        self.order.push_back(key);
                        if self.order.len() > 8192 {
                            if let Some(old) = self.order.pop_front() {
                                self.seen.remove(&old);
                            }
                        }
                        recs.push(r);
                    }
                }
                Err(e) => {
                    if self.skipped.len() < 32 {
                        self.skipped.push(e.to_string());
                    }
                }
            }
        }
        recs.sort_by_key(|r| (r.time, r.record_id));
        recs
    }

    /// History since `since`, analysed in order. `now` is the wall clock: anything still waiting for a
    /// partner record (a Kernel-Power 41 whose 6008 has not been written yet) is held until it ages out.
    pub fn start(
        &mut self,
        since: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, SourceError> {
        let xml = self.source.query(since)?;
        let recs = self.parse_new(xml);
        let mut out = Vec::new();
        for r in &recs {
            out.extend(self.analyzer.push(r));
        }
        out.extend(self.analyzer.tick(now));
        out.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// One live step: wait up to `timeout` for new records, return the events they (and the clock) release.
    pub fn step(
        &mut self,
        timeout: Duration,
        now: DateTime<Utc>,
    ) -> Result<Vec<Event>, SourceError> {
        let xml = self.source.poll(timeout)?;
        let recs = self.parse_new(xml);
        let mut out = Vec::new();
        for r in &recs {
            out.extend(self.analyzer.push(r));
        }
        out.extend(self.analyzer.tick(now));
        Ok(out)
    }
}
