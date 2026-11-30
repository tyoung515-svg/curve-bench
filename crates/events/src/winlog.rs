//! Windows implementation of [`LogSource`]: `EvtQuery` for history, `EvtSubscribe` (pull mode with a
//! signal event) for live records, `EvtRender` to get each record as XML. Read-only: it never clears,
//! writes or exports a log. Reading the System channel works without elevation.

use crate::source::{
    kwhea_xpath, system_xpath, LogSource, SourceError, CHANNEL_KWHEA_ERRORS, CHANNEL_SYSTEM,
};
use chrono::{DateTime, Utc};
use std::ffi::c_void;
use std::time::Duration;
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_ITEMS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::EventLog::{
    EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryForwardDirection, EvtRender,
    EvtRenderEventXml, EvtSubscribe, EvtSubscribeStartAtOldestRecord, EvtSubscribeToFutureEvents,
    EVT_HANDLE,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const ERROR_TIMEOUT_HR: i32 = 0x8007_05B4_u32 as i32; // HRESULT_FROM_WIN32(ERROR_TIMEOUT = 1460)
                                                      // EvtNext on a pull subscription that already answered ERROR_NO_MORE_ITEMS and has not been signalled
                                                      // again fails with ERROR_INVALID_OPERATION (4317). That just means "nothing new".
const ERROR_INVALID_OPERATION_HR: i32 = 0x8007_10DD_u32 as i32;

fn err(what: &str, e: windows::core::Error) -> SourceError {
    SourceError(format!("{what}: {e}"))
}

fn no_more(e: &windows::core::Error) -> bool {
    e.code() == ERROR_NO_MORE_ITEMS.to_hresult()
        || e.code().0 == ERROR_TIMEOUT_HR
        || e.code().0 == ERROR_INVALID_OPERATION_HR
}

/// Render one event handle as XML.
fn render_xml(ev: EVT_HANDLE) -> Result<String, SourceError> {
    let mut used = 0u32;
    let mut props = 0u32;
    // First call only reports the size needed (fails with ERROR_INSUFFICIENT_BUFFER).
    let _ = unsafe {
        EvtRender(
            None,
            ev,
            EvtRenderEventXml.0,
            0,
            None,
            &mut used,
            &mut props,
        )
    };
    if used == 0 {
        return Err(SourceError("EvtRender reported no data".into()));
    }
    let mut buf = vec![0u16; (used as usize).div_ceil(2) + 1];
    unsafe {
        EvtRender(
            None,
            ev,
            EvtRenderEventXml.0,
            (buf.len() * 2) as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut used,
            &mut props,
        )
        .map_err(|e| err("EvtRender", e))?;
    }
    let chars = (used as usize / 2).min(buf.len());
    Ok(String::from_utf16_lossy(&buf[..chars])
        .trim_end_matches('\0')
        .to_string())
}

/// Drain a query/subscription handle into XML strings.
fn drain(handle: EVT_HANDLE, out: &mut Vec<String>) -> Result<(), SourceError> {
    loop {
        let mut events = [0isize; 64];
        let mut returned = 0u32;
        let r = unsafe { EvtNext(handle, &mut events, 0, 0, &mut returned) };
        if let Err(e) = r {
            if no_more(&e) {
                return Ok(());
            }
            return Err(err("EvtNext", e));
        }
        for h in &events[..returned as usize] {
            let ev = EVT_HANDLE(*h);
            let xml = render_xml(ev);
            let _ = unsafe { EvtClose(ev) };
            out.push(xml?);
        }
        if returned == 0 {
            return Ok(());
        }
    }
}

struct Subscription {
    handle: EVT_HANDLE,
}

pub struct WindowsLog {
    signal: HANDLE,
    subs: Vec<Subscription>,
    /// The first `poll` drains once without waiting: records that already exist (replay) or arrived
    /// between subscribing and polling are there before any signal.
    primed: bool,
}

impl WindowsLog {
    /// Open the live subscriptions (events written from now on). `query` can be called before or after;
    /// [`crate::source::Watcher`] drops the overlap by (channel, record id).
    pub fn new() -> Result<Self, SourceError> {
        Self::open(None)
    }

    /// Like [`WindowsLog::new`], but the subscriptions start at the oldest record at or after `since`
    /// (EvtSubscribeStartAtOldestRecord), so `poll` first delivers history, then live records. Used to
    /// test the subscription path against records that already exist.
    pub fn replay_from(since: DateTime<Utc>) -> Result<Self, SourceError> {
        Self::open(Some(since))
    }

    fn open(replay_since: Option<DateTime<Utc>>) -> Result<Self, SourceError> {
        // auto-reset event, shared by the subscriptions
        let signal = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| err("CreateEventW", e))?;
        let mut me = WindowsLog {
            signal,
            subs: vec![],
            primed: false,
        };
        let flags = if replay_since.is_some() {
            EvtSubscribeStartAtOldestRecord.0
        } else {
            EvtSubscribeToFutureEvents.0
        };
        let sub = |channel: &str, xpath: String| unsafe {
            EvtSubscribe(
                None,
                Some(signal),
                &HSTRING::from(channel),
                &HSTRING::from(xpath),
                None,
                None,
                None,
                flags,
            )
        };
        let system = sub(CHANNEL_SYSTEM, system_xpath(replay_since))
            .map_err(|e| err("EvtSubscribe(System)", e))?;
        me.subs.push(Subscription { handle: system });
        // The Kernel-WHEA/Errors channel is optional (older Windows builds may lack it).
        if let Ok(h) = sub(CHANNEL_KWHEA_ERRORS, kwhea_xpath(replay_since)) {
            me.subs.push(Subscription { handle: h });
        }
        Ok(me)
    }

    fn query_channel(channel: &str, xpath: &str, out: &mut Vec<String>) -> Result<(), SourceError> {
        let q = unsafe {
            EvtQuery(
                None,
                &HSTRING::from(channel),
                &HSTRING::from(xpath),
                EvtQueryChannelPath.0 | EvtQueryForwardDirection.0,
            )
        }
        .map_err(|e| err(&format!("EvtQuery({channel})"), e))?;
        let r = drain(q, out);
        let _ = unsafe { EvtClose(q) };
        r
    }
}

impl LogSource for WindowsLog {
    fn query(&mut self, since: Option<DateTime<Utc>>) -> Result<Vec<String>, SourceError> {
        let mut out = Vec::new();
        Self::query_channel(CHANNEL_SYSTEM, &system_xpath(since), &mut out)?;
        // optional channel: a failure here must not hide the System records
        let _ = Self::query_channel(CHANNEL_KWHEA_ERRORS, &kwhea_xpath(since), &mut out);
        Ok(out)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<String>, SourceError> {
        let mut out = Vec::new();
        if !self.primed {
            self.primed = true;
            for s in &self.subs {
                drain(s.handle, &mut out)?;
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
        // Afterwards only call EvtNext once the signal event fires (a second EvtNext right after
        // ERROR_NO_MORE_ITEMS fails with ERROR_INVALID_OPERATION, which `drain` also tolerates).
        let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        let w = unsafe { WaitForSingleObject(self.signal, ms) };
        if w == WAIT_OBJECT_0 {
            for s in &self.subs {
                drain(s.handle, &mut out)?;
            }
        }
        Ok(out)
    }
}

impl Drop for WindowsLog {
    fn drop(&mut self) {
        for s in &self.subs {
            let _ = unsafe { EvtClose(s.handle) };
        }
        let _ = unsafe { CloseHandle(self.signal) };
    }
}
