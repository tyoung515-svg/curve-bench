//! Recipes that ship with Curve Bench: CoreCycler (the screen recipe from `fixtures/json/recipe_corecycler.json`) and
//! Cinebench R23 (one multi-core pass); on Linux stress-ng (all CPUs, and one pinned core at a time) and optionally mprime. They are built from user-configurable paths, never hardcoded to one PC, and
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

// ---------------------------------------------------------------------------------------------------------------------
// Linux stress recipes (stress-ng, optional mprime)

/// Seconds of load on each core in `stress-ng-per-core`.
pub const STRESS_PER_CORE_SECS: u32 = 60;
/// Seconds of all-core load in `stress-ng-all-cores`.
pub const STRESS_ALL_SECS: u32 = 600;
/// Seconds the optional mprime torture test runs.
pub const MPRIME_SECS: u32 = 1200;

/// The wrapper the stress-ng recipes run with `sh -c`: arguments are `<log> <seconds> <stress-ng> [core:cpu ...]`. With no
/// `core:cpu` pairs it loads every logical CPU; with pairs it loads one core at a time, pinned with `taskset`. It writes
/// `CB-STRESS` marker lines next to stress-ng's own output (same file) so the recipe has an unambiguous start / pass / fail,
/// and a missing tool is a `CB-STRESS FAIL` line instead of a silent exit. Inline (not a file) because the tool runs as the
/// desktop user, who cannot read benchd's data folder, and because the approval hash then covers the script too.
pub const STRESS_NG_SCRIPT: &str = r#"log=$1; secs=$2; bin=$3; shift 3
: > "$log" || exit 2
say() { printf '%s\n' "$*" >> "$log"; }
if [ ! -x "$bin" ]; then say "CB-STRESS FAIL stress-ng not found at $bin (install the stress-ng package)"; exit 127; fi
if [ "$#" -eq 0 ]; then
  say "CB-STRESS start all logical CPUs for ${secs}s"
  "$bin" --cpu 0 --cpu-method all --verify --timeout "${secs}s" --metrics-brief >> "$log" 2>&1
  rc=$?
  if [ "$rc" -ne 0 ]; then say "CB-STRESS FAIL all CPUs: stress-ng exit code $rc"; exit 1; fi
else
  if ! command -v taskset >/dev/null 2>&1; then say "CB-STRESS FAIL taskset not found (util-linux)"; exit 127; fi
  for pair in "$@"; do
    core=${pair%%:*}; cpu=${pair#*:}
    say "CB-STRESS core $core cpu $cpu start ${secs}s"
    taskset -c "$cpu" "$bin" --cpu 1 --cpu-method all --verify --timeout "${secs}s" --metrics-brief >> "$log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then say "CB-STRESS FAIL core $core (cpu $cpu): stress-ng exit code $rc"; exit 1; fi
    say "CB-STRESS core $core ok"
  done
fi
say "CB-STRESS done: every stressor passed verification"
"#;

/// mprime wrapper: arguments `<results file> <seconds> <mprime>`. mprime's torture test never ends by itself, so it is run under
/// `timeout`; a timeout with no error line is the pass.
pub const MPRIME_SCRIPT: &str = r#"out=$1; secs=$2; bin=$3
: > "$out" || exit 2
if [ ! -x "$bin" ]; then echo "CB-STRESS FAIL mprime not found at $bin" >> "$out"; exit 127; fi
timeout -s INT "${secs}s" "$bin" -t > /dev/null 2>&1 < /dev/null
rc=$?
if [ "$rc" -eq 124 ] || [ "$rc" -eq 0 ]; then
  echo "CB-STRESS done: mprime torture test ran ${secs}s without reporting an error" >> "$out"
else
  echo "CB-STRESS FAIL mprime exited early with code $rc (the first run may need mprime set up once by hand in $(pwd))" >> "$out"
  exit 1
fi
"#;

/// Done / fail patterns shared by the stress-ng recipes. The `CB-STRESS` lines come from the wrapper; the others are stress-ng's
/// own (`stress-ng: fail:` for a verification failure, `error:` for a stressor that could not run, the summary `failed: N`
/// and `unsuccessful run completed`). `failed: 0` and `successful run completed` do not match.
pub const STRESS_NG_DONE: &str = "^CB-STRESS done";
pub const STRESS_NG_FAIL: [&str; 4] = ["^CB-STRESS FAIL", "^stress-ng: (fail|error):", r"\] failed: [1-9]", "unsuccessful run completed"];
pub const MPRIME_FAIL: [&str; 5] = ["^CB-STRESS FAIL", "FATAL ERROR", "Hardware failure detected", "Possible hardware failure", "ILLEGAL SUMOUT"];

/// Where the stress tools run and log: a scratch folder every user can write (the tool runs as the desktop user, benchd's own
/// data folder is root-only). `/tmp` is the unit's PrivateTmp, shared with the tool.
pub fn stress_work_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("curve-bench-stress")
}

