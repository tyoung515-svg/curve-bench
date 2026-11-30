//! Run journal: one small JSON file per run, rewritten atomically on every state change. After a crash or an unclean
//! shutdown, a file still saying "running" means that run never finished. `BenchRunner::recover_interrupted` turns
//! those into failed runs and names the last crumb.

use crate::error::Result;
use cb_types::{RunProgress, RunState};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub progress: RunProgress,
    pub profile: Option<String>,
    pub params: serde_json::Value,
    /// Crumb log of a built-in test.
    pub log: Option<String>,
    /// Pid of the external tool, for recipes.
    pub tool_pid: Option<u32>,
}

pub struct Journal {
    dir: PathBuf,
}

impl Journal {
    pub fn new(dir: PathBuf) -> Self {
        Journal { dir }
    }

    fn path(&self, run_id: &str) -> PathBuf {
        self.dir.join(format!("{}.json", crate::crumb::sanitize(run_id)))
    }

    pub fn write(&self, e: &JournalEntry) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let p = self.path(&e.progress.run_id);
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(e).map_err(|x| crate::error::BenchError::Io(x.to_string()))?)?;
        std::fs::rename(&tmp, &p)?;
        Ok(())
    }

    pub fn read(&self, run_id: &str) -> Option<JournalEntry> {
        read_entry(&self.path(run_id))
    }

    /// Every entry still marked `running`.
    pub fn running(&self) -> Vec<JournalEntry> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                if e.path().extension().map(|x| x == "json").unwrap_or(false) {
                    if let Some(je) = read_entry(&e.path()) {
                        if je.progress.state == RunState::Running {
                            out.push(je);
                        }
                    }
                }
            }
        }
        out.sort_by(|a, b| a.progress.started.cmp(&b.progress.started));
        out
    }
}

fn read_entry(p: &Path) -> Option<JournalEntry> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

impl Journal {
    /// Delete the oldest FINISHED entries beyond `keep`. Entries still marked `running` are never touched (recovery
    /// needs them). Best effort: errors are ignored.
    pub fn prune(&self, keep: usize) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        let mut done: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "json").unwrap_or(false) {
                if let Some(je) = read_entry(&p) {
                    if je.progress.state != RunState::Running {
                        done.push((e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p));
                    }
                }
            }
        }
        done.sort();
        let excess = done.len().saturating_sub(keep);
        for (_, p) in done.into_iter().take(excess) {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, state: RunState) -> JournalEntry {
        JournalEntry {
            progress: RunProgress { run_id: id.into(), test: "t".into(), state, pct: 0.0, crumb: String::new(), started: "2026-11-30T20:00:00+07:00".into(), ended: None, result: None },
            profile: None,
            params: serde_json::Value::Null,
            log: None,
            tool_pid: None,
        }
    }

    #[test]
    fn prune_keeps_running_entries_and_the_newest_finished_ones() {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::new(dir.path().to_path_buf());
        j.write(&entry("run-live", RunState::Running)).unwrap();
        for i in 0..5 {
            j.write(&entry(&format!("run-{i}"), RunState::Passed)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        j.prune(2);
        assert!(j.read("run-live").is_some(), "running entries are never pruned");
        let left: Vec<_> = (0..5).filter(|i| j.read(&format!("run-{i}")).is_some()).collect();
        assert_eq!(left, vec![3, 4]);
        assert_eq!(j.running().len(), 1);
    }
}
