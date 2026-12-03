//! Runner configuration. Everything that differs between production, dev and tests is here, injectable.

use crate::topology::Topology;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Where the external tools live. User-configurable; nothing here is specific to one PC.
#[derive(Clone, Debug, Default)]
pub struct ToolPaths {
    /// Folder holding `script-corecycler.ps1` (e.g. `...\CoreCycler-v0.11.0.3`).
    pub corecycler_dir: Option<PathBuf>,
    /// Full path to `Cinebench.exe` of Cinebench R23.
    pub cinebench_r23_exe: Option<PathBuf>,
    /// Linux: look for the stress recipes' tools (`stress-ng`, mprime) and report each one found or missing when the shipped
    /// recipes are installed. Off by default (tests, Windows); `from_env` turns it on for Linux.
    pub probe_linux_tools: bool,
    /// Linux: `stress-ng` executable. `CB_STRESS_NG`, else the first `stress-ng` on PATH.
    pub stress_ng: Option<PathBuf>,
    /// Linux: folder holding Prime95's `mprime` (optional, `CB_MPRIME_DIR`).
    pub mprime_dir: Option<PathBuf>,
}

/// First executable file called `name` in `path` (a PATH-style string).
pub fn find_in_path(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}
#[cfg(not(unix))]
fn is_executable(p: &std::path::Path) -> bool {
    p.is_file()
}

impl ToolPaths {
    /// `CB_CORECYCLER_DIR` and `CB_CINEBENCH_R23_EXE` environment variables (the installer or the agent can set them); on Linux also
    /// `CB_STRESS_NG` / `CB_MPRIME_DIR` and a PATH search for `stress-ng`.
    pub fn from_env() -> Self {
        let get = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let linux = cfg!(target_os = "linux");
        ToolPaths {
            corecycler_dir: get("CB_CORECYCLER_DIR"),
            cinebench_r23_exe: get("CB_CINEBENCH_R23_EXE"),
            probe_linux_tools: linux,
            stress_ng: if linux { get("CB_STRESS_NG").or_else(|| std::env::var_os("PATH").and_then(|p| find_in_path("stress-ng", &p))) } else { None },
            mprime_dir: if linux { get("CB_MPRIME_DIR") } else { None },
        }
    }
}

#[derive(Clone, Debug)]
pub struct BenchConfig {
    /// `%ProgramData%\CurveBench` (Linux `/var/lib/curve-bench`). Holds `recipes\`, `runs\`.
    pub data_dir: PathBuf,
    pub topology: Topology,
    /// Hard cap on simultaneous load threads. The real driver refuses to exceed it.
    pub max_load_threads: usize,
    /// Seconds between crumbs (the PowerShell tool used 950 ms of sleep per step).
    pub tick: Duration,
    /// How often the recipe engine looks at the tool's log and process.
    pub poll: Duration,
    /// How often the event log is asked for WHEA events during a run.
    pub events_poll: Duration,
    /// Length of one "minute" of `timeout_min`. 60 s in production; tests shrink it.
    pub timeout_unit: Duration,
    /// Minimum time between progress notifications (state changes are always sent).
    pub progress_interval: Duration,
    /// Built-in tests stop themselves when Tctl reaches this. `None` disables.
    pub tctl_stop_c: Option<f64>,
    /// Safety: a built-in test stops (state `failed`, reason `sensors_lost`) and its load is stopped when there has been
    /// no fresh sensor snapshot with `cpu.tctl` in it for this long. Without temperature readings the Tctl limit above is
    /// blind, so a load test must not carry on. The clock starts when the run starts.
    pub sensors_lost_after: Duration,
    pub tool_paths: ToolPaths,
    /// Length of one "hour" of an overnight soak's `hours` param: 3600 s in production; tests shrink it (`until` is real clock time).
    pub soak_hour: Duration,
    /// How many CCDs the CPU has (`system.info` `cpu.ccds`); 0 = not known yet. The core probe needs it to pick each core's own CCD
    /// temperature (`ccd = core / cores_per_ccd`, see `probe::ccd_of_core`). Shared and atomic so benchd can fill it in once it has
    /// asked the bridge, after the runner was built; a plan reads it when it is built.
    pub ccd_count: Arc<AtomicU32>,
}

impl BenchConfig {
    pub fn new(data_dir: impl Into<PathBuf>, topology: Topology) -> Self {
        let logical = topology.logical_count().max(1);
        BenchConfig {
            data_dir: data_dir.into(),
            topology,
            max_load_threads: logical,
            tick: Duration::from_millis(950),
            poll: Duration::from_millis(1000),
            events_poll: Duration::from_secs(5),
            timeout_unit: Duration::from_secs(60),
            progress_interval: Duration::from_millis(1000),
            tctl_stop_c: Some(95.0),
            sensors_lost_after: Duration::from_secs(5),
            tool_paths: ToolPaths::from_env(),
            soak_hour: Duration::from_secs(3600),
            ccd_count: Arc::new(AtomicU32::new(0)),
        }
    }

    /// The CCD count, 0 when unknown.
    pub fn ccds(&self) -> u32 {
        self.ccd_count.load(Ordering::Relaxed)
    }

    pub fn set_ccds(&self, n: u32) {
        self.ccd_count.store(n, Ordering::Relaxed);
    }

    /// `%ProgramData%\CurveBench` on Windows, `/var/lib/curve-bench` elsewhere.
    pub fn default_data_dir() -> PathBuf {
        #[cfg(windows)]
        {
            let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
            base.join("CurveBench")
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/var/lib/curve-bench")
        }
    }

    pub fn recipes_dir(&self) -> PathBuf {
        self.data_dir.join("recipes")
    }
    /// Crumb logs and data files of built-in tests: `<data_dir>/runs/<test>/`.
    pub fn runs_dir(&self, test: &str) -> PathBuf {
        self.data_dir.join("runs").join(test)
    }
    /// One JSON file per run (state, last crumb), used to find runs a crash cut short.
    pub fn journal_dir(&self) -> PathBuf {
        self.data_dir.join("runs").join("journal")
    }
    /// Helper scripts the shipped recipes need (the Cinebench console capture).
    pub fn tools_dir(&self) -> PathBuf {
        self.data_dir.join("tools")
    }
}
