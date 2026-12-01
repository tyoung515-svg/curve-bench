//! Curve Bench ledger: an append-only SQLite store for `LedgerRow`s
//! (`run` / `event` / `profile`), with versioned migrations and an importer for the two JSON ledgers
//! that existed before the app (see [`import`]).
//!
//! * `ledger.append` -> [`Ledger::append`], `ledger.query` -> [`Ledger::query`] (contract in `docs/CONTRACTS.md`)
//! * Rows are never updated or deleted: triggers abort UPDATE and DELETE.
//! * `ts` is kept exactly as given (RFC 3339 with offset); `ts_utc` (unix ms) is what sorting and the
//!   range filters use, so rows written with different offsets still order correctly.
//! * The SQLite engine is bundled (`rusqlite` feature `bundled`): nothing to install.

pub mod import;

use cb_types::LedgerRow;
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

pub const KINDS: [&str; 3] = ["run", "event", "profile"];

/// Ordered schema migrations. `PRAGMA user_version` records how many have been applied; each runs in
/// its own transaction. Add new ones at the end, never edit an applied one.
const MIGRATIONS: &[&str] = &[
    // v1
    r#"
    CREATE TABLE ledger (
        seq     INTEGER PRIMARY KEY AUTOINCREMENT,
        id      TEXT    NOT NULL UNIQUE,
        kind    TEXT    NOT NULL CHECK (kind IN ('run', 'event', 'profile')),
        ts      TEXT    NOT NULL,
        ts_utc  INTEGER NOT NULL,
        profile TEXT,
        data    TEXT    NOT NULL CHECK (json_valid(data)),
        origin  TEXT    NOT NULL DEFAULT 'live'
    );
    CREATE INDEX ledger_kind    ON ledger (kind);
    CREATE INDEX ledger_ts      ON ledger (ts_utc);
    CREATE INDEX ledger_profile ON ledger (profile);
    CREATE TRIGGER ledger_no_update BEFORE UPDATE ON ledger
        BEGIN SELECT RAISE(ABORT, 'ledger rows are append-only'); END;
    CREATE TRIGGER ledger_no_delete BEFORE DELETE ON ledger
        BEGIN SELECT RAISE(ABORT, 'ledger rows are append-only'); END;
    "#,
];

#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// The row is not acceptable (unknown kind, bad timestamp, data not an object).
    Invalid(String),
    /// A row with this id already exists.
    DuplicateId(String),
    /// The database was written by a newer version of Curve Bench.
    SchemaTooNew {
        found: u32,
        supported: u32,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "ledger database error: {e}"),
            Error::Io(e) => write!(f, "ledger i/o error: {e}"),
            Error::Json(e) => write!(f, "ledger json error: {e}"),
            Error::Invalid(m) => write!(f, "invalid ledger row: {m}"),
            Error::DuplicateId(id) => write!(f, "ledger already has a row with id {id:?}"),
            Error::SchemaTooNew { found, supported } => {
                write!(
                    f,
                    "ledger database is schema v{found}, this build supports up to v{supported}"
                )
            }
        }
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Filter for [`Ledger::query`]. Default: every row, newest first, no limit.
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub kind: Option<String>,
    pub profile: Option<String>,
    /// Inclusive bounds on the row time.
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub limit: Option<u32>,
    pub oldest_first: bool,
}

pub struct Ledger {
    conn: Connection,
}

/// `%ProgramData%\CurveBench\ledger.db` on Windows, `/var/lib/curve-bench/ledger.db` elsewhere.
pub fn default_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("CurveBench").join("ledger.db")
    } else {
        PathBuf::from("/var/lib/curve-bench/ledger.db")
    }
}

/// Parse an RFC 3339 timestamp.
pub fn parse_ts(ts: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(ts)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|e| Error::Invalid(format!("ts {ts:?} is not RFC 3339: {e}")))
}