fn stress_launch(work: &Path, script: &str, args: Vec<String>) -> Launch {
    let mut a = vec!["-c".to_string(), script.to_string(), "cb-stress".to_string()];
    a.extend(args);
    Launch { exe: "/bin/sh".into(), args: a, cwd: fwd(work), env: BTreeMap::new() }
}

/// All logical CPUs under `stress-ng --cpu 0 --verify` for [`STRESS_ALL_SECS`].
pub fn stress_ng_all_cores(work: &Path, stress_ng: &Path) -> Recipe {
    Recipe {
        id: "stress-ng-all-cores".into(),
        tool: "stress-ng (all CPUs, --verify)".into(),
        launch: stress_launch(work, STRESS_NG_SCRIPT, vec!["stress-ng-all.log".into(), STRESS_ALL_SECS.to_string(), fwd(stress_ng)]),
        done: json!({"log_glob": "stress-ng-all.log", "pattern": STRESS_NG_DONE}),
        fail: json!({"patterns": STRESS_NG_FAIL, "whea": true, "unclean_shutdown": true}),
        result: json!({"pattern": null}),
        timeout_min: (STRESS_ALL_SECS / 60 + 5).max(1),
        approved_by: None,
        approved_at: None,
    }
}

/// One core at a time (first SMT thread of each, pinned with `taskset`), [`STRESS_PER_CORE_SECS`] each, `--verify` on.
/// A failure names the core in the log line, which becomes the run's crumb.
pub fn stress_ng_per_core(work: &Path, stress_ng: &Path, topology: &crate::topology::Topology) -> Recipe {
    let order = topology.default_core_order();
    let mut args = vec!["stress-ng-percore.log".to_string(), STRESS_PER_CORE_SECS.to_string(), fwd(stress_ng)];
    args.extend(order.iter().filter_map(|c| topology.first_cpu(*c).map(|cpu| format!("{c}:{cpu}"))));
    let cores = order.len() as u32;
    Recipe {
        id: "stress-ng-per-core".into(),
        tool: "stress-ng (one core at a time, pinned, --verify)".into(),
        launch: stress_launch(work, STRESS_NG_SCRIPT, args),
        done: json!({"log_glob": "stress-ng-percore.log", "pattern": STRESS_NG_DONE}),
        fail: json!({"patterns": STRESS_NG_FAIL, "whea": true, "unclean_shutdown": true}),
        result: json!({"pattern": null}),
        timeout_min: (cores * STRESS_PER_CORE_SECS).div_ceil(60) + 5,
        approved_by: None,
        approved_at: None,
    }
}

/// Prime95's Linux build (`mprime -t`) for [`MPRIME_SECS`]. `work` must be a folder the user can write (mprime keeps its
/// settings and `results.txt` there).
pub fn mprime_torture(work: &Path, mprime: &Path) -> Recipe {
    Recipe {
        id: "mprime-torture".into(),
        tool: "mprime (Prime95) torture test".into(),
        launch: stress_launch(work, MPRIME_SCRIPT, vec!["results.txt".into(), MPRIME_SECS.to_string(), fwd(mprime)]),
        done: json!({"log_glob": "results.txt", "pattern": STRESS_NG_DONE}),
        fail: json!({"patterns": MPRIME_FAIL, "whea": true, "unclean_shutdown": true}),
        result: json!({"pattern": null}),
        timeout_min: MPRIME_SECS / 60 + 10,
        approved_by: None,
        approved_at: None,
    }
}

