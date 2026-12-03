//! benchd: the Curve Bench privileged helper. It owns all hardware access, enforces the v1 hard limits and serves the
//! app's JSON-RPC (docs/CONTRACTS.md) over a named pipe (Windows) or unix socket (Linux).
//!
//! Layout: `limits` (hard limits, pure) -> `backends` (traits for the other crates) -> `fakes` (fixture-backed doubles) ->
//! `bridge` (cb-bridge supervisor) -> `sensors` (poll + stats; `disk` adds the OS disk counters to every snapshot) -> `runs` (one-run gate, recipe approvals) ->
//! `status` (the connection lamps: pure rules + the board that stamps `since`) ->
//! `daemon` (state, sessions, background tasks) -> `dispatch` (method table) -> `server` / `transport` (wire) -> `run` / `service`.
//! The real backends sit beside the fakes: `bios_real` (cb-bios), `events_real` (cb-events, Windows log) / `events_linux` (cb-events, systemd journal), `ledger_real` (cb-ledger),
//! `bench_real` (cb-bench).

#[macro_use]
pub mod util;
pub mod acl;
pub mod backends;
pub mod bench_real;
pub mod bios_real;
pub mod bridge;
pub mod daemon;
pub mod disk;
pub mod gpumem;
#[cfg(target_os = "linux")]
pub mod linux_bridge;
#[cfg(any(target_os = "linux", windows))]
pub mod gpu_nvml;
#[cfg(target_os = "linux")]
pub mod linux_smu;
pub mod dispatch;
pub mod events_real;
#[cfg(target_os = "linux")]
pub mod events_linux;
pub mod fakes;
pub mod ledger_real;
pub mod limits;
pub mod merged_bridge;
pub mod llmbench;
pub mod paths;
pub mod rpc;
pub mod run;
pub mod runs;
pub mod sensors;
pub mod smu_core;
pub mod win_drives;
pub mod spd_core;
pub mod intel_core;
pub mod levelzero_core;
#[cfg(windows)]
pub mod win_levelzero;
#[cfg(windows)]
pub mod win_intel;
pub mod superio_core;
#[cfg(windows)]
pub mod win_pawnio;
#[cfg(windows)]
pub mod win_lpcio;
#[cfg(windows)]
pub mod win_bridge;
pub mod server;
pub mod status;
pub mod sysinfo;
pub mod transport;
#[cfg(windows)]
pub mod service;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