impl Ledger {
    /// Open (creating the file and its folder if needed) and migrate to the current schema.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // WAL lets the app read while benchd appends; ignore engines that refuse it
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        Self::from_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::from_conn(Connection::open_in_memory()?)
    }

    fn from_conn(mut conn: Connection) -> Result<Self> {
        migrate(&mut conn)?;
        Ok(Ledger { conn })
    }

    pub fn schema_version(&self) -> Result<u32> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Append one row. An empty `id` gets a generated one. Returns the id.
    pub fn append(&mut self, row: LedgerRow) -> Result<String> {
        self.append_from(row, "live")
    }

    /// Like [`Ledger::append`], recording where the row came from (`live`, `import:<file>`).
    pub fn append_from(&mut self, row: LedgerRow, origin: &str) -> Result<String> {
        let tx = self.conn.transaction()?;
        let id = insert(&tx, row, origin, false)?.0;
        tx.commit()?;
        Ok(id)
    }

    /// Append many rows atomically; rows whose id is already present are skipped.
    /// Returns (ids inserted, ids skipped).
    pub fn append_many_ignoring_existing(
        &mut self,
        rows: Vec<(LedgerRow, String)>,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let tx = self.conn.transaction()?;
        let (mut added, mut skipped) = (vec![], vec![]);
        for (row, origin) in rows {
            let (id, inserted) = insert(&tx, row, &origin, true)?;
            if inserted {
                added.push(id);
            } else {
                skipped.push(id);
            }
        }
        tx.commit()?;
        Ok((added, skipped))
    }

    /// Append a contract [`cb_types::Event`] as an `event` row unless a row with its id exists.
    /// Event ids are stable per log record, so re-reading the event log never duplicates a row.
    /// Returns whether a row was added.
    pub fn append_event_if_new(&mut self, e: &cb_types::Event) -> Result<bool> {
        let (added, _) =
            self.append_many_ignoring_existing(vec![(row_from_event(e), "live".to_string())])?;
        Ok(!added.is_empty())
    }

    pub fn get(&self, id: &str) -> Result<Option<LedgerRow>> {
        let r = self
            .conn
            .query_row(
                "SELECT id, kind, ts, profile, data FROM ledger WHERE id = ?1",
                params![id],
                row_from_sql,
            )
            .optional()?;
        r.map(finish_row).transpose()
    }

    pub fn origin_of(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT origin FROM ledger WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn query(&self, q: &Query) -> Result<Vec<LedgerRow>> {
        let mut sql = String::from("SELECT id, kind, ts, profile, data FROM ledger");
        let mut conds: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(k) = &q.kind {
            args.push(k.clone().into());
            conds.push(format!("kind = ?{}", args.len()));
        }
        if let Some(p) = &q.profile {
            args.push(p.clone().into());
            conds.push(format!("profile = ?{}", args.len()));
        }
        if let Some(t) = q.since {
            args.push(t.timestamp_millis().into());
            conds.push(format!("ts_utc >= ?{}", args.len()));
        }
        if let Some(t) = q.until {
            args.push(t.timestamp_millis().into());
            conds.push(format!("ts_utc <= ?{}", args.len()));
        }
        if !conds.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conds.join(" AND "));
        }
        sql.push_str(if q.oldest_first {
            " ORDER BY ts_utc ASC, seq ASC"
        } else {
            " ORDER BY ts_utc DESC, seq DESC"
        });
        if let Some(n) = q.limit {
            sql.push_str(&format!(" LIMIT {n}"));
        }
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(args.iter()), row_from_sql)?;
        rows.map(|r| finish_row(r?)).collect()
    }

    pub fn count(&self, kind: Option<&str>) -> Result<u64> {
        let n: i64 = match kind {
            Some(k) => self.conn.query_row(
                "SELECT COUNT(*) FROM ledger WHERE kind = ?1",
                params![k],
                |r| r.get(0),
            )?,
            None => self
                .conn
                .query_row("SELECT COUNT(*) FROM ledger", [], |r| r.get(0))?,
        };
        Ok(n as u64)
    }

    /// When each profile that was actually run took effect, oldest first: input for the events crate's
    /// `ProfileTag::Timeline`. Drafts (never entered) are left out.
    pub fn profile_timeline(&self) -> Result<Vec<(DateTime<Utc>, String)>> {
        let rows = self.query(&Query {
            kind: Some("profile".into()),
            oldest_first: true,
            ..Default::default()
        })?;
        let mut out: Vec<(DateTime<Utc>, String)> =
            rows.iter().filter_map(profile_effective).collect();
        out.sort_by_key(|(t, _)| *t);
        Ok(out)
    }

    /// When each memory boot (`M0`, `M1`...) took effect, oldest first. Kept apart from [`Ledger::profile_timeline`] so a
    /// memory boot never becomes the CPU profile that runs and events are tagged with.
    pub fn memory_timeline(&self) -> Result<Vec<(DateTime<Utc>, String)>> {
        let rows = self.query(&Query {
            kind: Some("profile".into()),
            oldest_first: true,
            ..Default::default()
        })?;
        let mut out: Vec<(DateTime<Utc>, String)> =
            rows.iter().filter_map(memory_effective).collect();
        out.sort_by_key(|(t, _)| *t);
        Ok(out)
    }

    /// Append a correction that retags run `target` to profile `to` (see [`retag_row`]). The run row itself is untouched.
    /// Returns the correction's id.
    pub fn retag_run(&mut self, target: &str, to: &str, reason: &str, ts: &str) -> Result<String> {
        let row = self
            .get(target)?
            .ok_or_else(|| Error::Invalid(format!("no row {target:?}")))?;
        let c = retag_row(&row, to, reason, ts)?;
        self.append(c)
    }

    /// The profile each run is tagged with once corrections are applied: the latest retag of a run wins (by ts, then by
    /// insertion order). Runs without a correction keep their own tag. `(run id -> profile)` for runs that were retagged.
    pub fn retags(&self) -> Result<std::collections::BTreeMap<String, String>> {
        let rows = self.query(&Query {
            kind: Some("event".into()),
            oldest_first: true,
            ..Default::default()
        })?;
        let mut out = std::collections::BTreeMap::new();
        for r in rows.iter().filter(|r| is_retag(r)) {
            if let (Some(t), Some(to)) = (r.data.get("target").and_then(|v| v.as_str()), r.data.get("to").and_then(|v| v.as_str())) {
                out.insert(t.to_string(), to.to_string());
            }
        }
        Ok(out)
    }
}

