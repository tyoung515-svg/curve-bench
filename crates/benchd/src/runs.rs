//! Bench-run bookkeeping that benchd enforces itself, whatever the runner does:
//! * [`RunGate`]: only one run at a time (Busy -32004), with a deadline backstop so a run always ends.
//! * [`ApprovalStore`]: external recipes run only after `approved_by` is set; benchd keeps the SHA-256 of what was approved
//!   in its own file and re-checks it at launch, independent of the runner's recipe store.

use crate::limits;
use crate::rpc::RpcFail;
use crate::util;
use cb_types::{Recipe, RunProgress, RunState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

// ====================================================================================================
// One run at a time
// ====================================================================================================

#[derive(Debug, Clone)]
pub struct ActiveRun {
    pub run_id: Option<String>,
    pub test: String,
    pub profile: Option<String>,
    pub started: Instant,
    /// When benchd stops the run itself (recipe timeout, or the built-in cap), plus the grace period.
    pub deadline: Instant,
    /// The last progress the runner reported, used to describe a forced stop.
    pub last: Option<RunProgress>,
    /// The external recipe the run launches: its own id for a recipe run, the `recipe` param of `soak_heavy`. Editing it while it
    /// runs is refused.
    pub recipe: Option<String>,
    /// `tune.live` as read just before the runner was asked to start (CO, PBO, Shaper, or the reason each is missing),
    /// written into the run's ledger row as `data.live_tune` so a run records what the chip really ran, not only the profile tag.
    pub live_tune: Option<serde_json::Value>,
}

/// A reservation of the single run slot. Obtained before the runner is asked to start anything, so two
/// concurrent `bench.run` calls cannot both get through.
#[derive(Debug)]
pub struct Reservation(u64);

#[derive(Default)]
struct GateInner {
    active: Option<ActiveRun>,
    token: u64,
    next_token: u64,
    /// Terminal progress seen before the runner returned the run id (a run that fails instantly).
    early_terminal: Vec<String>,
}

#[derive(Default)]
pub struct RunGate {
    st: Mutex<GateInner>,
}

fn is_terminal(s: RunState) -> bool {
    !matches!(s, RunState::Running)
}

impl RunGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the slot or fail with Busy (naming the active run when its id is known).
    pub fn reserve(&self, test: &str, profile: Option<String>, max_duration: Duration) -> Result<Reservation, RpcFail> {
        let mut g = self.st.lock().unwrap();
        if let Some(a) = &g.active {
            return Err(RpcFail::busy(a.run_id.as_deref().unwrap_or("")));
        }
        g.next_token += 1;
        g.token = g.next_token;
        let now = Instant::now();
        g.active = Some(ActiveRun {
            run_id: None,
            test: test.to_string(),
            profile,
            started: now,
            deadline: now + max_duration + Duration::from_secs(limits::RUN_DEADLINE_GRACE_SECS),
            last: None,
            recipe: None,
            live_tune: None,
        });
        g.early_terminal.clear();
        Ok(Reservation(g.token))
    }

    /// Say which external recipe the reserved run launches (see [`ActiveRun::recipe`]).
    pub fn note_recipe(&self, r: &Reservation, recipe: &str) {
        let mut g = self.st.lock().unwrap();
        if g.token == r.0 {
            if let Some(a) = g.active.as_mut() {
                a.recipe = Some(recipe.to_string());
            }
        }
    }

    /// Keep the `tune.live` snapshot taken at run start (see [`ActiveRun::live_tune`]).
    pub fn note_live(&self, r: &Reservation, live: serde_json::Value) {
        let mut g = self.st.lock().unwrap();
        if g.token == r.0 {
            if let Some(a) = g.active.as_mut() {
                a.live_tune = Some(live);
            }
        }
    }

    /// The runner started the run. If it already reported a terminal state, the slot is freed at once and `false` is returned.
    pub fn bind(&self, r: &Reservation, run_id: &str) -> bool {
        let mut g = self.st.lock().unwrap();
        if g.token != r.0 || g.active.is_none() {
            return false;
        }
        if g.early_terminal.iter().any(|x| x == run_id) {
            g.active = None;
            return false;
        }
        g.active.as_mut().unwrap().run_id = Some(run_id.to_string());
        true
    }

    /// The runner refused to start: give the slot back.
    pub fn cancel(&self, r: &Reservation) {
        let mut g = self.st.lock().unwrap();
        if g.token == r.0 {
            g.active = None;
        }
    }

    /// Feed every progress report through here. Returns the finished run when this report ended the active run.
    pub fn on_progress(&self, p: &RunProgress) -> Option<ActiveRun> {
        let mut g = self.st.lock().unwrap();
        let matches_active = match g.active.as_ref() {
            Some(a) => a.run_id.as_deref() == Some(p.run_id.as_str()),
            None => false,
        };
        if matches_active {
            if is_terminal(p.state) {
                let mut done = g.active.take().unwrap();
                done.last = Some(p.clone());
                return Some(done);
            }
            g.active.as_mut().unwrap().last = Some(p.clone());
        } else if g.active.as_ref().is_some_and(|a| a.run_id.is_none()) && is_terminal(p.state) && g.early_terminal.len() < 8 {
            g.early_terminal.push(p.run_id.clone());
        }
        None
    }

    pub fn active(&self) -> Option<ActiveRun> {
        self.st.lock().unwrap().active.clone()
    }

    pub fn is_active(&self, run_id: &str) -> bool {
        self.st.lock().unwrap().active.as_ref().is_some_and(|a| a.run_id.as_deref() == Some(run_id))
    }

    /// The active run if its deadline has passed.
    pub fn expired(&self, now: Instant) -> Option<ActiveRun> {
        self.st.lock().unwrap().active.clone().filter(|a| now >= a.deadline)
    }

    /// Free the slot unconditionally (used after benchd itself stopped an overdue run).
    pub fn force_release(&self, run_id: &str) -> Option<ActiveRun> {
        let mut g = self.st.lock().unwrap();
        if g.active.as_ref().is_some_and(|a| a.run_id.as_deref() == Some(run_id)) {
            return g.active.take();
        }
        None
    }
}