/// Create the scratch folder for the stress recipes, writable by any user (sticky, like /tmp).
fn ensure_work_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777))?;
    }
    Ok(())
}

/// The Linux part of `install_shipped`: stress-ng (+ optional mprime), or a clear "skipped: not installed" status.
fn install_linux(cfg: &BenchConfig, store: &RecipeStore, note: &mut dyn FnMut(&str, String)) -> Result<()> {
    let ids = ["stress-ng-all-cores", "stress-ng-per-core"];
    match &cfg.tool_paths.stress_ng {
        Some(exe) if exe.is_file() => {
            let work = stress_work_dir();
            ensure_work_dir(&work)?;
            let all = store.install_pending(stress_ng_all_cores(&work, exe))?;
            let per = store.install_pending(stress_ng_per_core(&work, exe, &cfg.topology))?;
            for (id, installed) in ids.iter().zip([all, per]) {
                note(id, if installed { "installed (needs approval)".into() } else { "already present".into() });
            }
        }
        Some(exe) => {
            for id in ids {
                note(id, format!("skipped: {} not found", exe.display()));
            }
        }
        None => {
            for id in ids {
                note(id, "skipped: stress-ng is not installed (install the stress-ng package, or set CB_STRESS_NG)".into());
            }
        }
    }
    if let Some(dir) = &cfg.tool_paths.mprime_dir {
        let exe = dir.join("mprime");
        if exe.is_file() {
            let work = stress_work_dir().join("mprime");
            ensure_work_dir(&stress_work_dir())?;
            ensure_work_dir(&work)?;
            let installed = store.install_pending(mprime_torture(&work, &exe))?;
            note("mprime-torture", if installed { "installed (needs approval)".into() } else { "already present".into() });
        } else {
            note("mprime-torture", format!("skipped: no mprime in {}", dir.display()));
        }
    }
    Ok(())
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
    if cfg.tool_paths.probe_linux_tools {
        install_linux(cfg, store, &mut note)?;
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
        cfg.tool_paths.probe_linux_tools = false; // this test is about the Windows recipes; from_env would probe PATH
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

    // ---- Linux stress recipes ----

    /// Real stress-ng 0.22 output of `stress-ng --cpu 1 --cpu-method all --verify --timeout 2s --metrics-brief`.
    const NG_PASS: &str = "stress-ng: info:  [680614] setting to a 2 secs run per stressor\n\
stress-ng: info:  [680614] dispatching hogs: 1 cpu\n\
stress-ng: metrc: [680614] stressor       bogo ops real time  usr time  sys time   bogo ops/s     bogo ops/s\n\
stress-ng: metrc: [680614]                           (secs)    (secs)    (secs)   (real time) (usr+sys time)\n\
stress-ng: metrc: [680614] cpu                5902      2.00      2.00      0.00      2949.76        2953.95\n\
stress-ng: info:  [680614] skipped: 0\n\
stress-ng: info:  [680614] passed: 1: cpu (1)\n\
stress-ng: info:  [680614] failed: 0\n\
stress-ng: info:  [680614] metrics untrustworthy: 0\n\
stress-ng: info:  [680614] successful run completed in 2.00 secs\n";

    /// What a verification failure looks like (hand-written from stress-ng's message formats, not captured from a failing CPU).
    const NG_FAIL: &str = "stress-ng: info:  [1234] dispatching hogs: 1 cpu\n\
stress-ng: fail:  [1235] cpu: method 'fft' failed verification, got 0.5 expected 0.25\n\
stress-ng: info:  [1234] skipped: 0\n\
stress-ng: info:  [1234] passed: 0\n\
stress-ng: info:  [1234] failed: 1: cpu (1)\n\
stress-ng: info:  [1234] unsuccessful run completed in 2.00 secs\n";

    fn scan_all(c: &crate::recipe::Compiled, text: &str) -> crate::recipe_run::Scan {
        let mut sc = crate::recipe_run::Scan::default();
        for l in text.lines() {
            crate::recipe_run::scan_line(c, &mut sc, l);
            if sc.fail_line.is_some() {
                break; // the engine kills the tool at the first failing line
            }
        }
        sc
    }

    #[test]
    fn stress_ng_recipes_are_valid_and_per_core_pins_one_thread_per_core() {
        let topo = Topology::from_sibling_lists(&(0..8usize).map(|c| (c, format!("{},{}", c % 4, c % 4 + 4))).collect());
        let all = stress_ng_all_cores(Path::new("/tmp/w"), Path::new("/usr/bin/stress-ng"));
        let per = stress_ng_per_core(Path::new("/tmp/w"), Path::new("/usr/bin/stress-ng"), &topo);
        validate(&all).unwrap();
        validate(&per).unwrap();
        assert_eq!(all.launch.exe, "/bin/sh");
        assert_eq!(&all.launch.args[..3], &["-c".to_string(), STRESS_NG_SCRIPT.to_string(), "cb-stress".to_string()]);
        assert_eq!(all.launch.args[3..], ["stress-ng-all.log", "600", "/usr/bin/stress-ng"]);
        // 4 cores (0,4)(1,5)(2,6)(3,7): the first thread of each, in core order (upper half first only above 8 cores)
        assert_eq!(per.launch.args[3..6], ["stress-ng-percore.log", "60", "/usr/bin/stress-ng"]);
        assert_eq!(per.launch.args[6..], ["0:0", "1:1", "2:2", "3:3"]);
        let big = Topology::uniform(16, 2);
        let per16 = stress_ng_per_core(Path::new("/tmp/w"), Path::new("/usr/bin/stress-ng"), &big);
        assert_eq!(per16.launch.args[6..10], ["8:16", "9:18", "10:20", "11:22"], "CCD1 first, one thread per core");
        assert_eq!(per16.timeout_min, 16 + 5);
        assert_eq!(per.timeout_min, 4 + 5);
        assert!(per.fail["whea"] == json!(true) && per.fail["unclean_shutdown"] == json!(true));
        assert!(per.approved_by.is_none());
    }

    #[test]
    fn stress_ng_patterns_pass_real_output_and_fail_on_failures() {
        let r = stress_ng_all_cores(Path::new("/tmp/w"), Path::new("/usr/bin/stress-ng"));
        let c = crate::recipe::compile_recipe(&r).unwrap();
        // stress-ng's own lines alone never complete the recipe (the wrapper's marker does) and never fail it
        let sc = scan_all(&c, NG_PASS);
        assert!(sc.fail_line.is_none(), "failed: 0 / successful run must not match: {:?}", sc.fail_line);
        assert!(sc.done_line.is_none());
        let sc = scan_all(&c, &format!("CB-STRESS start all logical CPUs for 600s\n{NG_PASS}CB-STRESS done: every stressor passed verification\n"));
        assert!(sc.fail_line.is_none());
        assert_eq!(sc.done_line.as_deref(), Some("CB-STRESS done: every stressor passed verification"));
        // each failure form on its own
        for bad in ["stress-ng: fail:  [1235] cpu: bad", "stress-ng: error: [9] cpu: out of memory", "stress-ng: info:  [1234] failed: 3: cpu (3)", "stress-ng: info:  [1234] unsuccessful run completed in 2.00 secs", "CB-STRESS FAIL core 3 (cpu 3): stress-ng exit code 2", "CB-STRESS FAIL stress-ng not found at /x (install the stress-ng package)"] {
            let sc = scan_all(&c, &format!("{NG_PASS}{bad}\n"));
            assert_eq!(sc.fail_line.as_deref(), Some(bad), "{bad}");
        }
        let sc = scan_all(&c, NG_FAIL);
        assert!(sc.fail_line.as_deref().unwrap().starts_with("stress-ng: fail:"), "{:?}", sc.fail_line);
    }

    #[test]
    fn mprime_patterns() {
        let r = mprime_torture(Path::new("/tmp/w/mprime"), Path::new("/opt/p95/mprime"));
        validate(&r).unwrap();
        let c = crate::recipe::compile_recipe(&r).unwrap();
        assert!(scan_all(&c, "[Thu Dec  3 10:00:00 2026]\nSelf-test 1344K passed!\nCB-STRESS done: mprime torture test ran 1200s without reporting an error\n").done_line.is_some());
        for bad in ["FATAL ERROR: Rounding was 0.5, expected less than 0.4", "Hardware failure detected running 1344K FFT size, consult stress.txt file.", "ERROR: ILLEGAL SUMOUT", "CB-STRESS FAIL mprime exited early with code 1"] {
            assert!(scan_all(&c, bad).fail_line.is_some(), "{bad}");
        }
    }

    /// Run the real wrapper with `sh` against a fake stress-ng, so the shell logic (markers, exit codes, pinning) is exercised.
    fn run_script(script: &str, args: &[&str]) -> (i32, String) {
        let st = std::process::Command::new("/bin/sh").arg("-c").arg(script).arg("cb-stress").args(args).stdin(std::process::Stdio::null()).status().unwrap();
        let log = std::fs::read_to_string(args[0]).unwrap_or_default();
        (st.code().unwrap_or(-1), log)
    }

    #[cfg(unix)]
    fn fake_tool(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    #[test]
    fn the_wrapper_script_marks_pass_fail_and_missing_tool() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("ng.log").to_string_lossy().into_owned();
        let ok = fake_tool(d.path(), "ng-ok", &format!("printf '%s' '{}'; echo \"args: $*\" >&2", NG_PASS.replace('\'', "")));
        let sc = |t: &str| {
            let r = stress_ng_all_cores(Path::new("/tmp"), Path::new("/x"));
            let c = crate::recipe::compile_recipe(&r).unwrap();
            scan_all(&c, t)
        };
        // all CPUs, passing
        let (code, text) = run_script(STRESS_NG_SCRIPT, &[&log, "1", ok.to_str().unwrap()]);
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("--cpu 0 --cpu-method all --verify --timeout 1s"), "{text}");
        assert!(sc(&text).done_line.is_some() && sc(&text).fail_line.is_none(), "{text}");
        // exit code 2 from stress-ng (a stressor failed) is a failure, with the log saying so
        let bad = fake_tool(d.path(), "ng-bad", "echo 'stress-ng: fail:  [1] cpu: bad' >&2; exit 2");
        let (code, text) = run_script(STRESS_NG_SCRIPT, &[&log, "1", bad.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(sc(&text).fail_line.is_some() && sc(&text).done_line.is_none(), "{text}");
        assert!(text.contains("CB-STRESS FAIL all CPUs: stress-ng exit code 2"), "{text}");
        // missing binary
        let (code, text) = run_script(STRESS_NG_SCRIPT, &[&log, "1", "/nonexistent/stress-ng"]);
        assert_eq!(code, 127);
        assert!(text.contains("CB-STRESS FAIL stress-ng not found") && text.contains("install the stress-ng package"), "{text}");
        // the log is truncated at start: a stale "done" from an earlier run cannot survive
        std::fs::write(&log, "CB-STRESS done: old\n").unwrap();
        let (_, text) = run_script(STRESS_NG_SCRIPT, &[&log, "1", "/nonexistent/stress-ng"]);
        assert!(!text.contains("done: old"));
        // per core: pinned with taskset, stops at the first failing core and names it
        if std::process::Command::new("taskset").args(["-c", "0", "true"]).status().map(|s| s.success()).unwrap_or(false) {
            let (code, text) = run_script(STRESS_NG_SCRIPT, &[&log, "1", ok.to_str().unwrap(), "0:0", "1:0"]);
            assert_eq!(code, 0, "{text}");
            assert!(text.contains("CB-STRESS core 0 cpu 0 start 1s") && text.contains("CB-STRESS core 1 ok") && text.contains("--cpu 1 --cpu-method all --verify"), "{text}");
            let (code, text) = run_script(STRESS_NG_SCRIPT, &[&log, "1", bad.to_str().unwrap(), "5:0", "6:0"]);
            assert_eq!(code, 1);
            assert!(text.contains("CB-STRESS FAIL core 5 (cpu 0)") && !text.contains("core 6"), "{text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_mprime_wrapper_treats_a_timeout_as_pass_and_an_early_exit_as_failure() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("results.txt").to_string_lossy().into_owned();
        let hang = fake_tool(d.path(), "mprime-hang", "sleep 30");
        let (code, text) = run_script(MPRIME_SCRIPT, &[&out, "1", hang.to_str().unwrap()]);
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("CB-STRESS done: mprime"), "{text}");
        let quick = fake_tool(d.path(), "mprime-quit", "exit 3");
        let (code, text) = run_script(MPRIME_SCRIPT, &[&out, "1", quick.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(text.contains("CB-STRESS FAIL mprime exited early with code 3"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn linux_install_reports_a_missing_stress_ng_and_installs_unapproved_recipes() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = BenchConfig::new(dir.path().join("data"), Topology::uniform(4, 2));
        cfg.tool_paths = Default::default();
        let store = RecipeStore::new(cfg.recipes_dir());
        // not probed (default): nothing about Linux tools is reported
        assert!(install_shipped(&cfg, &store).unwrap().iter().all(|s| !s.id.starts_with("stress")));
        // probed, stress-ng missing: said so, nothing installed
        cfg.tool_paths.probe_linux_tools = true;
        let st = install_shipped(&cfg, &store).unwrap();
        let ng: Vec<_> = st.iter().filter(|s| s.id.starts_with("stress-ng")).collect();
        assert_eq!(ng.len(), 2);
        assert!(ng.iter().all(|s| s.status.starts_with("skipped: stress-ng is not installed")), "{ng:?}");
        assert!(store.list().is_empty());
        // present: installed unapproved, idempotent
        let ngbin = fake_tool(dir.path(), "stress-ng", "true");
        cfg.tool_paths.stress_ng = Some(ngbin);
        let st = install_shipped(&cfg, &store).unwrap();
        assert!(st.iter().filter(|s| s.id.starts_with("stress-ng")).all(|s| s.status == "installed (needs approval)"), "{st:?}");
        assert!(install_shipped(&cfg, &store).unwrap().iter().filter(|s| s.id.starts_with("stress-ng")).all(|s| s.status == "already present"));
        assert!(store.list().iter().all(|r| r.approved_by.is_none()));
        assert!(store.verify_for_run("stress-ng-per-core").is_err(), "unapproved shipped recipe cannot run");
        // mprime only when its folder is configured
        assert!(!st.iter().any(|s| s.id == "mprime-torture"));
        cfg.tool_paths.mprime_dir = Some(dir.path().join("nomprime"));
        assert!(install_shipped(&cfg, &store).unwrap().iter().any(|s| s.id == "mprime-torture" && s.status.starts_with("skipped: no mprime")));
        fake_tool(dir.path(), "mprime", "true");
        cfg.tool_paths.mprime_dir = Some(dir.path().to_path_buf());
        assert!(install_shipped(&cfg, &store).unwrap().iter().any(|s| s.id == "mprime-torture" && s.status == "installed (needs approval)"));
    }

    #[test]
    fn find_in_path_finds_executables_only() {
        let d = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            fake_tool(d.path(), "stress-ng", "true");
            std::fs::write(d.path().join("plain"), "x").unwrap();
            let p = std::env::join_paths([Path::new("/nonexistent"), d.path()]).unwrap();
            assert_eq!(crate::config::find_in_path("stress-ng", &p), Some(d.path().join("stress-ng")));
            assert_eq!(crate::config::find_in_path("plain", &p), None);
        }
        let _ = d;
    }
}