/// A contract Event as a ledger row: `kind: "event"`, `data` = the event as it goes over the wire.
pub fn row_from_event(e: &cb_types::Event) -> LedgerRow {
    LedgerRow {
        id: e.id.clone(),
        kind: "event".into(),
        ts: e.ts.clone(),
        profile: e.profile.clone(),
        data: serde_json::to_value(e).expect("Event serialises"),
    }
}

/// Profile statuses that mean "written down but never entered in BIOS": such a row is not in effect.
pub const NOT_IN_EFFECT: [&str; 2] = ["draft", "planned"];

/// Whether a row belongs to the memory domain (`data.domain == "memory"`): memory boots `M0`, `M1`... and their notes,
/// memory test runs. They are kept off the CPU profile timeline and get their own [`Ledger::memory_timeline`].
pub fn is_memory(row: &LedgerRow) -> bool {
    row.data.get("domain").and_then(|d| d.as_str()) == Some("memory")
}

/// The name a profile row stands for: `profile`, else `data.name`, else the row id (`C12-r2` is a revision of `C12`).
pub fn profile_name(row: &LedgerRow) -> String {
    row.profile
        .clone()
        .filter(|p| !p.trim().is_empty())
        .or_else(|| row.data.get("name").and_then(|n| n.as_str()).map(str::to_string).filter(|n| !n.trim().is_empty()))
        .unwrap_or_else(|| row.id.clone())
}

fn effective_at(row: &LedgerRow) -> Option<DateTime<Utc>> {
    let pick =
        |v: Option<&serde_json::Value>| v.and_then(|s| s.as_str()).and_then(|s| parse_ts(s).ok());
    pick(row.data.get("public").and_then(|p| p.get("when_ts")))
        .or_else(|| pick(row.data.get("enteredAt")))
        .or_else(|| parse_ts(&row.ts).ok())
}

fn not_in_effect(row: &LedgerRow) -> bool {
    row.data.get("status").and_then(|s| s.as_str()).is_some_and(|s| NOT_IN_EFFECT.contains(&s))
}

/// `(effective since, profile name)` for a CPU profile row, or `None` for a row that is not on the CPU timeline: a draft
/// or planned profile (never entered), or a memory boot (`data.domain == "memory"`, see [`memory_effective`]).
/// Precedence: the boot time the profile took effect (`public.when_ts`, verified against the Kernel-General 12
/// boot records), then `enteredAt`, then the row's own `ts`.
pub fn profile_effective(row: &LedgerRow) -> Option<(DateTime<Utc>, String)> {
    if row.kind != "profile" || not_in_effect(row) || is_memory(row) {
        return None;
    }
    Some((effective_at(row)?, profile_name(row)))
}

