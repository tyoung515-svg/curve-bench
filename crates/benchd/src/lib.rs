//! benchd: the Curve Bench privileged helper. It owns all hardware access, enforces the v1 hard limits and serves the
//! app's JSON-RPC (docs/CONTRACTS.md) over a named pipe (Windows) or unix socket (Linux).
//!
//! Layout: `limits` (hard limits, pure) -> `backends` (traits for the other crates) -> `fakes` (fixture-backed doubles) ->
//! `bridge` (cb-bridge supervisor) -> `sensors` (poll + stats) -> `runs` (one-run gate, recipe approvals) ->
//! `daemon` (state, sessions, background tasks) -> `dispatch` (method table) -> `server` / `transport` (wire) -> `run` / `service`.
//! The real backends sit beside the fakes: `bios_real` (cb-bios), `events_real` (cb-events), `ledger_real` (cb-ledger),
//! `bench_real` (cb-bench).

#[macro_use]
pub mod util;
pub mod acl;
pub mod backends;
pub mod bench_real;
pub mod bios_real;
pub mod bridge;
pub mod daemon;
pub mod dispatch;
pub mod events_real;
pub mod fakes;
pub mod ledger_real;
pub mod limits;
pub mod paths;
pub mod rpc;
pub mod run;
pub mod runs;
pub mod sensors;
pub mod server;
pub mod sysinfo;
pub mod transport;
#[cfg(windows)]
pub mod service;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
