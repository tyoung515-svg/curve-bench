//! Recipes: validation, canonical hash, and the approval store.
//!
//! A recipe is JSON that tells the runner how to launch an external tool and how to tell pass from fail. Because it
//! starts a program, it only runs after approval, and the approval is bound to the exact content:
//!
//! * `recipes/<id>.json` holds the recipe (with `approved_by` / `approved_at` filled in on save).
//! * `recipes/<id>.approval.json` holds `{hash, approved_by, approved_at}`. The hash is SHA-256 of the canonical JSON
//!   (keys sorted, no whitespace) of the recipe WITHOUT its two approval fields.
//! * `verify_for_run` recomputes the hash from the file on disk. Any edit since approval changes it and the run is
//!   refused (`LimitRefused`, limit `recipe_hash`). So are recipes with no approval record.
//!
//! The recipes folder must be writable only by SYSTEM / Administrators (the installer sets the ACL); otherwise anyone
//! who can write the folder could rewrite both files. The runner cannot enforce that itself.

use crate::error::{BenchError, Result};
use crate::plan::BUILTIN_IDS;
use crate::util::{now_ts, sha256_hex};
use cb_types::Recipe;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const APPROVERS: [&str; 2] = ["user", "mode:yolo"];
pub const MAX_TIMEOUT_MIN: u32 = 720;

/// JSON with sorted keys and no whitespace, independent of any serde_json feature flags.
pub fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical_json(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        other => serde_json::to_string(other).unwrap(),
    }
}

/// SHA-256 (hex) of the canonical JSON of `r` with `approved_by` and `approved_at` removed.
pub fn recipe_hash(r: &Recipe) -> String {
    let mut v = serde_json::to_value(r).expect("recipe serializes");
    if let Value::Object(m) = &mut v {
        m.remove("approved_by");
        m.remove("approved_at");
    }
    sha256_hex(canonical_json(&v).as_bytes())
}

fn compile(what: &str, pat: &str) -> Result<Regex> {
    Regex::new(pat).map_err(|e| BenchError::invalid(format!("{what}: bad pattern {pat:?}: {e}")))
}

/// Compiled view of the free-form `done` / `fail` / `result` objects.
pub struct Compiled {
    pub log_glob: Option<String>,
    pub done: Option<Regex>,
    pub fail: Vec<Regex>,
    pub whea: bool,
    pub unclean_shutdown: bool,
    pub result: Option<Regex>,
}

pub fn compile_recipe(r: &Recipe) -> Result<Compiled> {
    let str_field = |v: &Value, k: &str| -> Result<Option<String>> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(BenchError::invalid(format!("{k} must be a string or null"))),
        }
    };
    if !r.done.is_object() || !r.fail.is_object() || !r.result.is_object() {
        return Err(BenchError::invalid("done, fail and result must be objects"));
    }
    let log_glob = str_field(&r.done, "log_glob")?;
    let done_pat = str_field(&r.done, "pattern")?;
    let done = done_pat.as_deref().map(|p| compile("done.pattern", p)).transpose()?;
    if log_glob.is_some() != done.is_some() {
        return Err(BenchError::invalid("done.log_glob and done.pattern go together (both or neither)"));
    }
    if let Some(g) = &log_glob {
        if g.is_empty() || g.split(['/', '\\']).any(|seg| seg == "..") {
            return Err(BenchError::invalid("done.log_glob must not be empty or contain .."));
        }
    }
    let mut fail = Vec::new();
    match r.fail.get("patterns") {
        None | Some(Value::Null) => {}
        Some(Value::Array(a)) => {
            for p in a {
                let s = p.as_str().ok_or_else(|| BenchError::invalid("fail.patterns must be strings"))?;
                fail.push(compile("fail.patterns", s)?);
            }
        }
        Some(_) => return Err(BenchError::invalid("fail.patterns must be a list")),
    }
    if !fail.is_empty() && log_glob.is_none() {
        return Err(BenchError::invalid("fail.patterns need done.log_glob (nothing to read)"));
    }
    let flag = |k: &str| -> Result<bool> {
        match r.fail.get(k) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(BenchError::invalid(format!("fail.{k} must be true or false"))),
        }
    };
    let result = str_field(&r.result, "pattern")?.as_deref().map(|p| compile("result.pattern", p)).transpose()?;
    if result.is_some() && log_glob.is_none() {
        return Err(BenchError::invalid("result.pattern needs done.log_glob (nothing to read)"));
    }
    Ok(Compiled { log_glob, done, fail, whea: flag("whea")?, unclean_shutdown: flag("unclean_shutdown")?, result })
}