/// `(effective since, boot name)` for a memory boot row (`kind: "profile"`, `data.domain: "memory"`), same time precedence
/// as [`profile_effective`]; `None` for anything else, or a memory row marked draft/planned.
pub fn memory_effective(row: &LedgerRow) -> Option<(DateTime<Utc>, String)> {
    if row.kind != "profile" || !is_memory(row) || not_in_effect(row) {
        return None;
    }
    Some((effective_at(row)?, profile_name(row)))
}

/// The newest entry of a timeline in effect at `t` (the last one that took effect at or before it).
pub fn in_effect_at(timeline: &[(DateTime<Utc>, String)], t: DateTime<Utc>) -> Option<String> {
    timeline.iter().filter(|(at, _)| *at <= t).max_by_key(|(at, _)| *at).map(|(_, n)| n.clone())
}

/// A correction that retags a run's profile, appended as its own `event` row (the ledger never updates a row).
/// `data`: `{correction: "retag", target, from, to, reason}`; `profile` = the corrected name.
pub fn retag_row(target: &LedgerRow, to: &str, reason: &str, ts: &str) -> Result<LedgerRow> {
    if target.kind != "run" {
        return Err(Error::Invalid(format!("{} is a {} row; only runs are retagged", target.id, target.kind)));
    }
    let to = to.trim();
    if to.is_empty() {
        return Err(Error::Invalid("the new profile name is empty".into()));
    }
    if reason.trim().is_empty() {
        return Err(Error::Invalid("a retag needs a reason".into()));
    }
    Ok(LedgerRow {
        id: String::new(),
        kind: "event".into(),
        ts: ts.to_string(),
        profile: Some(to.to_string()),
        data: serde_json::json!({
            "correction": "retag",
            "target": target.id,
            "from": target.profile,
            "to": to,
            "reason": reason.trim(),
        }),
    })
}

/// Whether an event row is a retag correction (see [`retag_row`]).
pub fn is_retag(row: &LedgerRow) -> bool {
    row.kind == "event" && row.data.get("correction").and_then(|c| c.as_str()) == Some("retag")
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let found: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let supported = MIGRATIONS.len() as u32;
    if found > supported {
        return Err(Error::SchemaTooNew { found, supported });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
        tx.commit()?;
    }
    Ok(())
}

fn validate(row: &LedgerRow) -> Result<i64> {
    if !KINDS.contains(&row.kind.as_str()) {
        return Err(Error::Invalid(format!(
            "kind {:?} is not one of run, event, profile",
            row.kind
        )));
    }
    if !row.data.is_object() {
        return Err(Error::Invalid("data must be a JSON object".into()));
    }
    Ok(parse_ts(&row.ts)?.timestamp_millis())
}

/// Insert inside a transaction. With `ignore_existing`, a duplicate id is skipped instead of an error.
fn insert(
    tx: &rusqlite::Transaction<'_>,
    mut row: LedgerRow,
    origin: &str,
    ignore_existing: bool,
) -> Result<(String, bool)> {
    let ts_utc = validate(&row)?;
    if row.id.trim().is_empty() {
        let next: i64 = tx.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM ledger", [], |r| {
            r.get(0)
        })?;
        row.id = format!("{}-{}-{:04}", row.kind, ts_utc, next);
    }
    let data = serde_json::to_string(&row.data)?;
    let sql = if ignore_existing {
        "INSERT OR IGNORE INTO ledger (id, kind, ts, ts_utc, profile, data, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
    } else {
        "INSERT INTO ledger (id, kind, ts, ts_utc, profile, data, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
    };
    match tx.execute(
        sql,
        params![row.id, row.kind, row.ts, ts_utc, row.profile, data, origin],
    ) {
        Ok(n) => Ok((row.id, n == 1)),
        Err(e) => {
            let constraint = matches!(&e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation);
            if constraint && id_exists(tx, &row.id)? {
                Err(Error::DuplicateId(row.id))
            } else {
                Err(e.into())
            }
        }
    }
}

