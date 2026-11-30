//! Generic Windows event-log record, parsed from the XML that `EvtRender`/`wevtutil qe /f:xml` produce.
//! Nothing here knows about WHEA or shutdowns; `analyze` turns records into contract `Event`s.

use chrono::{DateTime, Utc};

/// One `<Data>` element. `name` is `None` for positional data (EventLog 6008 and friends).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataItem {
    pub name: Option<String>,
    pub value: String,
}

#[derive(Debug, Clone)]
pub struct LogRecord {
    pub provider: String,
    pub event_id: u32,
    pub record_id: u64,
    pub channel: String,
    /// `TimeCreated/@SystemTime`, always UTC.
    pub time: DateTime<Utc>,
    /// Windows level: 1 critical, 2 error, 3 warning, 4 info, 5 verbose.
    pub level: u8,
    pub computer: String,
    pub data: Vec<DataItem>,
    /// Decoded `<Binary>` payload, when present.
    pub binary: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordError {
    Xml(String),
    Missing(&'static str),
    BadValue(&'static str, String),
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordError::Xml(e) => write!(f, "bad event XML: {e}"),
            RecordError::Missing(w) => write!(f, "event XML has no <{w}>"),
            RecordError::BadValue(w, v) => write!(f, "event XML has a bad {w}: {v:?}"),
        }
    }
}
impl std::error::Error for RecordError {}

impl LogRecord {
    /// Named data value (`<Data Name="x">`), empty string if present but empty.
    pub fn named(&self, name: &str) -> Option<&str> {
        self.data
            .iter()
            .find(|d| d.name.as_deref() == Some(name))
            .map(|d| d.value.as_str())
    }

    /// Positional data value.
    pub fn nth(&self, i: usize) -> Option<&str> {
        self.data.get(i).map(|d| d.value.as_str())
    }

    /// Named value as an integer; accepts `0x..` hex and plain decimal.
    pub fn named_u64(&self, name: &str) -> Option<u64> {
        parse_int(self.named(name)?)
    }

    /// Named value as an RFC 3339 UTC time.
    pub fn named_time(&self, name: &str) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(self.named(name)?.trim())
            .ok()
            .map(|t| t.with_timezone(&Utc))
    }

    /// Short provider name, e.g. `WHEA-Logger` for `Microsoft-Windows-WHEA-Logger`.
    pub fn short_provider(&self) -> &str {
        self.provider
            .strip_prefix("Microsoft-Windows-")
            .unwrap_or(&self.provider)
    }
}

pub fn parse_int(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

/// Decode a hex string (whitespace ignored). `None` on odd length or a non-hex digit.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    digits
        .chunks(2)
        .map(|p| Some(val(p[0])? << 4 | val(p[1])?))
        .collect()
}

fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

/// Windows localises some dates with left-to-right marks; they are noise for us.
fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(*c, '\u{200e}' | '\u{200f}'))
        .collect()
}

pub fn parse_record(xml: &str) -> Result<LogRecord, RecordError> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| RecordError::Xml(e.to_string()))?;
    let root = doc.root_element();
    if root.tag_name().name() != "Event" {
        return Err(RecordError::Missing("Event"));
    }
    let system = child(root, "System").ok_or(RecordError::Missing("System"))?;

    let provider = child(system, "Provider")
        .and_then(|n| n.attribute("Name"))
        .ok_or(RecordError::Missing("Provider"))?
        .to_string();
    let id_text = child(system, "EventID")
        .and_then(|n| n.text())
        .ok_or(RecordError::Missing("EventID"))?;
    let event_id: u32 = id_text
        .trim()
        .parse()
        .map_err(|_| RecordError::BadValue("EventID", id_text.to_string()))?;
    let time_text = child(system, "TimeCreated")
        .and_then(|n| n.attribute("SystemTime"))
        .ok_or(RecordError::Missing("TimeCreated"))?;
    let time = DateTime::parse_from_rfc3339(time_text)
        .map_err(|_| RecordError::BadValue("SystemTime", time_text.to_string()))?
        .with_timezone(&Utc);
    let record_id = child(system, "EventRecordID")
        .and_then(|n| n.text())
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    let level = child(system, "Level")
        .and_then(|n| n.text())
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(4);
    let channel = child(system, "Channel")
        .and_then(|n| n.text())
        .unwrap_or("")
        .trim()
        .to_string();
    let computer = child(system, "Computer")
        .and_then(|n| n.text())
        .unwrap_or("")
        .trim()
        .to_string();

    let mut data = Vec::new();
    let mut binary = None;
    if let Some(ed) = child(root, "EventData") {
        for n in ed.children().filter(|c| c.is_element()) {
            match n.tag_name().name() {
                "Data" => data.push(DataItem {
                    name: n.attribute("Name").map(str::to_string),
                    value: clean(n.text().unwrap_or("")),
                }),
                "Binary" => binary = hex_decode(n.text().unwrap_or("")),
                _ => {}
            }
        }
    } else if let Some(ud) = child(root, "UserData") {
        // UserData wraps one provider-specific element whose children are the fields.
        if let Some(wrapper) = ud.children().find(|c| c.is_element()) {
            for n in wrapper.children().filter(|c| c.is_element()) {
                data.push(DataItem {
                    name: Some(n.tag_name().name().to_string()),
                    value: clean(n.text().unwrap_or("")),
                });
            }
        }
    }

    Ok(LogRecord {
        provider,
        event_id,
        record_id,
        channel,
        time,
        level,
        computer,
        data,
        binary,
    })
}

/// Split the concatenated output of `wevtutil qe /f:xml` (or a file of one record per line) into records.
pub fn split_events(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<Event") {
        let tail = &rest[start..];
        match tail.find("</Event>") {
            Some(end) => {
                let stop = end + "</Event>".len();
                out.push(&tail[..stop]);
                rest = &tail[stop..];
            }
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_ints() {
        assert_eq!(hex_decode("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(hex_decode("0"), None);
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(parse_int("0x10"), Some(16));
        assert_eq!(parse_int(" 42 "), Some(42));
        assert_eq!(parse_int("x"), None);
    }

    #[test]
    fn parses_a_record() {
        let xml = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Microsoft-Windows-Kernel-General'/><EventID>12</EventID><Level>4</Level><TimeCreated SystemTime='2026-11-30T13:13:52.8591430Z'/><EventRecordID>47493</EventRecordID><Channel>System</Channel><Computer>TESTPC</Computer></System><EventData><Data Name='StartTime'>2026-11-30T13:13:52.5000000Z</Data><Data></Data><Binary>0A0b</Binary></EventData></Event>";
        let r = parse_record(xml).unwrap();
        assert_eq!(r.event_id, 12);
        assert_eq!(r.record_id, 47493);
        assert_eq!(r.short_provider(), "Kernel-General");
        assert_eq!(r.named("StartTime"), Some("2026-11-30T13:13:52.5000000Z"));
        assert_eq!(r.nth(1), Some(""));
        assert_eq!(r.binary, Some(vec![0x0a, 0x0b]));
        assert_eq!(r.time.to_rfc3339(), "2026-11-30T13:13:52.859143+00:00");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_record("not xml").is_err());
        assert!(parse_record("<Foo/>").is_err());
        assert!(matches!(
            parse_record("<Event><System/></Event>"),
            Err(RecordError::Missing("Provider"))
        ));
    }

    #[test]
    fn splits_concatenated_events() {
        let t = "<Event a='1'></Event><Event a='2'></Event>\n<Event a='3'></Event>";
        assert_eq!(split_events(t).len(), 3);
    }
}
