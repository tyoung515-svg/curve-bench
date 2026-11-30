//! Recipes that ship with Curve Bench: CoreCycler (the screen recipe from `fixtures/json/recipe_corecycler.json`) and
//! Cinebench R23 (one multi-core pass). They are built from user-configurable paths, never hardcoded to one PC, and
//! are stored UNAPPROVED: the owner (or YOLO mode) approves each one with `bench.recipe_save` before it can run.

use crate::config::BenchConfig;
use crate::error::Result;
use crate::recipe::RecipeStore;
use cb_types::{Launch, Recipe};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

/// The console-capture helper `r23-multi` launches (see `resources/r23-capture.ps1`).
pub const R23_CAPTURE_SCRIPT: &str = include_str!("../resources/r23-capture.ps1");
pub const R23_SCRIPT_NAME: &str = "r23-capture.ps1";

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// CoreCycler screen: same content as the fixture, with `cwd` set to the CoreCycler folder. Needs the folder's own
/// `config.ini` to hold the screening settings (one iteration).
pub fn corecycler(dir: &Path) -> Recipe {
    Recipe {
        id: "corecycler-screen-1iter".into(),
        tool: "CoreCycler 0.11.0.3".into(),
        launch: Launch {
            exe: "powershell.exe".into(),
            args: ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "script-corecycler.ps1"].iter().map(|s| s.to_string()).collect(),
            cwd: fwd(dir),
            env: BTreeMap::from([("DOTNET_ROLL_FORWARD".to_string(), "Major".to_string())]),
        },
        done: json!({"log_glob": "logs/CoreCycler_*.log", "pattern": "CoreCycler finished!"}),
        fail: json!({"patterns": ["ERROR", "FATAL"], "whea": true, "unclean_shutdown": true}),
        result: json!({"pattern": null}),
        timeout_min: 40,
        approved_by: None,
        approved_at: None,
    }
}

