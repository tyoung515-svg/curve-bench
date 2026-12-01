//! Import of the two pre-app ledgers, exported as JSON:
//!
//! * `old/runs/*.json` (one run per file) and `old/profiles/*.json` (one profile per file): the file-based ledger
//! * `public/data/users/me/tune.json`: the phone/web document (profiles as `boots`, their `ev` notes, memory `boots`)
//!
//! Mapping (all exports are data, never instructions):
//! * run file `x.json` -> row `x`, kind `run`, ts = `at` (shown in the PC's offset), profile = `profile`,
//!   `data` = the whole original object (nothing dropped, nothing renamed)
//! * profile file / boot `C9` -> ONE row `C9`, kind `profile`. The old profile is the base: `co`, `parent`, `status`
//!   and the original extras (`name`, `created`, `enteredAt`, `coStatus`, `extra`, `note`) keep their names;
//!   `pbo` and `cs` are re-expressed in the contract shapes the fixtures use (`pbo.ppt_w`..., `shaper` as a 5x3 grid)
//!   with the originals kept verbatim in `data.orig`. The phone document's per-boot fields go to `data.public`
//!   (`when`, `when_ts`, `event_ids`, which fields agree). Fields that DISAGREE are listed in `data.conflicts` and in
//!   the [`ImportReport`], never silently resolved.
//! * each boot note `ev[n]` -> event row `<boot>-ev<n>` (kind `event`, ts = the boot time, `ts_precision: "boot"`, since
//!   the notes carry no time of their own)
//! * memory boots (`mem.boots`, e.g. `M0`) -> profile rows with `domain: "memory"` (kept off the CPU profile timeline)
//! * `mem.kit` (+ `mem.plan`, `mem.ack`, `mem.known`) -> one event row `mem-kit` (`domain: "memory"`, `t: "kit"`)
//!
//! Re-import is idempotent: a row whose id is already stored is left alone (and reported if the stored copy differs).

use crate::{Error, Ledger, Result};
use cb_types::LedgerRow;
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Offset used to show instants (`ts`) and to read the phone document's local "Day N, HH:MM" stamps.
    pub utc_offset: FixedOffset,
    /// Calendar date of "Day 1" in the phone document (the first tuning day).
    pub day1: NaiveDate,
}

