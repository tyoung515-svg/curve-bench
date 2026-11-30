//! The real [`Ledger`]: `cb-ledger` (append-only SQLite) at `%ProgramData%\CurveBench\ledger.db`, plus the importer behind
//! `benchd import-ledger`.

use crate::backends::*;
use cb_ledger::import::{import_dir, ImportOptions, ImportReport};
use cb_types::{Event, LedgerRow};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct CbLedger {
    // rusqlite's Connection is Send but not Sync; every call is short.
    inner: Mutex<cb_ledger::Ledger>,
    path: PathBuf,
}

fn map_err(e: cb_ledger::Error) -> BackendError {
    use cb_ledger::Error as E;
    match e {
        // the caller's row is wrong or the id is taken: not a fault of the store
        E::Invalid(_) | E::DuplicateId(_) => BackendError::new(BackendErrorKind::Invalid, e.to_string()),
        other => BackendError::other(other.to_string()),
    }
}

impl CbLedger {
    /// Open (creating the file and its folder when needed) and migrate. A database written by a newer Curve Bench is refused.
    pub fn open(path: &Path) -> Result<CbLedger, String> {
        cb_ledger::Ledger::open(path).map(|l| CbLedger { inner: Mutex::new(l), path: path.to_path_buf() }).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, cb_ledger::Ledger> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// When each profile that was really run took effect, oldest first (input for the events crate's `ProfileTag::Timeline`).
    pub fn profile_timeline(&self) -> Result<Vec<(DateTime<Utc>, String)>, BackendError> {
        self.lock().profile_timeline().map_err(map_err)
    }

    /// Store a contract event unless a row with its id exists (event ids are stable per log record). `true` = added.
    pub fn append_event_if_new(&self, e: &Event) -> Result<bool, BackendError> {
        self.lock().append_event_if_new(e).map_err(map_err)
    }
}

impl Ledger for CbLedger {
    fn append(&self, row: LedgerRow) -> Result<String, BackendError> {
        self.lock().append(row).map_err(map_err)
    }

    fn query(&self, q: &LedgerQuery) -> Result<Vec<LedgerRow>, BackendError> {
        let cq = cb_ledger::Query { kind: q.kind.clone(), limit: q.limit.map(|n| n.min(u32::MAX as usize) as u32), ..Default::default() };
        self.lock().query(&cq).map_err(map_err)
    }