pub fn validate(r: &Recipe) -> Result<()> {
    let id_ok = !r.id.is_empty()
        && r.id.len() <= 64
        && r.id.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && r.id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !id_ok {
        return Err(BenchError::invalid("recipe id must be 1-64 characters: letters, digits, . _ - (starting with a letter or digit)"));
    }
    if BUILTIN_IDS.contains(&r.id.as_str()) {
        return Err(BenchError::invalid(format!("recipe id {} is a built-in test", r.id)));
    }
    if r.tool.trim().is_empty() || r.tool.len() > 200 {
        return Err(BenchError::invalid("tool must be a short description"));
    }
    if r.launch.exe.trim().is_empty() || r.launch.exe.contains('\0') {
        return Err(BenchError::invalid("launch.exe is empty"));
    }
    if r.launch.cwd.trim().is_empty() {
        return Err(BenchError::invalid("launch.cwd is empty"));
    }
    if r.launch.args.iter().any(|a| a.contains('\0')) {
        return Err(BenchError::invalid("launch.args contain a NUL"));
    }
    if r.launch.env.iter().any(|(k, v)| k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0')) {
        return Err(BenchError::invalid("launch.env has an invalid entry"));
    }
    if r.timeout_min == 0 || r.timeout_min > MAX_TIMEOUT_MIN {
        return Err(BenchError::invalid(format!("timeout_min must be between 1 and {MAX_TIMEOUT_MIN}")));
    }
    compile_recipe(r)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub hash: String,
    pub approved_by: String,
    pub approved_at: String,
}

pub struct RecipeStore {
    dir: PathBuf,
}

impl RecipeStore {
    pub fn new(dir: PathBuf) -> Self {
        RecipeStore { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn recipe_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }
    fn approval_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.approval.json"))
    }

    /// Validate, stamp `approved_by` / `approved_at`, hash and write both files. Replaces an existing recipe of the
    /// same id (and its approval) as one new approval.
    pub fn save(&self, mut recipe: Recipe, approved_by: &str) -> Result<Recipe> {
        if !APPROVERS.contains(&approved_by) {
            return Err(BenchError::invalid(format!("approved_by must be one of {APPROVERS:?}")));
        }
        validate(&recipe)?;
        std::fs::create_dir_all(&self.dir)?;
        let at = now_ts();
        recipe.approved_by = Some(approved_by.to_string());
        recipe.approved_at = Some(at.clone());
        let approval = Approval { hash: recipe_hash(&recipe), approved_by: approved_by.to_string(), approved_at: at };
        // the approval goes first: a recipe file without a matching approval is simply "not approved"
        write_atomic(&self.approval_path(&recipe.id), &serde_json::to_vec_pretty(&approval).unwrap())?;
        write_atomic(&self.recipe_path(&recipe.id), &serde_json::to_vec_pretty(&recipe).unwrap())?;
        Ok(recipe)
    }

    /// Store a recipe that is NOT approved (shipped templates). Does nothing if the id already exists.
    /// Returns true when it wrote the file.
    pub fn install_pending(&self, mut recipe: Recipe) -> Result<bool> {
        validate(&recipe)?;
        if self.recipe_path(&recipe.id).exists() {
            return Ok(false);
        }
        std::fs::create_dir_all(&self.dir)?;
        recipe.approved_by = None;
        recipe.approved_at = None;
        write_atomic(&self.recipe_path(&recipe.id), &serde_json::to_vec_pretty(&recipe).unwrap())?;
        Ok(true)
    }