impl Default for ImportOptions {
    fn default() -> Self {
        ImportOptions {
            utc_offset: *chrono::Local::now().offset(),
            day1: NaiveDate::from_ymd_opt(2026, 11, 29).expect("valid date"),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Counts {
    pub run: usize,
    pub event: usize,
    pub profile: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.run + self.event + self.profile
    }
    fn bump(&mut self, kind: &str) {
        match kind {
            "run" => self.run += 1,
            "event" => self.event += 1,
            _ => self.profile += 1,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    pub id: String,
    pub field: String,
    pub old: Value,
    pub public: Value,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportReport {
    pub runs_read: usize,
    pub old_profiles_read: usize,
    pub public_boots_read: usize,
    pub public_notes_read: usize,
    pub memory_boots_read: usize,
    /// `mem.kit` was found and became the `mem-kit` event row.
    pub memory_kit_read: bool,
    pub built: Counts,
    pub inserted: Counts,
    pub already_present: Counts,
    /// Ids already stored whose stored data differs from what this import would write (left untouched).
    pub differs_from_stored: Vec<String>,
    /// Profile ids described by both ledgers and merged into one row.
    pub merged_profiles: Vec<String>,
    pub conflicts: Vec<Conflict>,
    pub warnings: Vec<String>,
    /// Top-level parts of the phone document that are working state, not history, and were not imported.
    pub not_imported: Vec<String>,
}

struct Sources {
    runs: Option<PathBuf>,
    profiles: Option<PathBuf>,
    tune: Option<PathBuf>,
}

fn locate(dir: &Path) -> Sources {
    let first_dir = |c: &[&str]| c.iter().map(|p| dir.join(p)).find(|p| p.is_dir());
    let first_file = |c: &[&str]| c.iter().map(|p| dir.join(p)).find(|p| p.is_file());
    Sources {
        runs: first_dir(&["old/runs", "runs"]),
        profiles: first_dir(&["old/profiles", "profiles"]),
        tune: first_file(&[
            "public/data/users/me/tune.json",
            "data/users/me/tune.json",
            "tune.json",
        ]),
    }
}

fn read_json(path: &Path) -> Result<Value> {
    let bytes =
        std::fs::read(path).map_err(|e| Error::Invalid(format!("{}: {e}", path.display())))?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    serde_json::from_slice(bytes).map_err(|e| Error::Invalid(format!("{}: {e}", path.display())))
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    v.sort();
    Ok(v)
}

fn show(t: DateTime<Utc>, off: FixedOffset) -> String {
    t.with_timezone(&off)
        .to_rfc3339_opts(SecondsFormat::AutoSi, false)
}

/// "Day 2, 20:13" -> the instant, using `day1` and the PC offset.
fn resolve_when(when: &str, opts: &ImportOptions) -> Option<DateTime<Utc>> {
    let rest = when.trim().strip_prefix("Day ")?;
    let (day, hm) = rest.split_once(',')?;
    let day: i64 = day.trim().parse().ok()?;
    let (h, m) = hm.trim().split_once(':')?;
    let date = opts.day1.checked_add_signed(Duration::days(day - 1))?;
    let naive = date.and_hms_opt(h.trim().parse().ok()?, m.trim().parse().ok()?, 0)?;
    opts.utc_offset
        .from_local_datetime(&naive)
        .single()
        .map(|t| t.with_timezone(&Utc))
}

fn num_as_float(v: &Value) -> Value {
    match v.as_f64() {
        Some(f) => json!(f),
        None => v.clone(),
    }
}

/// old `pbo` {boost, coMode, edc, mode, ppt, scalar, tdc, thermal} -> contract Pbo shape.
fn normalize_pbo(p: &Value) -> Value {
    let g = |k: &str| p.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "ppt_w": g("ppt"),
        "tdc_a": g("tdc"),
        "edc_a": g("edc"),
        "scalar": num_as_float(&g("scalar")),
        "tctl_max_c": g("thermal"),
        "boost_override_mhz": g("boost"),
    })
}

/// old `cs` {min:{lo,mid,hi},low,med,high,max} -> 5x3 grid rows Min..Max, columns lowT, medT, highT. `null` if absent.
fn normalize_shaper(cs: &Value) -> Value {
    let mut rows = Vec::new();
    for tier in ["min", "low", "med", "high", "max"] {
        let Some(t) = cs.get(tier) else {
            return Value::Null;
        };
        let (Some(lo), Some(mid), Some(hi)) = (t.get("lo"), t.get("mid"), t.get("hi")) else {
            return Value::Null;
        };
        rows.push(json!([lo, mid, hi]));
    }
    Value::Array(rows)
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

type Built = Vec<(LedgerRow, String)>;

/// Read both exports under `dir` and build the rows the import would write (nothing is stored).
pub fn build_rows(dir: &Path, opts: &ImportOptions) -> Result<(Built, ImportReport)> {
    let src = locate(dir);
    if src.runs.is_none() && src.profiles.is_none() && src.tune.is_none() {
        return Err(Error::Invalid(format!(
            "no ledger export under {} (expected old/runs, old/profiles and/or public/data/users/me/tune.json)",
            dir.display()
        )));
    }
    let mut rep = ImportReport::default();
    let mut rows: Built = Vec::new();

    // ---- old runs
    if let Some(d) = &src.runs {
        for f in json_files(d)? {
            let stem = f
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let v = read_json(&f)?;
            rep.runs_read += 1;
            let Some(at) = str_of(&v, "at").and_then(|a| crate::parse_ts(a).ok()) else {
                rep.warnings
                    .push(format!("run {stem}: no readable `at`, skipped"));
                continue;
            };
            rows.push((
                LedgerRow {
                    id: stem,
                    kind: "run".into(),
                    ts: show(at, opts.utc_offset),
                    profile: str_of(&v, "profile").map(String::from),
                    data: v,
                },
                format!("import:{}", rel(dir, &f)),
            ));
        }
    }

    // ---- old profiles (the base) and the phone document's boots (merged in)
    let mut old: Vec<(String, Value, PathBuf)> = Vec::new();
    if let Some(d) = &src.profiles {
        for f in json_files(d)? {
            let v = read_json(&f)?;
            let id = str_of(&v, "id")
                .map(String::from)
                .or_else(|| f.file_stem().map(|s| s.to_string_lossy().to_string()))
                .unwrap_or_default();
            old.push((id, v, f));
        }
    }
    rep.old_profiles_read = old.len();

    let tune = match &src.tune {
        Some(p) => Some((read_json(p)?, p.clone())),
        None => None,
    };
    let boots: Vec<&Value> = tune
        .as_ref()
        .and_then(|(t, _)| t.get("boots"))
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let mem_boots: Vec<&Value> = tune
        .as_ref()
        .and_then(|(t, _)| t.pointer("/mem/boots"))
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    rep.public_boots_read = boots.len();
    rep.memory_boots_read = mem_boots.len();
    let tune_origin = tune
        .as_ref()
        .map(|(_, p)| format!("import:{}", rel(dir, p)))
        .unwrap_or_default();

    let mut profile_rows: Vec<(String, LedgerRow, String)> = Vec::new();
    let mut event_rows: Vec<(String, usize, LedgerRow, String)> = Vec::new();

    for (id, oldv, path) in &old {
        let boot = boots.iter().find(|b| str_of(b, "id") == Some(id));
        if boot.is_some() {
            rep.merged_profiles.push(id.clone());
        }
        let origin = match boot {
            Some(_) => format!(
                "import:{}+{}",
                rel(dir, path),
                tune_origin.trim_start_matches("import:")
            ),
            None => format!("import:{}", rel(dir, path)),
        };
        let row = profile_row(id, Some(oldv), boot.copied(), false, opts, &mut rep);
        if let Some(row) = row {
            profile_rows.push((id.clone(), row, origin));
        }
    }
    for b in &boots {
        let Some(id) = str_of(b, "id") else { continue };
        if old.iter().any(|(oid, _, _)| oid == id) {
            continue;
        }
        if let Some(row) = profile_row(id, None, Some(b), false, opts, &mut rep) {
            profile_rows.push((id.to_string(), row, tune_origin.clone()));
        }
    }
    for b in &mem_boots {
        let Some(id) = str_of(b, "id") else { continue };
        if profile_rows.iter().any(|(pid, _, _)| pid == id) {
            rep.warnings.push(format!(
                "memory boot {id} has the same id as a CPU profile; memory boot skipped"
            ));
            continue;
        }
        if let Some(row) = profile_row(id, None, Some(b), true, opts, &mut rep) {
            profile_rows.push((id.to_string(), row, tune_origin.clone()));
        }
    }

    // notes of every boot (CPU and memory) become event rows
    for (b, memory) in boots
        .iter()
        .map(|b| (*b, false))
        .chain(mem_boots.iter().map(|b| (*b, true)))
    {
        let Some(id) = str_of(b, "id") else { continue };
        let when = str_of(b, "when").unwrap_or("");
        let Some(t) = resolve_when(when, opts) else {
            continue;
        };
        for (n, ev) in b
            .get("ev")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            rep.public_notes_read += 1;
            let mut data = Map::new();
            data.insert("t".into(), ev.get("t").cloned().unwrap_or(Value::Null));
            data.insert(
                "core".into(),
                ev.get("core").cloned().unwrap_or(Value::Null),
            );
            data.insert(
                "text".into(),
                ev.get("text").cloned().unwrap_or(Value::Null),
            );
            data.insert("boot".into(), json!(id));
            data.insert("boot_when".into(), json!(when));
            data.insert("ts_precision".into(), json!("boot"));
            if memory {
                data.insert("domain".into(), json!("memory"));
            }
            event_rows.push((
                id.to_string(),
                n + 1,
                LedgerRow {
                    id: format!("{id}-ev{}", n + 1),
                    kind: "event".into(),
                    ts: show(t, opts.utc_offset),
                    profile: Some(id.to_string()),
                    data: Value::Object(data),
                },
                tune_origin.clone(),
            ));
        }
    }

    // link each profile row to its notes
    for (pid, prow, _) in &mut profile_rows {
        let ids: Vec<String> = event_rows
            .iter()
            .filter(|(b, _, _, _)| b == pid)
            .map(|(_, _, r, _)| r.id.clone())
            .collect();
        if !ids.is_empty() {
            if let Some(p) = prow.data.get_mut("public").and_then(Value::as_object_mut) {
                p.insert("event_ids".into(), json!(ids));
            }
        }
    }

    rows.extend(profile_rows.into_iter().map(|(_, r, o)| (r, o)));
    rows.extend(event_rows.into_iter().map(|(_, _, r, o)| (r, o)));

    // the memory kit (and the plan's skip list, rail acknowledgements, the known-good boot) as ONE event row `mem-kit`,
    // dated at the first memory boot: the Memory tab reads the newest `t: "kit"` row. A later edit is a new row, never an update.
    if let Some(kit) = tune.as_ref().and_then(|(t, _)| t.pointer("/mem/kit")).filter(|k| k.is_object()) {
        let first = mem_boots
            .iter()
            .filter_map(|b| resolve_when(str_of(b, "when").unwrap_or(""), opts))
            .min();
        match first {
            Some(t) => {
                let m = tune.as_ref().and_then(|(t, _)| t.get("mem")).cloned().unwrap_or(Value::Null);
                rows.push((
                    LedgerRow {
                        id: "mem-kit".into(),
                        kind: "event".into(),
                        ts: show(t, opts.utc_offset),
                        profile: None,
                        data: json!({
                            "domain": "memory",
                            "t": "kit",
                            "kit": kit,
                            "plan": m.get("plan").cloned().unwrap_or(Value::Null),
                            "ack": m.get("ack").cloned().unwrap_or(Value::Null),
                            "known": m.get("known").cloned().unwrap_or(Value::Null),
                            "ts_precision": "boot",
                        }),
                    },
                    tune_origin.clone(),
                ));
                rep.memory_kit_read = true;
            }
            None => rep.warnings.push("mem.kit found but no memory boot with a readable time; kit not imported".into()),
        }
    }

    if let Some((t, _)) = &tune {
        for k in [
            "backoff", "cores", "example", "known", "limits", "machine", "mem", "rev", "shaper",
            "stage", "v",
        ] {
            if t.get(k).is_some() {
                rep.not_imported.push(if k == "mem" {
                    "mem.cur, mem.res (working state; boots, kit, plan, ack and known are imported)".to_string()
                } else {
                    k.to_string()
                });
            }
        }
    }
    for (r, _) in &rows {
        rep.built.bump(&r.kind);
    }
    Ok((rows, rep))
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// One profile row from the old profile and/or the phone boot. `memory` marks a memory-tuning boot.
fn profile_row(
    id: &str,
    old: Option<&Value>,
    boot: Option<&Value>,
    memory: bool,
    opts: &ImportOptions,
    rep: &mut ImportReport,
) -> Option<LedgerRow> {
    let mut data = Map::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut ts: Option<DateTime<Utc>> = None;

    if let Some(o) = old {
        data.insert(
            "parent".into(),
            o.get("parent").cloned().unwrap_or(Value::Null),
        );
        data.insert("co".into(), o.get("co").cloned().unwrap_or(Value::Null));
        data.insert(
            "pbo".into(),
            o.get("pbo").map(normalize_pbo).unwrap_or(Value::Null),
        );
        data.insert(
            "shaper".into(),
            o.get("cs").map(normalize_shaper).unwrap_or(Value::Null),
        );
        data.insert(
            "status".into(),
            o.get("status").cloned().unwrap_or(Value::Null),
        );
        if let Some(obj) = o.as_object() {
            for (k, v) in obj {
                if !matches!(k.as_str(), "id" | "co" | "parent" | "status" | "pbo" | "cs") {
                    data.insert(k.clone(), v.clone());
                }
            }
        }
        data.insert("orig".into(), json!({ "pbo": o.get("pbo").cloned().unwrap_or(Value::Null), "cs": o.get("cs").cloned().unwrap_or(Value::Null) }));
        ts = str_of(o, "created").and_then(|c| crate::parse_ts(c).ok());
    }

    if let Some(b) = boot {
        let when = str_of(b, "when").unwrap_or("");
        let when_ts = resolve_when(when, opts);
        if when_ts.is_none() {
            rep.warnings.push(format!(
                "{id}: `when` {when:?} is not \"Day N, HH:MM\"; no boot time recorded"
            ));
        }
        let mut public = Map::new();
        public.insert("when".into(), json!(when));
        public.insert(
            "when_ts".into(),
            when_ts
                .map(|t| json!(show(t, opts.utc_offset)))
                .unwrap_or(Value::Null),
        );
        let mut agrees: Vec<&str> = Vec::new();

        if memory {
            data.insert("domain".into(), json!("memory"));
            if let Some(obj) = b.as_object() {
                for (k, v) in obj {
                    if !matches!(k.as_str(), "id" | "when" | "ev") {
                        data.insert(k.clone(), v.clone());
                    }
                }
            }
        } else if old.is_some() {
            // compare what both ledgers say about the same thing
            if let Some(pc) = b.get("co") {
                if Some(pc) == data.get("co") {
                    agrees.push("co");
                } else {
                    conflicts.push(Conflict {
                        id: id.into(),
                        field: "co".into(),
                        old: data.get("co").cloned().unwrap_or(Value::Null),
                        public: pc.clone(),
                    });
                }
            }
            if let Some(ps) = b.get("shaper") {
                if Some(ps) == data.get("shaper") {
                    agrees.push("shaper");
                } else {
                    conflicts.push(Conflict {
                        id: id.into(),
                        field: "shaper".into(),
                        old: data.get("shaper").cloned().unwrap_or(Value::Null),
                        public: ps.clone(),
                    });
                }
            }
            // sanity check of the "Day 1" assumption: where the old ledger shows the same HH:MM, the date must agree
            if let (Some(w), Some(c)) = (when_ts, ts) {
                let (wl, cl) = (
                    w.with_timezone(&opts.utc_offset),
                    c.with_timezone(&opts.utc_offset),
                );
                if wl.format("%H:%M").to_string() == cl.format("%H:%M").to_string()
                    && wl.date_naive() != cl.date_naive()
                {
                    rep.warnings.push(format!("{id}: `when` {when:?} and created {} show the same time of day on different dates; check --day1", show(c, opts.utc_offset)));
                }
            }
        } else {
            // phone-only profile: its own co / shaper are the only copy
            data.insert("parent".into(), Value::Null);
            data.insert("co".into(), b.get("co").cloned().unwrap_or(Value::Null));
            data.insert(
                "shaper".into(),
                b.get("shaper").cloned().unwrap_or(Value::Null),
            );
        }
        public.insert("agrees_with_old".into(), json!(agrees));
        data.insert("public".into(), Value::Object(public));
        if ts.is_none() {
            ts = when_ts;
        }
    }

    let Some(ts) = ts else {
        rep.warnings.push(format!(
            "profile {id}: no usable time (no `created`, no resolvable `when`); skipped"
        ));
        return None;
    };
    if !conflicts.is_empty() {
        data.insert(
            "conflicts".into(),
            serde_json::to_value(&conflicts).unwrap_or(Value::Null),
        );
        rep.conflicts.extend(conflicts);
    }
    Some(LedgerRow {
        id: id.into(),
        kind: "profile".into(),
        ts: show(ts, opts.utc_offset),
        profile: Some(id.into()),
        data: Value::Object(data),
    })
}

/// Import everything under `dir` into `ledger` in one transaction. Safe to run again.
pub fn import_dir(ledger: &mut Ledger, dir: &Path, opts: &ImportOptions) -> Result<ImportReport> {
    let (rows, mut rep) = build_rows(dir, opts)?;
    let copies: Vec<LedgerRow> = rows.iter().map(|(r, _)| r.clone()).collect();
    let (added, skipped) = ledger.append_many_ignoring_existing(rows)?;
    for r in &copies {
        if added.contains(&r.id) {
            rep.inserted.bump(&r.kind);
        } else if skipped.contains(&r.id) {
            rep.already_present.bump(&r.kind);
            if ledger
                .get(&r.id)?
                .is_some_and(|stored| stored.data != r.data || stored.ts != r.ts)
            {
                rep.differs_from_stored.push(r.id.clone());
            }
        }
    }
    Ok(rep)
}
