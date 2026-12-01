//! Recipe engine against a fake tool (`cb-bench-faketool`): pass, fail patterns, stale logs, timeout, stop, Busy,
//! approval and hash re-check, WHEA, process-tree kill. No CPU load is generated.

mod common;
use cb_bench::fakes::{unclean_shutdown_event, whea_event};
use cb_bench::journal::{Journal, JournalEntry};
use cb_bench::spawn::pid_alive;
use cb_bench::BenchError;
use cb_types::{err, RunProgress, RunState};
use common::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn res(p: &RunProgress) -> &Value {
    p.result.as_ref().expect("terminal progress carries a result")
}

#[test]
fn tool_writes_done_line_and_the_run_passes() {
    let h = harness();
    h.save(h.recipe("pass1", "done", &["--lines", "3"]));
    let p = h.run_to_end("pass1", json!({}));
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    assert_eq!(p.pct, 100.0);
    assert!(p.ended.is_some());
    let r = res(&p);
    assert_eq!(r["reason"], "none");
    assert_eq!(r["exit_code"], 0);
    assert_eq!(r["matched_line"], "CoreCycler finished!");
    assert!(r["log_files"][0].as_str().unwrap().ends_with("run.log"));
    // notifications: a first `running`, then exactly one terminal state at the end
    let all = h.sink.all();
    assert_eq!(all.first().unwrap().state, RunState::Running);
    assert_eq!(all.last().unwrap().state, RunState::Passed);
    assert_eq!(all.iter().filter(|x| x.state != RunState::Running).count(), 1);
    assert!(all.iter().all(|x| x.run_id == p.run_id && x.test == "pass1"));
    // a finished run is not "running" in the journal, so recovery finds nothing
    assert!(h.runner.recover_interrupted().is_empty());
    assert!(h.runner.active_run().is_none());
}

#[test]
fn a_stale_done_line_from_an_old_log_never_passes_a_new_run() {
    let h = harness();
    std::fs::write(h.tool_dir.join("logs").join("old.log"), "CoreCycler finished!\n").unwrap();
    // the tool exits without writing the done text
    h.save(h.recipe("stale", "exit0", &["--lines", "2"]));
    let p = h.run_to_end("stale", json!({}));
    assert_eq!(p.state, RunState::Failed);
    assert_eq!(res(&p)["reason"], "exited_without_done");
    assert_eq!(res(&p)["exit_code"], 0);
}

#[test]
fn error_pattern_fails_the_run_and_kills_the_tool() {
    let h = harness();
    h.save(h.recipe("err1", "error", &["--lines", "2"]));
    let p = h.run_to_end("err1", json!({}));
    assert_eq!(p.state, RunState::Failed);
    let r = res(&p);
    assert_eq!(r["reason"], "fail_pattern");
    assert!(r["detail"].as_str().unwrap().contains("ERROR: simulated failure at core 3"));
    assert_dead(r["pid"].as_u64().unwrap());
    assert!(p.crumb.starts_with("failed: ERROR"), "{}", p.crumb);
}

#[test]
fn a_tool_that_hangs_is_killed_at_the_timeout() {
    let h = harness();
    let mut r = h.recipe("hang1", "hang", &["--lines", "1"]);
    r.timeout_min = 1; // 0.4 s
    h.save(r);
    let t = Instant::now();
    let p = h.run_to_end("hang1", json!({}));
    assert_eq!(p.state, RunState::Failed);
    assert_eq!(res(&p)["reason"], "timeout");
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_dead(res(&p)["pid"].as_u64().unwrap());
}

#[test]
fn stop_kills_the_tool_and_reports_stopped() {
    let h = harness();
    h.save(h.recipe("stop1", "hang", &["--lines", "1"]));
    let id = h.runner.run("stop1", &json!({}), None).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    h.runner.stop(&id).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Stopped);
    assert_eq!(res(&p)["outcome"], "stopped");
    assert_dead(res(&p)["pid"].as_u64().unwrap());
    // stopping a finished run is fine; an unknown id is NotFound
    h.runner.stop(&id).unwrap();
    assert_eq!(h.runner.stop("nope").unwrap_err().code(), err::NOT_FOUND);
}

