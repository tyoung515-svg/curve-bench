//! Curve Bench bench runner: built-in load tests and external tool recipes, run for benchd.
//!
//! benchd builds a [`BenchRunner`] from a [`BenchConfig`] and a set of [`Backends`], then serves
//! `bench.tests` -> [`BenchRunner::tests`], `bench.run` -> [`BenchRunner::run`], `bench.stop` -> [`BenchRunner::stop`],
//! `bench.recipe_save` -> [`BenchRunner::recipe_save`]. Progress comes out through the [`ProgressSink`] as
//! `cb_types::RunProgress`. Errors are [`BenchError`]s that map straight to the contract's JSON-RPC codes.
//!
//! Built-in tests (`plan`, `builtin`, `probe`): catch, screen, idle, vmap, probe, and the overnight soaks (`soak`, `power`):
//! soak_light, soak_idle, soak_heavy. External recipes (`recipe`, `recipe_run`): launched
//! through a [`Spawner`] (user-session spawner on Windows in the service, `StdSpawner` for dev), with approval and a
//! content hash checked at every launch.

pub mod backends;
pub mod builtin;
pub mod config;
pub mod crumb;
pub mod error;
pub mod fakes;
pub mod journal;
pub mod load;
pub mod plan;
pub mod power;
pub mod probe;
pub mod progress;
pub mod recipe;
pub mod recipe_run;
pub mod runner;
pub mod shipped;
pub mod soak;
pub mod spawn;
pub mod topology;
#[cfg(target_os = "linux")]
pub mod usersession;
pub mod util;
pub mod vmap;
#[cfg(windows)]
pub mod winsession;

pub use backends::{ChildProcess, Events, ProgressSink, Sensors, Spawner};
pub use config::{BenchConfig, ToolPaths};
pub use error::{BenchError, Result};
pub use load::{LoadDriver, ThreadLoad};
pub use power::{AwakeGuard, NullPower, PlanSleep, Power};
pub use runner::{Backends, BenchRunner, TestsResult};
pub use topology::Topology;

#[cfg(test)]
mod send_sync {
    fn assert_send_sync<T: Send + Sync>() {}
    #[test]
    fn the_runner_can_be_shared_across_threads() {
        assert_send_sync::<super::BenchRunner>();
        assert_send_sync::<super::ThreadLoad>();
    }
}
