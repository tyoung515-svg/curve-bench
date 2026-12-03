//! Curve Bench event watch: Windows event-log records to contract `Event`s.
//!
//! * [`record`]: generic log record parsed from event XML
//! * [`whea`] / [`mca`]: WHEA CPER raw-data decode and MCA status decode (ports of `whea-decode.ps1`)
//! * [`crumb`]: catch-test breadcrumb logs (port of `core-catch.ps1 -Report`)
//! * [`analyze`]: records to `Event`s (WHEA, unclean shutdown, power-button vs crash, resume timing)
//! * [`source`]: `LogSource` trait, `FakeSource`, and the `Watcher` benchd runs
//! * [`journal`]: Linux kernel journal (machine checks, unclean shutdown) to `Event`s, pure parsers
//! * `winlog` (Windows only): the real `EvtQuery` / `EvtSubscribe` source

pub mod analyze;
pub mod crumb;
pub mod journal;
pub mod mca;
pub mod record;
pub mod source;
pub mod whea;
#[cfg(windows)]
pub mod winlog;

pub use analyze::{
    analyze_records, analyze_xml, parse_event_xml, parse_event_xml_with, Analysis, Analyzer,
    AnalyzerConfig, ProfileTag, TimelineItem, TimelineKind,
};
pub use source::{FakeSource, LogSource, SourceError, Watcher};