#[test]
fn only_one_run_at_a_time_and_the_slot_frees_when_it_ends() {
    let h = harness();
    h.save(h.recipe("busy1", "hang", &["--lines", "1"]));
    h.save(h.recipe("busy2", "done", &[]));
    let id = h.runner.run("busy1", &json!({}), None).unwrap();
    match h.runner.run("busy2", &json!({}), None) {
        Err(e @ BenchError::Busy { .. }) => {
            assert_eq!(e.code(), err::BUSY);
            assert_eq!(e.to_rpc_error().data.unwrap()["run_id"], id.as_str());
        }
        other => panic!("expected Busy, got {other:?}"),
    }
    // a built-in is refused too
    assert!(matches!(h.runner.run("catch", &json!({"rounds": 1}), None), Err(BenchError::Busy { .. })));
    h.runner.stop(&id).unwrap();
    h.finish(&id);
    // the terminal notification has been sent, so a client reacting to it can start the next run immediately
    let id2 = h.runner.run("busy2", &json!({}), None).expect("slot is free once the run ended");
    assert_eq!(h.finish(&id2).state, RunState::Passed);
}

#[test]
fn approval_is_required_and_the_hash_is_rechecked_at_every_launch() {
    let h = harness();
    // unknown recipe
    assert_eq!(h.runner.run("ghost", &json!({}), None).unwrap_err().code(), err::NOT_FOUND);
    // a shipped-style pending recipe cannot run
    let dir = h.runner.config().recipes_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pending.json"), serde_json::to_vec(&h.recipe("pending", "done", &[])).unwrap()).unwrap();
    let e = h.runner.run("pending", &json!({}), None).unwrap_err();
    assert_eq!(e.code(), err::LIMIT_REFUSED);
    assert_eq!(e.to_rpc_error().data.unwrap()["limit"], "recipe_approval");
    // approve (by user), run, then tamper with the stored file
    h.runner.recipe_save(h.recipe("tamper", "done", &[]), "user").unwrap();
    assert_eq!(h.run_to_end("tamper", json!({})).state, RunState::Passed);
    let p = dir.join("tamper.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    v["launch"]["args"].as_array_mut().unwrap().push(json!("--evil"));
    std::fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    let e = h.runner.run("tamper", &json!({}), None).unwrap_err();
    assert_eq!(e.code(), err::LIMIT_REFUSED);
    assert_eq!(e.to_rpc_error().data.unwrap()["limit"], "recipe_hash");
    assert!(h.runner.active_run().is_none(), "a refused run never takes the slot");
    // YOLO may approve; anything else may not
    assert!(h.runner.recipe_save(h.recipe("tamper", "done", &[]), "mode:yolo").is_ok());
    assert_eq!(h.run_to_end("tamper", json!({})).state, RunState::Passed);
    assert_eq!(h.runner.recipe_save(h.recipe("x1", "done", &[]), "agent").unwrap_err().code(), -32602);
    // recipes take no params
    assert_eq!(h.runner.run("tamper", &json!({"rounds": 3}), None).unwrap_err().code(), -32602);
}

#[test]
fn whea_during_the_run_fails_it_when_the_recipe_asks_for_that() {
    let h = harness();
    let mut r = h.recipe("whea1", "hang", &["--lines", "1"]);
    r.timeout_min = 20;
    h.save(r);
    // an old event (before the run) is ignored; a new one fails the run
    h.events.push(whea_event(7, Some(ts_hours_ago(2))));
    let id = h.runner.run("whea1", &json!({}), None).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.runner.status(&id).unwrap().state, RunState::Running, "an old WHEA event does not count");
    h.events.push(whea_event(1, None));
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Failed);
    let r = res(&p);
    assert_eq!(r["reason"], "whea");
    assert_eq!(r["whea"][0]["core"], 1);
    assert_dead(r["pid"].as_u64().unwrap());
}