fn id_exists(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<bool> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM ledger WHERE id = ?1",
            params![id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

type RawRow = (String, String, String, Option<String>, String);

fn row_from_sql(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

fn finish_row((id, kind, ts, profile, data): RawRow) -> Result<LedgerRow> {
    Ok(LedgerRow {
        id,
        kind,
        ts,
        profile,
        data: serde_json::from_str(&data)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, kind: &str, ts: &str, profile: Option<&str>) -> LedgerRow {
        LedgerRow {
            id: id.into(),
            kind: kind.into(),
            ts: ts.into(),
            profile: profile.map(String::from),
            data: json!({"note": id}),
        }
    }

    #[test]
    fn append_get_query_roundtrip() {
        let mut l = Ledger::open_in_memory().unwrap();
        assert_eq!(l.schema_version().unwrap(), 1);
        l.append(row("a", "run", "2026-11-30T20:00:00+07:00", Some("C8")))
            .unwrap();
        l.append(row("b", "event", "2026-11-30T13:30:00Z", Some("C9")))
            .unwrap(); // 20:30 local, later than a
        l.append(row("c", "run", "2026-11-30T21:00:00+07:00", Some("C9")))
            .unwrap();
        assert_eq!(l.get("a").unwrap().unwrap().profile.as_deref(), Some("C8"));
        assert!(l.get("zzz").unwrap().is_none());
        let ids = |q: Query| {
            l.query(&q)
                .unwrap()
                .into_iter()
                .map(|r| r.id)
                .collect::<Vec<_>>()
        };
        // newest first, ordered by instant, not by text
        assert_eq!(ids(Query::default()), ["c", "b", "a"]);
        assert_eq!(
            ids(Query {
                oldest_first: true,
                ..Default::default()
            }),
            ["a", "b", "c"]
        );
        assert_eq!(
            ids(Query {
                kind: Some("run".into()),
                ..Default::default()
            }),
            ["c", "a"]
        );
        assert_eq!(
            ids(Query {
                profile: Some("C9".into()),
                limit: Some(1),
                ..Default::default()
            }),
            ["c"]
        );
        assert_eq!(
            ids(Query {
                since: Some(parse_ts("2026-11-30T13:15:00Z").unwrap()),
                ..Default::default()
            }),
            ["c", "b"]
        );
        assert_eq!(
            ids(Query {
                until: Some(parse_ts("2026-11-30T13:00:00Z").unwrap()),
                ..Default::default()
            }),
            ["a"]
        );
        assert_eq!(l.count(None).unwrap(), 3);
        assert_eq!(l.count(Some("run")).unwrap(), 2);
    }

    #[test]
    fn ts_is_stored_as_given() {
        let mut l = Ledger::open_in_memory().unwrap();
        l.append(row("a", "run", "2026-11-30T20:00:00+07:00", None))
            .unwrap();
        assert_eq!(l.get("a").unwrap().unwrap().ts, "2026-11-30T20:00:00+07:00");
    }

    #[test]
    fn generated_ids_and_duplicates() {
        let mut l = Ledger::open_in_memory().unwrap();
        let a = l
            .append(row("", "run", "2026-11-30T20:00:00+07:00", None))
            .unwrap();
        let b = l
            .append(row(" ", "run", "2026-11-30T20:00:00+07:00", None))
            .unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with("run-"));
        l.append(row("x", "event", "2026-11-30T20:00:00+07:00", None))
            .unwrap();
        assert!(
            matches!(l.append(row("x", "run", "2026-11-30T20:00:00+07:00", None)), Err(Error::DuplicateId(id)) if id == "x")
        );
        assert_eq!(l.count(None).unwrap(), 3);
    }

    #[test]
    fn rejects_bad_rows() {
        let mut l = Ledger::open_in_memory().unwrap();
        assert!(matches!(
            l.append(row("a", "bogus", "2026-11-30T20:00:00+07:00", None)),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            l.append(row("a", "run", "yesterday", None)),
            Err(Error::Invalid(_))
        ));
        let mut r = row("a", "run", "2026-11-30T20:00:00+07:00", None);
        r.data = json!([1, 2]);
        assert!(matches!(l.append(r), Err(Error::Invalid(_))));
        assert_eq!(l.count(None).unwrap(), 0);
    }

    #[test]
    fn append_only_is_enforced_by_the_database() {
        let mut l = Ledger::open_in_memory().unwrap();
        l.append(row("a", "run", "2026-11-30T20:00:00+07:00", None))
            .unwrap();
        let upd = l
            .conn
            .execute("UPDATE ledger SET profile = 'X' WHERE id = 'a'", []);
        assert!(upd.unwrap_err().to_string().contains("append-only"));
        let del = l.conn.execute("DELETE FROM ledger WHERE id = 'a'", []);
        assert!(del.unwrap_err().to_string().contains("append-only"));
        assert_eq!(l.count(None).unwrap(), 1);
    }

    #[test]
    fn file_database_persists_and_migrations_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ledger.db");
        {
            let mut l = Ledger::open(&path).unwrap();
            l.append(row("a", "run", "2026-11-30T20:00:00+07:00", None))
                .unwrap();
        }
        let l = Ledger::open(&path).unwrap();
        assert_eq!(l.schema_version().unwrap(), 1);
        assert_eq!(l.count(None).unwrap(), 1);
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        Ledger::open(&path).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 99")
            .unwrap();
        assert!(matches!(
            Ledger::open(&path),
            Err(Error::SchemaTooNew {
                found: 99,
                supported: 1
            })
        ));
    }

    #[test]
    fn the_contract_fixture_appends() {
        let text = std::fs::read_to_string(format!(
            "{}/../../fixtures/json/ledger.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let rows: Vec<LedgerRow> = serde_json::from_str(&text).unwrap();
        let mut l = Ledger::open_in_memory().unwrap();
        for r in rows.clone() {
            l.append(r).unwrap();
        }
        for r in &rows {
            let back = l.get(&r.id).unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(&back).unwrap(),
                serde_json::to_value(r).unwrap()
            );
        }
    }

    #[test]
    fn events_append_once() {
        let text = std::fs::read_to_string(format!(
            "{}/../../fixtures/json/events.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let events: Vec<cb_types::Event> = serde_json::from_str(&text).unwrap();
        let mut l = Ledger::open_in_memory().unwrap();
        for e in &events {
            assert!(l.append_event_if_new(e).unwrap());
        }
        for e in &events {
            assert!(
                !l.append_event_if_new(e).unwrap(),
                "second append of {} must be a no-op",
                e.id
            );
        }
        assert_eq!(l.count(Some("event")).unwrap(), 2);
        let row = l.get("ev-20261130-kp41-2001").unwrap().unwrap();
        assert_eq!(row.profile.as_deref(), Some("C8"));
        assert_eq!(row.data["kind"], "unclean_shutdown");
        let back: cb_types::Event = serde_json::from_value(row.data).unwrap();
        assert_eq!(back.level, cb_types::Level::Fail);
    }

    #[test]
    fn default_path_shape() {
        let p = default_path();
        assert!(
            p.ends_with(if cfg!(windows) {
                r"CurveBench\ledger.db"
            } else {
                "curve-bench/ledger.db"
            }),
            "{p:?}"
        );
    }
    fn prof(id: &str, ts: &str, profile: Option<&str>, data: serde_json::Value) -> LedgerRow {
        LedgerRow { id: id.into(), kind: "profile".into(), ts: ts.into(), profile: profile.map(String::from), data }
    }

    /// The shapes seen in the owner's ledger on 2026-12-01: a planned C11, revisions `C12-entered` / `C12-r2` of C12,
    /// and the memory boot M0 imported as a profile row with `domain: "memory"`.
    fn owner_like() -> Ledger {
        let mut l = Ledger::open_in_memory().unwrap();
        for r in [
            prof("C9", "2026-11-30T20:00:00+07:00", None, json!({"status": "entered", "public": {"when_ts": "2026-11-30T20:13:00+07:00"}})),
            prof("M0", "2026-11-30T13:00:00+07:00", None, json!({"domain": "memory", "rate": 5600, "public": {"when_ts": "2026-11-30T13:42:00+07:00"}})),
            prof("C10", "2026-12-01T10:00:00+07:00", None, json!({"status": "testing"})),
            prof("C11", "2026-12-01T15:00:00+07:00", None, json!({"status": "planned"})),
            prof("C12-entered", "2026-12-01T17:00:00+07:00", Some("C12"), json!({"status": "testing"})),
            prof("C12-r2", "2026-12-01T18:30:00+07:00", Some("C12"), json!({"status": "draft"})),
            prof("C14", "2026-12-01T19:40:00+07:00", None, json!({"status": "testing", "enteredAt": "2026-12-01T19:50:12+07:00"})),
            prof("M1", "2026-12-02T09:00:00+07:00", None, json!({"domain": "memory", "rate": 5600})),
        ] {
            l.append(r).unwrap();
        }
        l
    }

    #[test]
    fn planned_drafts_and_memory_boots_are_not_on_the_cpu_timeline() {
        let l = owner_like();
        let names: Vec<String> = l.profile_timeline().unwrap().into_iter().map(|(_, n)| n).collect();
        assert_eq!(names, ["C9", "C10", "C12", "C14"]);
        let mem: Vec<String> = l.memory_timeline().unwrap().into_iter().map(|(_, n)| n).collect();
        assert_eq!(mem, ["M0", "M1"]);
        // C14 took effect when it was entered, not when it was written
        let tl = l.profile_timeline().unwrap();
        assert_eq!(tl.last().unwrap().0, parse_ts("2026-12-01T19:50:12+07:00").unwrap());
    }

    #[test]
    fn a_run_between_planned_c11_and_c12_is_c10() {
        let l = owner_like();
        let tl = l.profile_timeline().unwrap();
        // the 15:49 and 15:55 probes of 2026-12-01 were tagged C11 by the old rule
        assert_eq!(in_effect_at(&tl, parse_ts("2026-12-01T15:49:30+07:00").unwrap()).as_deref(), Some("C10"));
        assert_eq!(in_effect_at(&tl, parse_ts("2026-12-01T18:45:00+07:00").unwrap()).as_deref(), Some("C12"));
        // an unclean shutdown on 2026-11-30 at 14:00 belongs to the CPU profile before C9 (none here), never to M0
        assert_eq!(in_effect_at(&tl, parse_ts("2026-11-30T14:00:00+07:00").unwrap()), None);
        let mt = l.memory_timeline().unwrap();
        assert_eq!(in_effect_at(&mt, parse_ts("2026-11-30T14:00:00+07:00").unwrap()).as_deref(), Some("M0"));
    }

    #[test]    fn profile_name_prefers_the_profile_field_then_the_name() {
        assert_eq!(profile_name(&prof("C12-r2", "2026-12-01T18:30:00+07:00", Some("C12"), json!({}))), "C12");
        assert_eq!(profile_name(&prof("x1", "2026-12-01T18:30:00+07:00", None, json!({"name": "C13"}))), "C13");
        assert_eq!(profile_name(&prof("C9", "2026-12-01T18:30:00+07:00", Some(" "), json!({}))), "C9");
    }

    #[test]
    fn retag_is_an_appended_correction_and_the_run_is_untouched() {
        let mut l = owner_like();
        let mut run = row("run-run-20261201-154930-1", "run", "2026-12-01T15:52:00+07:00", Some("C11"));
        run.data = json!({"test": "probe", "result": "pass"});
        l.append(run.clone()).unwrap();
        let before = l.count(None).unwrap();
        let id = l.retag_run(&run.id, "C10", "C11 was planned, never entered", "2026-12-02T08:00:00+07:00").unwrap();
        assert_eq!(l.count(None).unwrap(), before + 1);
        assert_eq!(serde_json::to_value(l.get(&run.id).unwrap().unwrap()).unwrap(), serde_json::to_value(&run).unwrap());
        let c = l.get(&id).unwrap().unwrap();
        assert!(is_retag(&c));
        assert_eq!((c.kind.as_str(), c.profile.as_deref()), ("event", Some("C10")));
        assert_eq!(c.data["from"], "C11");
        assert_eq!(c.data["target"], run.id);
        // a later correction wins
        l.retag_run(&run.id, "C10b", "second look", "2026-12-02T09:00:00+07:00").unwrap();
        assert_eq!(l.retags().unwrap().get(&run.id).map(String::as_str), Some("C10b"));
        // refused: unknown row, a non-run row, empty name or reason
        assert!(l.retag_run("nope", "C10", "r", "2026-12-02T09:00:00+07:00").is_err());
        assert!(l.retag_run("C10", "C9", "r", "2026-12-02T09:00:00+07:00").is_err());
        assert!(l.retag_run(&run.id, " ", "r", "2026-12-02T09:00:00+07:00").is_err());
        assert!(l.retag_run(&run.id, "C10", " ", "2026-12-02T09:00:00+07:00").is_err());
    }
}