    fn read_recipe(&self, id: &str) -> Result<Recipe> {
        let bytes = std::fs::read(self.recipe_path(id)).map_err(|_| BenchError::NotFound(format!("recipe {id}")))?;
        serde_json::from_slice(&bytes).map_err(|e| BenchError::invalid(format!("recipe {id} is not valid: {e}")))
    }

    /// Every stored recipe, sorted by id. Files that do not parse are skipped.
    pub fn list(&self) -> Vec<Recipe> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".json") && !name.ends_with(".approval.json") {
                    if let Ok(r) = serde_json::from_slice::<Recipe>(&std::fs::read(e.path()).unwrap_or_default()) {
                        out.push(r);
                    }
                }
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn exists(&self, id: &str) -> bool {
        crate::crumb::sanitize(id) == id && self.recipe_path(id).exists()
    }

    /// The recipe, only if it is approved and unchanged since approval.
    pub fn verify_for_run(&self, id: &str) -> Result<Recipe> {
        if crate::crumb::sanitize(id) != id {
            return Err(BenchError::NotFound(format!("recipe {id}")));
        }
        let recipe = self.read_recipe(id)?;
        self.verify_object(&recipe)?;
        Ok(recipe)
    }

    /// Check a recipe the caller already holds (benchd's verified copy) against the approval record on disk: the record
    /// must exist, name an approver, and carry the hash of exactly this content. What is checked is the object in hand,
    /// so a caller that launches this same object launches what was verified (no second read of the file in between).
    pub fn verify_object(&self, recipe: &Recipe) -> Result<()> {
        let id = recipe.id.as_str();
        if crate::crumb::sanitize(id) != id {
            return Err(BenchError::NotFound(format!("recipe {id}")));
        }
        let approval: Approval = std::fs::read(self.approval_path(id))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| BenchError::limit("recipe_approval", format!("recipe {id} has not been approved")))?;
        if recipe.approved_by.is_none() || !APPROVERS.contains(&approval.approved_by.as_str()) {
            return Err(BenchError::limit("recipe_approval", format!("recipe {id} has not been approved")));
        }
        let now = recipe_hash(recipe);
        if now != approval.hash {
            return Err(BenchError::limit(
                "recipe_hash",
                format!("recipe {id} changed since it was approved (approved {}, now {}); approve it again", &approval.hash[..12.min(approval.hash.len())], &now[..12]),
            ));
        }
        validate(recipe)?; // defense in depth: a hand-edited-but-rehashed file still has to be sane
        Ok(())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::Launch;
    use serde_json::json;
    use std::collections::BTreeMap;

    pub fn sample(id: &str) -> Recipe {
        Recipe {
            id: id.into(),
            tool: "Fake tool 1.0".into(),
            launch: Launch { exe: "fake.exe".into(), args: vec!["--x".into()], cwd: "C:/tmp".into(), env: BTreeMap::new() },
            done: json!({"log_glob": "logs/*.log", "pattern": "finished!"}),
            fail: json!({"patterns": ["ERROR", "FATAL"], "whea": true, "unclean_shutdown": true}),
            result: json!({"pattern": null}),
            timeout_min: 40,
            approved_by: None,
            approved_at: None,
        }
    }

    #[test]
    fn canonical_json_is_order_independent() {
        let a = json!({"b": [1, {"y": 1, "x": 2}], "a": "t"});
        let b: Value = serde_json::from_str(r#"{"a":"t","b":[1,{"x":2,"y":1}]}"#).unwrap();
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(canonical_json(&a), r#"{"a":"t","b":[1,{"x":2,"y":1}]}"#);
    }

    #[test]
    fn hash_ignores_only_the_approval_fields() {
        let r = sample("t1");
        let h = recipe_hash(&r);
        let mut r2 = r.clone();
        r2.approved_by = Some("user".into());
        r2.approved_at = Some("2026-11-30T00:00:00+07:00".into());
        assert_eq!(h, recipe_hash(&r2));
        assert_eq!(h.len(), 64);
        let mut r3 = r.clone();
        r3.timeout_min = 41;
        assert_ne!(h, recipe_hash(&r3));
        let mut r4 = r.clone();
        r4.launch.args.push("--evil".into());
        assert_ne!(h, recipe_hash(&r4));
        let mut r5 = r.clone();
        r5.fail = json!({"patterns": ["ERROR"], "whea": true, "unclean_shutdown": true});
        assert_ne!(h, recipe_hash(&r5));
    }

    #[test]
    fn save_then_verify_then_tamper() {
        let dir = tempfile::tempdir().unwrap();
        let store = RecipeStore::new(dir.path().join("recipes"));
        assert!(matches!(store.verify_for_run("t1"), Err(BenchError::NotFound(_))));
        let saved = store.save(sample("t1"), "user").unwrap();
        assert_eq!(saved.approved_by.as_deref(), Some("user"));
        assert!(saved.approved_at.is_some());
        let ok = store.verify_for_run("t1").unwrap();
        assert_eq!(ok.id, "t1");
        // someone edits the recipe on disk (here: a different exe)
        let p = store.dir().join("t1.json");
        let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        v["launch"]["exe"] = json!("evil.exe");
        std::fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
        match store.verify_for_run("t1") {
            Err(BenchError::LimitRefused { limit, .. }) => assert_eq!(limit, "recipe_hash"),
            other => panic!("{other:?}"),
        }
        // re-approving the new content makes it runnable again
        let mut r: Recipe = serde_json::from_value(v).unwrap();
        r.approved_by = None;
        store.save(r, "mode:yolo").unwrap();
        assert!(store.verify_for_run("t1").is_ok());
    }

    #[test]
    fn an_unapproved_or_approval_less_recipe_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        let store = RecipeStore::new(dir.path().to_path_buf());
        assert!(store.install_pending(sample("pending")).unwrap());
        assert!(!store.install_pending(sample("pending")).unwrap(), "second install is a no-op");
        match store.verify_for_run("pending") {
            Err(BenchError::LimitRefused { limit, .. }) => assert_eq!(limit, "recipe_approval"),
            other => panic!("{other:?}"),
        }
        // a recipe file that claims approval but has no approval record
        let mut r = sample("forged");
        r.approved_by = Some("user".into());
        std::fs::write(dir.path().join("forged.json"), serde_json::to_vec(&r).unwrap()).unwrap();
        assert!(matches!(store.verify_for_run("forged"), Err(BenchError::LimitRefused { limit: "recipe_approval", .. })));
        // list shows both, sorted
        let ids: Vec<_> = store.list().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["forged", "pending"]);
    }

    #[test]
    fn save_validates() {
        let dir = tempfile::tempdir().unwrap();
        let store = RecipeStore::new(dir.path().to_path_buf());
        assert!(matches!(store.save(sample("ok"), "agent"), Err(BenchError::Invalid(_))), "unknown approver");
        assert!(matches!(store.save(sample("../evil"), "user"), Err(BenchError::Invalid(_))));
        assert!(matches!(store.save(sample("catch"), "user"), Err(BenchError::Invalid(_))), "builtin id");
        let mut r = sample("bad1");
        r.timeout_min = 0;
        assert!(matches!(store.save(r, "user"), Err(BenchError::Invalid(_))));
        let mut r = sample("bad2");
        r.timeout_min = MAX_TIMEOUT_MIN + 1;
        assert!(store.save(r, "user").is_err());
        let mut r = sample("bad3");
        r.fail = json!({"patterns": ["("], "whea": false});
        assert!(matches!(store.save(r, "user"), Err(BenchError::Invalid(_))), "regex must compile");
        let mut r = sample("bad4");
        r.done = json!({"log_glob": "../outside/*.log", "pattern": "x"});
        assert!(store.save(r, "user").is_err());
        let mut r = sample("bad5");
        r.done = json!({"log_glob": "logs/*.log", "pattern": null});
        assert!(store.save(r, "user").is_err(), "glob without pattern");
        let mut r = sample("bad6");
        r.launch.exe = " ".into();
        assert!(store.save(r, "user").is_err());
        assert!(store.list().is_empty(), "nothing was written");
        // a recipe with no log at all is allowed: done = exit code 0
        let mut r = sample("exitcode");
        r.done = json!({});
        r.fail = json!({"whea": true});
        assert!(store.save(r, "user").is_ok());
    }
}