#[test]
fn whea_is_ignored_when_the_recipe_does_not_ask_for_it_and_checked_once_more_before_a_pass() {
    let h = harness();
    let mut r = h.recipe("whea2", "done", &[]);
    r.fail = json!({"patterns": ["ERROR"], "whea": false, "unclean_shutdown": false});
    h.save(r);
    h.events.push(whea_event(2, None));
    assert_eq!(h.run_to_end("whea2", json!({})).state, RunState::Passed);

    // a WHEA event logged at the very end still fails a recipe that asked for it: the tool finishes at once, the event
    // is already there, and the final check before the pass catches it
    let h = harness();
    h.save(h.recipe("whea3", "done", &[]));
    h.events.push(whea_event(4, None));
    let p = h.run_to_end("whea3", json!({}));
    assert_eq!(p.state, RunState::Failed);
    assert_eq!(res(&p)["reason"], "whea");
}

#[test]
fn killing_the_tool_kills_what_it_started() {
    let h = harness();
    let pidfile = h.dir.path().join("child.pid");
    h.save(h.recipe("tree1", "hang", &["--lines", "1", "--spawn-child", pidfile.to_str().unwrap()]));
    let id = h.runner.run("tree1", &json!({}), None).unwrap();
    let t = Instant::now();
    while !pidfile.exists() {
        assert!(t.elapsed() < Duration::from_secs(5), "tool never wrote the child pid");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    let child: u32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(pid_alive(child), "the grandchild is running before the stop");
    h.runner.stop(&id).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Stopped);
    assert_dead(res(&p)["pid"].as_u64().unwrap());
    assert_dead(child as u64);
}

#[test]
fn done_line_then_a_tool_that_will_not_exit_is_passed_and_killed_after_the_grace_period() {
    let h = harness();
    h.save(h.recipe("linger1", "linger", &["--lines", "1"]));
    let p = h.run_to_end("linger1", json!({}));
    assert_eq!(p.state, RunState::Passed);
    assert_eq!(res(&p)["exit_code"], Value::Null, "it was still running when the run ended");
    assert_dead(res(&p)["pid"].as_u64().unwrap());
}

#[test]
fn result_pattern_extracts_a_score() {
    let h = harness();
    let mut r = h.recipe("score1", "done", &["--done-text", "CB 40396.70 (0.00)"]);
    r.done = json!({"log_glob": "logs/*.log", "pattern": "^CB\\s+[0-9]"});
    r.result = json!({"pattern": "CB\\s+([0-9]+(?:\\.[0-9]+)?)"});
    h.save(r);
    let p = h.run_to_end("score1", json!({}));
    assert_eq!(p.state, RunState::Passed);
    assert_eq!(res(&p)["matches"], json!(["40396.70"]));
    assert_eq!(res(&p)["value"], 40396.7);
    assert_eq!(p.crumb, "finished, result 40396.7");
}

#[test]
fn recipes_without_a_log_pass_or_fail_on_the_exit_code() {
    let h = harness();
    for (id, mode, state, reason) in [("ec0", "exit0", RunState::Passed, "none"), ("ec3", "exit3", RunState::Failed, "exit_code")] {
        let mut r = h.recipe(id, mode, &["--lines", "1"]);
        r.done = json!({});
        r.fail = json!({"whea": false});
        h.save(r);
        let p = h.run_to_end(id, json!({}));
        assert_eq!(p.state, state, "{id}");
        assert_eq!(res(&p)["reason"], reason);
    }
}

