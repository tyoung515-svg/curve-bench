//! Everything the runner needs from the outside world, behind traits.
//!
//! benchd provides `Sensors` (from the bridge) and `Events` (from the events crate) and a `ProgressSink` that turns
//! progress into `bench.progress` notifications. `Spawner` has two real implementations (`spawn::StdSpawner` for dev
//! and tests, `winsession::UserSessionSpawner` for the service) and `load::ThreadLoad` is the real load driver.
//! Fakes for all of them are in `fakes`.

use cb_types::{Event, Launch, RunProgress, Snapshot};
use std::io;

/// Live sensor readings (the bridge in production). `None` means "no sensors right now"; the runner then
/// leaves the sensor columns out instead of writing zeros.
pub trait Sensors: Send + Sync {
    fn snapshot(&self) -> Option<Snapshot>;
}

/// Windows event log (or whatever the platform has). Returns every event of interest recorded at or after `since`
/// (RFC 3339). The runner looks at `kind`: WHEA (corrected or fatal) and unclean shutdown.
pub trait Events: Send + Sync {
    fn events_since(&self, since: &str) -> Vec<Event>;
}

/// Receives a copy of every `RunProgress` the runner emits. benchd forwards them as `bench.progress`.
pub trait ProgressSink: Send + Sync {
    fn emit(&self, progress: &RunProgress);
}

/// A running external tool. Killing it must kill the whole process tree: CoreCycler starts y-cruncher, and a
/// stress load left running after a "stop" is exactly what a bench PC must never have.
pub trait ChildProcess: Send {
    fn id(&self) -> u32;
    /// `Some(exit code)` once the process has exited.
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    /// Kill the process and everything it started, then wait for the main process to be gone.
    fn kill_tree(&mut self) -> io::Result<()>;
}

/// Starts external tools. Production: in the logged-in user's desktop session, as that user, not elevated.
pub trait Spawner: Send + Sync {
    fn spawn(&self, launch: &Launch) -> io::Result<Box<dyn ChildProcess>>;
}

pub fn reading(snap: &Snapshot, id: &str) -> Option<f64> {
    snap.readings.iter().find(|r| r.id == id).map(|r| r.value)
}