// ====================================================================================================
// Recipe approvals
// ====================================================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Approval {
    pub sha256: String,
    pub approved_by: String,
    pub approved_at: String,
}

/// benchd's own record of what was approved: `recipe-approvals.json` in the data dir (SYSTEM/Administrators only).
pub struct ApprovalStore {
    path: Option<PathBuf>,
    map: Mutex<BTreeMap<String, Approval>>,
}

impl ApprovalStore {
    /// In memory only (tests).
    pub fn in_memory() -> Self {
        ApprovalStore { path: None, map: Mutex::new(BTreeMap::new()) }
    }

    pub fn load(path: PathBuf) -> Self {
        let map = match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).unwrap_or_else(|e| {
                // An unreadable approvals file means NO recipe is approved. That is the safe direction.
                log_warn!("recipe approvals file {} is unreadable ({e}); treating every recipe as unapproved", path.display());
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        ApprovalStore { path: Some(path), map: Mutex::new(map) }
    }

    /// Record the approval of exactly this recipe content. The caller has already validated `approved_by`.
    pub fn approve(&self, r: &Recipe, approved_by: &str) -> std::io::Result<Approval> {
        let a = Approval { sha256: limits::recipe_hash(r), approved_by: approved_by.to_string(), approved_at: util::now_ts() };
        let mut g = self.map.lock().unwrap();
        let mut next = g.clone();
        next.insert(r.id.clone(), a.clone());
        if let Some(p) = &self.path {
            util::atomic_write(p, &serde_json::to_vec_pretty(&next).expect("approvals serialize"))?;
        }
        *g = next;
        Ok(a)
    }

    pub fn get(&self, id: &str) -> Option<Approval> {
        self.map.lock().unwrap().get(id).cloned()
    }

    /// The launch check: the recipe in hand must carry `approved_by`, be on benchd's approval list, and still hash to what was approved.
    pub fn check_for_launch(&self, r: &Recipe) -> Result<(), RpcFail> {
        limits::check_approver(r.approved_by.as_deref())?;
        let a = self
            .get(&r.id)
            .ok_or_else(|| RpcFail::limit("recipe.not_approved", format!("recipe {} has no approval on record in benchd; save it with bench.recipe_save first", r.id)))?;
        let now = limits::recipe_hash(r);
        if now != a.sha256 {
            return Err(RpcFail::limit(
                "recipe.hash_mismatch",
                format!("recipe {} changed since it was approved (approved {}, now {}); approve it again", r.id, &a.sha256[..12], &now[..12]),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::err;

    fn progress(id: &str, state: RunState) -> RunProgress {
        RunProgress { run_id: id.into(), test: "catch".into(), state, pct: 0.0, crumb: String::new(), started: "t".into(), ended: None, result: None }
    }

    fn recipe() -> Recipe {
        serde_json::from_str(crate::fakes::FIX_RECIPE).unwrap()
    }

    #[test]
    fn second_run_is_busy_until_the_first_ends() {
        let g = RunGate::new();
        let r = g.reserve("catch", Some("C9".into()), Duration::from_secs(60)).unwrap();
        // while reserved but not yet bound, a second request is already Busy
        assert_eq!(g.reserve("catch", None, Duration::from_secs(60)).unwrap_err().code, err::BUSY);
        assert!(g.bind(&r, "run-1"));
        let e = g.reserve("other", None, Duration::from_secs(60)).unwrap_err();
        assert_eq!(e.code, err::BUSY);
        assert_eq!(e.data["run_id"], "run-1");
        // progress that is not terminal keeps the slot
        assert!(g.on_progress(&progress("run-1", RunState::Running)).is_none());
        assert!(g.reserve("other", None, Duration::from_secs(60)).is_err());
        // terminal frees it
        let done = g.on_progress(&progress("run-1", RunState::Passed)).unwrap();
        assert_eq!(done.profile.as_deref(), Some("C9"));
        assert!(g.reserve("other", None, Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn failed_start_gives_the_slot_back() {
        let g = RunGate::new();
        let r = g.reserve("catch", None, Duration::from_secs(60)).unwrap();
        g.cancel(&r);
        assert!(g.active().is_none());
        assert!(g.reserve("catch", None, Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn stale_cancel_does_not_free_a_newer_run() {
        let g = RunGate::new();
        let r1 = g.reserve("a", None, Duration::from_secs(60)).unwrap();
        g.cancel(&r1);
        let _r2 = g.reserve("b", None, Duration::from_secs(60)).unwrap();
        g.cancel(&r1);
        assert_eq!(g.active().unwrap().test, "b");
    }

    #[test]
    fn instant_failure_before_run_id_is_returned_frees_the_slot() {
        let g = RunGate::new();
        let r = g.reserve("catch", None, Duration::from_secs(60)).unwrap();
        // the runner reports `failed` from inside start(), before start() returns the id
        assert!(g.on_progress(&progress("run-9", RunState::Failed)).is_none());
        assert!(!g.bind(&r, "run-9"), "run already over");
        assert!(g.active().is_none());
    }

    #[test]
    fn progress_for_another_run_is_ignored() {
        let g = RunGate::new();
        let r = g.reserve("catch", None, Duration::from_secs(60)).unwrap();
        g.bind(&r, "run-1");
        assert!(g.on_progress(&progress("run-2", RunState::Passed)).is_none());
        assert!(g.is_active("run-1"));
    }

    #[test]
    fn a_run_always_ends_by_its_deadline() {
        let g = RunGate::new();
        let r = g.reserve("catch", None, Duration::from_secs(0)).unwrap();
        g.bind(&r, "run-1");
        let before = Instant::now();
        assert!(g.expired(before).is_none(), "grace period has not passed");
        let later = before + Duration::from_secs(limits::RUN_DEADLINE_GRACE_SECS + 1);
        assert_eq!(g.expired(later).unwrap().run_id.as_deref(), Some("run-1"));
        assert!(g.force_release("run-1").is_some());
        assert!(g.active().is_none());
        assert!(g.force_release("run-1").is_none());
    }

    #[test]
    fn unapproved_recipe_cannot_launch() {
        let s = ApprovalStore::in_memory();
        let mut r = recipe();
        // the stored recipe says approved_by: user, but benchd has no record of approving it
        assert_eq!(s.check_for_launch(&r).unwrap_err().data["limit"], "recipe.not_approved");
        // no approver at all
        r.approved_by = None;
        assert_eq!(s.check_for_launch(&r).unwrap_err().data["limit"], "recipe.approval");
    }

    #[test]
    fn approved_recipe_launches_and_any_edit_is_caught() {
        let s = ApprovalStore::in_memory();
        let r = recipe();
        s.approve(&r, "user").unwrap();
        assert!(s.check_for_launch(&r).is_ok());
        let mut edited = r.clone();
        edited.launch.args.push("-Evil".into());
        let e = s.check_for_launch(&edited).unwrap_err();
        assert_eq!(e.code, err::LIMIT_REFUSED);
        assert_eq!(e.data["limit"], "recipe.hash_mismatch");
        // approving the new content makes it runnable, the old content no longer is
        s.approve(&edited, "user").unwrap();
        assert!(s.check_for_launch(&edited).is_ok());
        assert_eq!(s.check_for_launch(&r).unwrap_err().data["limit"], "recipe.hash_mismatch");
    }

    #[test]
    fn approvals_persist_across_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("recipe-approvals.json");
        let r = recipe();
        ApprovalStore::load(p.clone()).approve(&r, "mode:yolo").unwrap();
        let again = ApprovalStore::load(p.clone());
        assert!(again.check_for_launch(&r).is_ok());
        assert_eq!(again.get(&r.id).unwrap().approved_by, "mode:yolo");
        // a corrupt file approves nothing
        std::fs::write(&p, "garbage").unwrap();
        assert!(ApprovalStore::load(p).check_for_launch(&r).is_err());
    }
}