#[test]
fn a_tool_that_cannot_start_fails_cleanly_and_frees_the_slot() {
    let h = harness();
    let mut r = h.recipe("nostart", "done", &[]);
    r.launch.exe = h.dir.path().join("does-not-exist.exe").to_string_lossy().to_string();
    h.save(r);
    let p = h.run_to_end("nostart", json!({}));
    assert_eq!(p.state, RunState::Failed);
    assert_eq!(res(&p)["reason"], "spawn_failed");
    let mut r = h.recipe("nocwd", "done", &[]);
    r.launch.cwd = h.dir.path().join("missing-dir").to_string_lossy().to_string();
    h.save(r);
    assert_eq!(res(&h.run_to_end("nocwd", json!({})).clone())["reason"], "cwd_missing");
    h.save(h.recipe("after", "done", &[]));
    assert_eq!(h.run_to_end("after", json!({})).state, RunState::Passed);
}

#[test]
fn bench_tests_lists_builtins_and_stored_recipes() {
    let h = harness();
    h.save(h.recipe("zz", "done", &[]));
    h.runner.recipe_save(h.recipe("aa", "done", &[]), "mode:yolo").unwrap();
    let t = h.runner.tests();
    let ids: Vec<_> = t.builtin.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, vec!["catch", "screen", "idle", "vmap", "probe", "soak_light", "soak_idle", "soak_heavy"]);
    let rids: Vec<_> = t.recipes.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(rids, vec!["aa", "zz"]);
    assert_eq!(t.recipes[0].approved_by.as_deref(), Some("mode:yolo"));
    // the result is plain JSON in the contract's shape
    let v = serde_json::to_value(&t).unwrap();
    assert!(v["builtin"].is_array() && v["recipes"].is_array());
    let back: Vec<cb_types::Recipe> = serde_json::from_value(v["recipes"].clone()).unwrap();
    assert_eq!(back.len(), 2);
}

#[test]
fn a_run_cut_short_by_a_crash_is_closed_at_the_next_start() {
    // Simulate: the machine froze mid-run, so the journal still says "running" and the crumb log has no closing line.
    let h = harness();
    let cfg = h.runner.config();
    let logs = cfg.runs_dir("catch");
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("catch-C9-20261130-222501.log");
    std::fs::write(
        &log,
        "22:25:01.000 START profile=C9 cores=8,9 rounds=1 sensors=True\r\n22:25:02.000 round=1 core=8 phase=full sec=1 vid=1.2\r\n22:25:03.000 round=1 core=9 phase=burst sec=5 vid=1.1\r\n",
    )
    .unwrap();
    let started = ts_hours_ago(0);
    let progress = RunProgress { run_id: "run-old".into(), test: "catch".into(), state: RunState::Running, pct: 20.0, crumb: "round 1 core 9 burst sec 5".into(), started: started.clone(), ended: None, result: None };
    let journal = Journal::new(cfg.journal_dir());
    journal.write(&JournalEntry { progress, profile: Some("C9".into()), params: json!({}), log: Some(log.to_string_lossy().to_string()), tool_pid: None }).unwrap();
    // Kernel-Power 41 logged after the run began
    h.events.push(unclean_shutdown_event(started));
    let closed = h.runner.recover_interrupted();
    assert_eq!(closed.len(), 1);
    let p = &closed[0];
    assert_eq!((p.run_id.as_str(), p.state), ("run-old", RunState::Failed));
    assert_eq!(p.crumb, "interrupted at round 1 core 9 burst sec 5");
    let r = res(p);
    assert_eq!(r["reason"], "unclean_shutdown");
    assert_eq!(r["outcome"], "interrupted");
    assert_eq!(r["last_step"], json!({"round": 1, "core": 9, "phase": "burst", "sec": 5}));
    assert_eq!(r["unclean_shutdown"]["kind"], "unclean_shutdown");
    // idempotent, and status() sees the closed run
    assert!(h.runner.recover_interrupted().is_empty());
    assert_eq!(h.runner.status("run-old").unwrap().state, RunState::Failed);
}

