//! Assembling and running a benchd: choose backends, create the daemon, bind the endpoint, serve until told to stop.
//! Shared by `run --console` and by the Windows service entry.
//!
//! Backends: with `--fake` everything answers from `fixtures/json`. Without it the real crates are wired:
//! cb-bios (BIOS settings), cb-events (Windows event log), cb-ledger (SQLite at `<data dir>\ledger.db`), cb-bench (the bench
//! runner, recipes in `<data dir>\recipes`) and the supervised cb-bridge. `--fake-bench` swaps only the bench runner for the
//! stand-in; its runs (and those of the `--bench-*` development flags) are not written to the ledger.

use crate::backends::*;
use crate::bench_real::{spawner_for, BenchSetup, CbBench};
use crate::bios_real::{native_nvram_source, CbBiosReader, NvramSource};
use crate::daemon::{Daemon, DaemonConfig};
use crate::fakes;
use crate::ledger_real::CbLedger;
use crate::paths::DataDir;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Endpoint {
    /// Windows: `\\.\pipe\<name>`.
    Pipe(String),
    /// Linux: socket path.
    Unix(PathBuf),
}

impl Endpoint {
    pub fn default_for_os() -> Endpoint {
        if cfg!(windows) { Endpoint::Pipe(cb_types::PIPE_NAME.to_string()) } else { Endpoint::Unix(PathBuf::from(cb_types::UNIX_SOCKET)) }
    }
    pub fn display(&self) -> String {
        match self {
            Endpoint::Pipe(n) => n.clone(),
            Endpoint::Unix(p) => p.display().to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub data_dir: DataDir,
    pub endpoint: Endpoint,
    /// All fake backends (fixtures). Only for dev and tests.
    pub fake: bool,
    /// Bridge executable. Default: `<folder of benchd>\cb-bridge\cb-bridge.exe`.
    pub bridge_exe: Option<PathBuf>,
    pub bridge_args: Vec<String>,
    pub bridge_request_timeout_ms: Option<u64>,
    /// Fake mode: the fake event source emits one fixture event per this many ms.
    pub fake_events_ms: Option<u64>,
    /// Fake mode: a fake run passes by itself after this many seconds.
    pub fake_run_secs: u64,
    /// Real mode: use the stand-in bench runner (it only pretends; runs are NOT written to the ledger). Without this the
    /// real runner (cb-bench) is used.
    pub fake_bench: bool,
    /// Running as the Windows service (LocalSystem): external tools are started in the logged-in user's session through
    /// `UserSessionSpawner`. Otherwise (`run --console`) they are plain children of benchd with benchd's own rights.
    pub as_service: bool,
    /// Development: the real runner with a stand-in load driver that generates no CPU load at all.
    pub bench_no_load: bool,
    /// Development: milliseconds per test step instead of 950. A shorter tick makes a test shorter, never heavier.
    pub bench_tick_ms: Option<u64>,
    /// Folder of CoreCycler (`script-corecycler.ps1`), for the shipped recipe. Default: env `CB_CORECYCLER_DIR`.
    pub corecycler_dir: Option<PathBuf>,
    /// Cinebench R23 `Cinebench.exe`, for the shipped recipe. Default: env `CB_CINEBENCH_R23_EXE`.
    pub cinebench_r23_exe: Option<PathBuf>,
    /// Folder of BIOS layout files. Default: `<benchd folder>\layouts`, then the repo's `layouts\`, then the compiled-in copies.
    pub layouts_dir: Option<PathBuf>,
    /// Read the BIOS settings variable from a saved dump (a file, or a folder of timestamped dumps) instead of firmware.
    /// Lets the BIOS reader run without elevation and, in tests, without touching NVRAM.
    pub nvram_file: Option<PathBuf>,
    pub owner_sid: Option<String>,
    /// Console runs may fall back to the invoking user's own SID when there is no owner.sid. The service never does.
    pub allow_current_user: bool,
    /// Apply the SYSTEM+Administrators ACL to the data folder (service mode).
    pub secure_data_dir: bool,
    pub print_ready: bool,
    pub poll_ms: Option<u64>,
    pub stats_persist_secs: Option<u64>,
    pub watchdog_secs: Option<u64>,
    /// How often the status lamps are re-checked, in ms (default 2000; floor 50).
    pub status_ms: Option<u64>,
}

impl RunOptions {
    pub fn new(data_dir: DataDir, endpoint: Endpoint) -> Self {
        RunOptions {
            data_dir,
            endpoint,
            fake: false,
            bridge_exe: None,
            bridge_args: vec![],
            bridge_request_timeout_ms: None,
            fake_events_ms: None,
            fake_run_secs: 30,
            fake_bench: false,
            as_service: false,
            bench_no_load: false,
            bench_tick_ms: None,
            corecycler_dir: None,
            cinebench_r23_exe: None,
            layouts_dir: None,
            nvram_file: None,
            owner_sid: None,
            allow_current_user: false,
            secure_data_dir: false,
            print_ready: false,
            poll_ms: None,
            stats_persist_secs: None,
            watchdog_secs: None,
            status_ms: None,
        }
    }
}

pub fn default_bridge_exe() -> PathBuf {
    let base = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default();
    base.join("cb-bridge").join(if cfg!(windows) { "cb-bridge.exe" } else { "cb-bridge" })
}

/// The owner SID for the pipe ACL: the explicit option, else `owner.sid`, else (console only) the invoking user.
pub fn resolve_owner_sid(opts: &RunOptions) -> Option<String> {
    use crate::acl::valid_sid;
    if let Some(s) = &opts.owner_sid {
        if valid_sid(s) {
            return Some(s.clone());
        }
        log_warn!("--owner-sid {s:?} is not a valid SID; ignoring it");
    }
    if let Ok(t) = std::fs::read_to_string(opts.data_dir.owner_sid()) {
        let t = t.trim();
        if valid_sid(t) {
            return Some(t.to_string());
        }
        log_warn!("{} does not hold a valid SID; ignoring it", opts.data_dir.owner_sid().display());
    }
    #[cfg(windows)]
    if opts.allow_current_user {
        match crate::acl::current_user_sid() {
            Ok(s) => return Some(s),
            Err(e) => log_warn!("cannot read the current user's SID: {e}"),
        }
    }
    None
}

/// The variable source for the BIOS reader: a saved dump when `--nvram-file` was given, else this OS's firmware API.
fn nvram_source(opts: &RunOptions) -> NvramSource {
    match &opts.nvram_file {
        Some(p) if p.is_dir() => Box::new(cb_bios::FileSource::dir(p)),
        Some(p) => Box::new(cb_bios::FileSource::file(p)),
        None => native_nvram_source(),
    }
}

/// True when the bench runs are not what they claim to be (a pretend runner, no load, or a shortened tick), so they must not
/// become permanent rows in a ledger that is not fake.
pub fn bench_is_stand_in(opts: &RunOptions) -> bool {
    !opts.fake && (opts.fake_bench || opts.bench_no_load || opts.bench_tick_ms.is_some())
}

/// The real bench runner (cb-bench), or `Unavailable::broken` saying why it cannot start (never a fake).
fn real_bench(opts: &RunOptions, events: Arc<dyn EventSource>) -> Arc<dyn BenchRunner> {
    let topology = match cb_bench::Topology::detect() {
        Ok(t) if t.core_count() > 0 => t,
        Ok(_) => return Arc::new(Unavailable::broken("the bench runner cannot start: the CPU topology is empty")),
        Err(e) => {
            log_error!("bench: cannot detect the CPU topology: {e}");
            return Arc::new(Unavailable::broken(format!("the bench runner cannot start: the CPU topology could not be read ({e})")));
        }
    };
    let mut setup = BenchSetup::new(opts.data_dir.clone(), topology);
    if opts.corecycler_dir.is_some() || opts.cinebench_r23_exe.is_some() {
        let mut t = cb_bench::ToolPaths::from_env();
        if let Some(d) = &opts.corecycler_dir {
            t.corecycler_dir = Some(d.clone());
        }
        if let Some(x) = &opts.cinebench_r23_exe {
            t.cinebench_r23_exe = Some(x.clone());
        }
        setup.tools = Some(t);
    }
    setup.tick = opts.bench_tick_ms.map(|ms| Duration::from_millis(ms.max(1)));
    let spawner = spawner_for(opts.as_service);
    if opts.bench_no_load {
        log_warn!("bench: --bench-no-load: the load driver is a stand-in, no CPU load will be generated; runs are not written to the ledger");
        let cfg = setup.config();
        return Arc::new(CbBench::new(cfg, events, spawner, Arc::new(cb_bench::fakes::FakeLoad::new())));
    }
    if opts.bench_tick_ms.is_some() {
        log_warn!("bench: --bench-tick-ms shortens every test step; runs are not written to the ledger");
    }
    Arc::new(CbBench::for_this_machine(&setup, events, spawner))
}

/// Linux events: machine checks and unclean shutdowns from the systemd journal, or `Unavailable::broken` saying why not.
#[cfg(target_os = "linux")]
fn linux_events(ledger: Option<Arc<CbLedger>>) -> Arc<dyn EventSource> {
    use crate::events_linux::{Journalctl, LinuxEventSource};
    if let Err(e) = LinuxEventSource::probe(&Journalctl) {
        log_error!("events: the journal cannot be read: {e}");
        return Arc::new(Unavailable::broken(format!("the Linux event source reads the systemd journal and it cannot be read: {e}")));
    }
    LinuxEventSource::log_alternatives();
    // logical CPU -> the bench's core index, so a machine check on a thread names the physical core to look at
    let core_of_cpu: cb_events::journal::CoreOfCpu = match cb_bench::Topology::detect() {
        Ok(t) => Arc::new(move |cpu| t.cores.iter().position(|c| c.contains(&(cpu as usize))).map(|i| i as u32)),
        Err(e) => {
            log_warn!("events: cannot detect the CPU topology, machine checks will name the logical CPU only: {e}");
            Arc::new(|_| None)
        }
    };
    Arc::new(LinuxEventSource::new(Arc::new(Journalctl), core_of_cpu, ledger))
}

/// The backends for a real run. Each one that cannot start says why through `Unavailable::broken`; none falls back to fixtures.
fn real_backends(opts: &RunOptions) -> Backends {
    let ledger = match CbLedger::open(&opts.data_dir.ledger_db()) {
        Ok(l) => {
            log_info!("ledger: {}", l.path().display());
            Some(Arc::new(l))
        }
        Err(e) => {
            log_error!("the ledger could not be opened: {e}");
            None
        }
    };
    let ledger_backend: Arc<dyn Ledger> = match &ledger {
        Some(l) => l.clone(),
        None => Arc::new(Unavailable::broken(format!(
            "the ledger could not be opened ({}); see benchd.log in the data folder",
            opts.data_dir.ledger_db().display()
        ))),
    };

    #[cfg(windows)]
    let events: Arc<dyn EventSource> = Arc::new(crate::events_real::CbEventSource::new(crate::events_real::windows_log_factory(), ledger.clone()));
    #[cfg(target_os = "linux")]
    let events: Arc<dyn EventSource> = linux_events(ledger.clone());
    #[cfg(not(any(windows, target_os = "linux")))]
    let events: Arc<dyn EventSource> = Arc::new(Unavailable::broken("there is no event source for this OS (Windows event log and the Linux journal are supported)"));

    let bench: Arc<dyn BenchRunner> = if opts.fake_bench {
        Arc::new(fakes::FakeBenchRunner::new(Some(Duration::from_secs(opts.fake_run_secs))))
    } else {
        real_bench(opts, events.clone())
    };

    // Linux reads sensors straight from sysfs (crate::linux_bridge); Windows swaps in the cb-bridge process in build_backends.
    #[cfg(target_os = "linux")]
    let bridge: Arc<dyn crate::backends::HwBridge> = Arc::new(crate::linux_bridge::LinuxBridge::new());
    #[cfg(not(target_os = "linux"))]
    let bridge: Arc<dyn crate::backends::HwBridge> = Arc::new(NoBridge);
    Backends {
        bridge,
        bios: Arc::new(CbBiosReader::for_this_machine(opts.layouts_dir.as_deref(), nvram_source(opts))),
        events,
        ledger: ledger_backend,
        bench,
    }
}

pub fn build_backends(opts: &RunOptions) -> Backends {
    let mut b = if opts.fake {
        fakes::fake_backends(opts.fake_events_ms.map(Duration::from_millis), Some(Duration::from_secs(opts.fake_run_secs)))
    } else {
        real_backends(opts)
    };
    // The bridge. Windows (real mode): the native in-process bridge over PawnIO (win_bridge), plus the C# cb-bridge as an
    // optional plug-in that only fills sensor gaps (merged_bridge) when it is installed next to benchd or named with
    // --bridge-exe. CB_NATIVE_BRIDGE=0 goes back to cb-bridge alone. Elsewhere: cb-bridge only when asked for explicitly.
    let plugin_exe = opts.bridge_exe.clone().or_else(|| (cfg!(windows) && !opts.fake).then(default_bridge_exe).filter(|p| p.exists()));
    let plugin: Option<Arc<dyn crate::backends::HwBridge>> = plugin_exe.map(|exe| {
        let mut cfg = crate::bridge::BridgeConfig::new(exe);
        cfg.args = opts.bridge_args.clone();
        if let Some(ms) = opts.bridge_request_timeout_ms {
            cfg.request_timeout = Duration::from_millis(ms);
            cfg.startup_timeout = Duration::from_millis(ms.max(1000));
        }
        Arc::new(crate::bridge::BridgeClient::new(cfg)) as Arc<dyn crate::backends::HwBridge>
    });
    #[cfg(windows)]
    {
        let native_ok = !opts.fake && std::env::var("CB_NATIVE_BRIDGE").map(|v| v != "0").unwrap_or(true);
        if native_ok {
            let native: Arc<dyn crate::backends::HwBridge> = Arc::new(crate::win_bridge::WinBridge::new());
            b.bridge = match plugin {
                Some(p) => Arc::new(crate::merged_bridge::MergedBridge::new(native, p)),
                None => native,
            };
            return b;
        }
    }
    if let Some(p) = plugin {
        b.bridge = p;
    }
    b
}

pub fn daemon_config(opts: &RunOptions) -> DaemonConfig {
    let mut c = DaemonConfig::new(opts.data_dir.clone());
    if let Some(ms) = opts.poll_ms {
        c.default_poll = Duration::from_millis(ms.max(crate::limits::MIN_SENSOR_INTERVAL_MS));
    }
    if let Some(s) = opts.stats_persist_secs {
        c.stats_persist_every = Duration::from_secs(s.max(1));
    }
    if let Some(ms) = opts.status_ms {
        c.status_tick = Duration::from_millis(ms.max(50));
    }
    if let Some(s) = opts.watchdog_secs {
        c.watchdog_tick = Duration::from_secs(s.max(1));
    }
    c.record_runs = !bench_is_stand_in(opts);
    // the fake backends answer from the fixtures, which already hold disk readings
    c.disk_counters = !opts.fake;
    c.gpu_counters = !opts.fake;
    c
}

/// Run benchd until `shutdown` resolves. Returns after the stats are saved and the bridge is stopped.
pub async fn run_daemon(opts: RunOptions, shutdown: impl Future<Output = ()>) -> Result<(), String> {
    opts.data_dir.ensure().map_err(|e| format!("cannot create the data folder {}: {e} (use --data-dir for a dev run without admin rights)", opts.data_dir.root.display()))?;
    #[cfg(windows)]
    if opts.secure_data_dir {
        crate::acl::secure_dir(opts.data_dir.root(), None).map_err(|e| format!("cannot apply the data folder ACL: {e}"))?;
    }
    let owner = resolve_owner_sid(&opts);
    log_info!("benchd {} starting; endpoint {}; data {}; owner sid {}", env!("CARGO_PKG_VERSION"), opts.endpoint.display(), opts.data_dir.root.display(), owner.as_deref().unwrap_or("(none: SYSTEM and Administrators only)"));

    let backends = build_backends(&opts);
    let daemon = Daemon::new(daemon_config(&opts), backends);
    if opts.fake {
        // the all-fake machine answers `gpu.memory` from made-up processes, like the rest of its data
        daemon.gpu_mem.set_source(Arc::new(crate::gpumem::FakeGpuMem::demo()));
    }
    daemon.start();
    // A run still marked running in the runner's journal never finished (the machine froze, lost power, or benchd was killed
    // mid-test). Close it with the last crumb and the reason, and write it to the ledger, before any client can connect.
    daemon.recover_interrupted_runs().await;
    // Probe caps in the background so the endpoint is up right away (the bridge may take a while to initialise).
    {
        let d = daemon.clone();
        tokio::spawn(async move {
            let info = d.system_info().await;
            log_info!("probed: cpu {:?}, bridge {}, caps co_read={} pbo_read={} shaper_read={} sensors={}", info.cpu.name, info.bridge, info.caps.co_read, info.caps.pbo_read, info.caps.shaper_read, info.caps.sensors);
        });
    }

    let served: Result<(), String> = match &opts.endpoint {
        #[cfg(windows)]
        Endpoint::Pipe(name) => {
            let sddl = crate::acl::pipe_sddl(owner.as_deref())?;
            let listener = crate::transport::PipeListener::bind(name, &sddl).map_err(|e| format!("cannot create the pipe {name}: {e}"))?;
            if opts.print_ready {
                println!("LISTENING {}", listener.name());
            }
            log_info!("listening on {}", listener.name());
            tokio::select! {
                r = listener.serve(daemon.clone()) => r.map_err(|e| format!("pipe server stopped: {e}")),
                _ = shutdown => Ok(()),
            }
        }
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            let listener = crate::transport::bind_unix(path).map_err(|e| format!("cannot create the socket {}: {e}", path.display()))?;
            if opts.print_ready {
                println!("LISTENING {}", path.display());
            }
            tokio::select! {
                r = crate::transport::serve_unix(daemon.clone(), listener) => r.map_err(|e| format!("socket server stopped: {e}")),
                _ = shutdown => Ok(()),
            }
        }
        #[allow(unreachable_patterns)]
        other => Err(format!("endpoint {} is not supported on this OS", other.display())),
    };
    let _ = &owner;
    daemon.shutdown().await;
    log_info!("benchd stopped");
    served
}