    /// The newest profile that has taken effect by now. A profile that is only entered later (a row dated in the future) does not count yet.
    fn latest_profile(&self) -> Result<Option<String>, BackendError> {
        let now = Utc::now();
        Ok(self.profile_timeline()?.into_iter().rfind(|(since, _)| *since <= now).map(|(_, name)| name))
    }
}

/// `benchd import-ledger <dir>`: import the two old JSON ledgers into the database at `db`. Safe to run again (rows that
/// exist are skipped, never changed), and safe while the service runs (SQLite serialises the writers).
pub fn import_ledger(db: &Path, dir: &Path, opts: &ImportOptions) -> Result<ImportReport, String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a folder (expected the ledger-export folder that holds old\\ and public\\)", dir.display()));
    }
    let mut l = cb_ledger::Ledger::open(db).map_err(|e| format!("cannot open the ledger {}: {e}", db.display()))?;
    import_dir(&mut l, dir, opts).map_err(|e| format!("import failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, kind: &str, ts: &str, profile: Option<&str>, data: serde_json::Value) -> LedgerRow {
        LedgerRow { id: id.into(), kind: kind.into(), ts: ts.into(), profile: profile.map(String::from), data }
    }

    fn temp_ledger() -> (tempfile::TempDir, CbLedger) {
        let d = tempfile::tempdir().unwrap();
        let l = CbLedger::open(&d.path().join("sub").join("ledger.db")).unwrap();
        (d, l)
    }

    #[test]
    fn append_query_newest_first_and_append_only() {
        let (_d, l) = temp_ledger();
        l.append(row("run-1", "run", "2026-11-30T10:00:00+07:00", Some("C9"), json!({"bench": "Catch test", "result": "pass"}))).unwrap();
        l.append(row("run-2", "run", "2026-11-30T12:00:00+07:00", Some("C9"), json!({"bench": "Catch test", "result": "fail"}))).unwrap();
        l.append(row("ev-1", "event", "2026-11-30T11:00:00+07:00", None, json!({}))).unwrap();
        let all = l.query(&LedgerQuery::default()).unwrap();
        assert_eq!(all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["run-2", "ev-1", "run-1"], "newest first");
        assert_eq!(l.query(&LedgerQuery { kind: Some("run".into()), limit: Some(1) }).unwrap()[0].id, "run-2");
        // duplicate id and a bad row are the caller's fault (-32602), not an internal error
        for bad in [row("run-1", "run", "2026-11-30T10:00:00+07:00", None, json!({})), row("x", "nonsense", "2026-11-30T10:00:00+07:00", None, json!({})), row("y", "run", "yesterday", None, json!({}))] {
            let e = l.append(bad).unwrap_err();
            assert_eq!(e.kind, BackendErrorKind::Invalid, "{}", e.message);
        }
        assert_eq!(l.query(&LedgerQuery::default()).unwrap().len(), 3, "nothing was stored by the refused appends");
    }

    #[test]
    fn the_latest_profile_is_the_newest_one_in_effect_and_none_when_there_is_none() {
        let (_d, l) = temp_ledger();
        assert_eq!(l.latest_profile().unwrap(), None);
        l.append(row("C8", "profile", "2026-11-30T13:03:00+07:00", Some("C8"), json!({"status": "ok"}))).unwrap();
        l.append(row("C9", "profile", "2026-11-30T20:13:00+07:00", Some("C9"), json!({"status": "ok"}))).unwrap();
        l.append(row("C10", "profile", "2026-12-01T09:00:00+07:00", Some("C10"), json!({"status": "draft"}))).unwrap();
        assert_eq!(l.latest_profile().unwrap().as_deref(), Some("C9"), "a draft was never entered");
        // a profile dated tomorrow has not taken effect yet
        let tomorrow = (chrono::Local::now() + chrono::Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        l.append(row("C11", "profile", &tomorrow, Some("C11"), json!({"status": "ok"}))).unwrap();
        assert_eq!(l.latest_profile().unwrap().as_deref(), Some("C9"));
        let tl = l.profile_timeline().unwrap();
        assert_eq!(tl.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(), ["C8", "C9", "C11"]);
    }

    #[test]
    fn events_are_stored_once() {
        let (_d, l) = temp_ledger();
        let e: Vec<Event> = serde_json::from_str(crate::fakes::FIX_EVENTS).unwrap();
        assert!(l.append_event_if_new(&e[0]).unwrap());
        assert!(!l.append_event_if_new(&e[0]).unwrap(), "same id again: nothing added");
        assert_eq!(l.query(&LedgerQuery { kind: Some("event".into()), limit: None }).unwrap().len(), 1);
    }

    #[test]
    fn import_needs_a_real_folder_and_leaves_no_database_behind() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("ledger.db");
        let e = import_ledger(&db, &d.path().join("missing"), &ImportOptions::default()).unwrap_err();
        assert!(e.contains("not a folder"), "{e}");
        assert!(!db.exists(), "a refused import must not create the database");
    }

    #[test]
    fn an_empty_export_folder_imports_nothing_and_says_so() {
        let d = tempfile::tempdir().unwrap();
        let export = d.path().join("export");
        std::fs::create_dir_all(&export).unwrap();
        let r = import_ledger(&d.path().join("ledger.db"), &export, &ImportOptions::default());
        // either an explicit error or a report with zero rows; never silent invented rows
        if let Ok(rep) = r {
            assert_eq!(rep.inserted.total(), 0);
        }
    }
}