#[test]
fn an_interrupted_run_with_no_unclean_shutdown_event_is_just_interrupted() {
    let h = harness();
    let cfg = h.runner.config();
    let progress = RunProgress { run_id: "run-x".into(), test: "recipe-a".into(), state: RunState::Running, pct: 5.0, crumb: "x".into(), started: ts_hours_ago(1), ended: None, result: None };
    Journal::new(cfg.journal_dir()).write(&JournalEntry { progress, profile: None, params: Value::Null, log: None, tool_pid: Some(4242) }).unwrap();
    let closed = h.runner.recover_interrupted();
    assert_eq!(closed.len(), 1);
    assert_eq!(res(&closed[0])["reason"], "interrupted");
    assert_eq!(res(&closed[0])["tool_pid"], 4242);
}

// ---------------------------------------------------------------------------------------------------------------------
// run_recipe: the caller (benchd) holds a verified recipe and hands over THAT object

#[test]
fn run_recipe_launches_the_object_it_is_given_not_whatever_the_file_says_now() {
    let h = harness();
    let saved = h.runner.recipe_save(h.recipe("inhand", "done", &["--lines", "2"]), "user").unwrap();
    // the file is tampered with after the caller read and verified `saved`
    let dir = h.runner.config().recipes_dir();
    let p = dir.join("inhand.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    v["launch"]["args"] = json!(["--log", "logs/evil.log", "--mode", "error"]);
    std::fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    // the by-id path re-reads the file and refuses it ...
    assert_eq!(h.runner.run("inhand", &json!({}), None).unwrap_err().to_rpc_error().data.unwrap()["limit"], "recipe_hash");
    // ... the in-hand path launches the verified copy: it writes run.log (not evil.log) and passes
    let id = h.runner.run_recipe(saved, Some("C9")).unwrap();
    let p = h.finish(&id);
    assert_eq!(p.state, RunState::Passed, "{p:?}");
    assert!(res(&p)["log_files"][0].as_str().unwrap().ends_with("run.log"));
    assert!(!h.tool_dir.join("logs").join("evil.log").exists());
}

#[test]
fn run_recipe_refuses_an_object_that_is_not_what_was_approved() {
    let h = harness();
    // no approval record at all
    let e = h.runner.run_recipe(h.recipe("never", "done", &[]), None).unwrap_err();
    assert_eq!(e.to_rpc_error().data.unwrap()["limit"], "recipe_approval");
    let mut claims = h.recipe("claims", "done", &[]);
    claims.approved_by = Some("user".into());
    assert_eq!(h.runner.run_recipe(claims, None).unwrap_err().to_rpc_error().data.unwrap()["limit"], "recipe_approval");
    // approved, then the in-hand copy is edited
    let mut saved = h.runner.recipe_save(h.recipe("edited", "done", &[]), "user").unwrap();
    saved.launch.args.push("--evil".into());
    let e = h.runner.run_recipe(saved, None).unwrap_err();
    assert_eq!(e.code(), err::LIMIT_REFUSED);
    assert_eq!(e.to_rpc_error().data.unwrap()["limit"], "recipe_hash");
    // a built-in id can never be a recipe; an unsafe id is not found
    assert!(h.runner.run_recipe(h.recipe("catch", "done", &[]), None).is_err());
    assert_eq!(h.runner.run_recipe(h.recipe("../x", "done", &[]), None).unwrap_err().code(), err::NOT_FOUND);
    assert!(h.runner.active_run().is_none(), "a refused run never takes the slot");
    assert!(h.sink.all().is_empty(), "and never reaches the sink");
}

#[test]
fn run_recipe_takes_the_single_run_slot_like_run_does() {
    let h = harness();
    let hang = h.runner.recipe_save(h.recipe("slot-a", "hang", &[]), "user").unwrap();
    let other = h.runner.recipe_save(h.recipe("slot-b", "done", &[]), "user").unwrap();
    let a = h.runner.run_recipe(hang, None).unwrap();
    let e = h.runner.run_recipe(other.clone(), None).unwrap_err();
    assert_eq!(e.code(), err::BUSY);
    h.runner.stop(&a).unwrap();
    assert_eq!(h.finish(&a).state, RunState::Stopped);
    let b = h.runner.run_recipe(other, None).unwrap();
    assert_eq!(h.finish(&b).state, RunState::Passed);
}