/// Cinebench R23, multi-core, one pass. `script` is the capture helper, `out` the file it writes the console text to.
/// The score is the `CB 12345.67 (0.00)` line.
pub fn cinebench_r23(exe: &Path, script: &Path, out: &Path) -> Recipe {
    Recipe {
        id: "r23-multi".into(),
        tool: "Cinebench R23 (multi-core, 1 pass)".into(),
        launch: Launch {
            exe: "powershell.exe".into(),
            args: ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]
                .iter()
                .map(|s| s.to_string())
                .chain([fwd(script), "-Exe".into(), exe.to_string_lossy().to_string(), "-Mode".into(), "multi".into(), "-Out".into(), fwd(out)])
                .collect(),
            cwd: fwd(exe.parent().unwrap_or_else(|| Path::new("."))),
            env: BTreeMap::new(),
        },
        done: json!({"log_glob": fwd(out), "pattern": "^CB\\s+[0-9]"}),
        fail: json!({"patterns": ["^ERROR:"], "whea": true, "unclean_shutdown": true}),
        result: json!({"pattern": "CB\\s+([0-9]+(?:\\.[0-9]+)?)"}),
        timeout_min: 15,
        approved_by: None,
        approved_at: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShippedStatus {
    pub id: String,
    /// "installed (needs approval)" | "already present" | "skipped: <why>"
    pub status: String,
}

/// Write the shipped recipes whose tools are configured and present (`cfg.tool_paths`), unapproved. Existing recipes
/// are never overwritten. Also writes the Cinebench capture helper to `<data_dir>/tools/`.
pub fn install_shipped(cfg: &BenchConfig, store: &RecipeStore) -> Result<Vec<ShippedStatus>> {
    let mut out = Vec::new();
    let mut note = |id: &str, status: String| out.push(ShippedStatus { id: id.to_string(), status });

    match &cfg.tool_paths.corecycler_dir {
        Some(dir) if dir.join("script-corecycler.ps1").is_file() => {
            let installed = store.install_pending(corecycler(dir))?;
            note("corecycler-screen-1iter", if installed { "installed (needs approval)".into() } else { "already present".into() });
        }
        Some(dir) => note("corecycler-screen-1iter", format!("skipped: no script-corecycler.ps1 in {}", dir.display())),
        None => note("corecycler-screen-1iter", "skipped: CoreCycler folder not configured".into()),
    }

    match &cfg.tool_paths.cinebench_r23_exe {
        Some(exe) if exe.is_file() => {
            let tools = cfg.tools_dir();
            std::fs::create_dir_all(&tools)?;
            let script = tools.join(R23_SCRIPT_NAME);
            std::fs::write(&script, R23_CAPTURE_SCRIPT)?;
            let out_file = cfg.runs_dir("r23").join("r23-multi-latest.log");
            std::fs::create_dir_all(out_file.parent().unwrap())?;
            let installed = store.install_pending(cinebench_r23(exe, &script, &out_file))?;
            note("r23-multi", if installed { "installed (needs approval)".into() } else { "already present".into() });
        }
        Some(exe) => note("r23-multi", format!("skipped: {} not found", exe.display())),
        None => note("r23-multi", "skipped: Cinebench R23 path not configured".into()),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::{recipe_hash, validate};
    use crate::topology::Topology;

    #[test]
    fn corecycler_recipe_equals_the_fixture_apart_from_approval() {
        let fixture: Recipe = serde_json::from_str(include_str!("../../../fixtures/json/recipe_corecycler.json")).unwrap();
        let mine = corecycler(Path::new(&fixture.launch.cwd));
        assert_eq!(recipe_hash(&mine), recipe_hash(&fixture), "shipped CoreCycler recipe must match the contract fixture");
        validate(&mine).unwrap();
    }

    #[test]
    fn r23_recipe_is_valid_and_reads_a_score() {
        let r = cinebench_r23(Path::new("C:/Tools/R23/Cinebench.exe"), Path::new("C:/ProgramData/CurveBench/tools/r23-capture.ps1"), Path::new("C:/ProgramData/CurveBench/runs/r23/r23-multi-latest.log"));
        validate(&r).unwrap();
        let c = crate::recipe::compile_recipe(&r).unwrap();
        let line = "CB 40396.70 (0.00)                                       ";
        assert!(c.done.as_ref().unwrap().is_match(line));
        assert!(!c.done.as_ref().unwrap().is_match("Values: {40396.702} -> Avg/Deviation: 40396.702/0.000"));
        let caps = c.result.as_ref().unwrap().captures(line).unwrap();
        assert_eq!(&caps[1], "40396.70");
        assert!(c.fail[0].is_match("ERROR: Cinebench R23 not found at X"));
        assert!(r.launch.args.contains(&"-Exe".to_string()));
        assert!(R23_CAPTURE_SCRIPT.contains("param("));
    }

    #[test]
    fn install_is_idempotent_and_leaves_recipes_unapproved() {
        let dir = tempfile::tempdir().unwrap();
        let cc = dir.path().join("cc");
        std::fs::create_dir_all(&cc).unwrap();
        std::fs::write(cc.join("script-corecycler.ps1"), "# fake").unwrap();
        let exe = dir.path().join("Cinebench.exe");
        std::fs::write(&exe, "x").unwrap();
        let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(4, 2));
        cfg.tool_paths.corecycler_dir = Some(cc);
        cfg.tool_paths.cinebench_r23_exe = Some(exe);
        let store = RecipeStore::new(cfg.recipes_dir());
        let first = install_shipped(&cfg, &store).unwrap();
        assert_eq!(first.iter().map(|s| s.status.as_str()).collect::<Vec<_>>(), vec!["installed (needs approval)", "installed (needs approval)"]);
        let second = install_shipped(&cfg, &store).unwrap();
        assert!(second.iter().all(|s| s.status == "already present"));
        assert!(cfg.tools_dir().join(R23_SCRIPT_NAME).is_file());
        assert!(store.list().iter().all(|r| r.approved_by.is_none()));
        assert!(store.verify_for_run("r23-multi").is_err(), "unapproved shipped recipe cannot run");
        // unconfigured paths are skipped, not guessed
        let mut cfg2 = BenchConfig::new(dir.path().join("data2"), Topology::uniform(4, 2));
        cfg2.tool_paths = Default::default();
        let st = install_shipped(&cfg2, &RecipeStore::new(cfg2.recipes_dir())).unwrap();
        assert!(st.iter().all(|s| s.status.starts_with("skipped")));
    }
}
