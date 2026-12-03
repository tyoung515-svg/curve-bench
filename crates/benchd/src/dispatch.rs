//! The method table. One function per CONTRACTS method; everything not in the table is classified by `limits::classify_method`.

use crate::backends::*;
use crate::daemon::{blocking, Daemon, Session};
use crate::limits::{self, MethodClass};
use crate::rpc::{parse_params, RpcFail, RpcResult};
use crate::util;
use cb_types::{LedgerRow, LiveTune, Pbo, Recipe, ShaperCell, ShaperGrid};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Route one request. `params` is the raw JSON-RPC params value.
pub async fn dispatch(d: &Arc<Daemon>, s: &Arc<Session>, method: &str, params: Value) -> RpcResult {
    match limits::classify_method(method) {
        MethodClass::Served => {}
        MethodClass::NotInV1 => return Err(RpcFail::not_in_v1(method)),
        MethodClass::RawHardware(limit) => {
            return Err(RpcFail::limit(limit, format!("{method}: v1 offers no raw hardware access; benchd never forwards SMU, SMN, MSR or NVRAM writes")));
        }
        MethodClass::Unknown => return Err(RpcFail::method_not_found(method)),
    }
    match method {
        "system.info" => to_json(&d.system_info().await),
        "sensors.snapshot" => {
            let snap = d.sensors.snapshot(Duration::from_millis(400)).await.map_err(RpcFail::from)?;
            to_json(&snap)
        }
        "sensors.subscribe" => sensors_subscribe(d, s, &params),
        "sensors.stats" => to_json(&d.sensors.stats.result()),
        "sensors.reset_stats" => {
            let since = d.sensors.stats.reset();
            if d.cfg.persist {
                if let Err(e) = d.sensors.stats.persist(&d.cfg.data_dir.stats(), true) {
                    crate::log_warn!("could not write stats.json after reset: {e}");
                }
            }
            Ok(json!({ "since": since }))
        }
        "tune.live" => tune_live(d).await,
        "tune.bios" => {
            // The settings variable does not say how many cores the CPU has; system.info does (0 = unknown, then `co` stays null).
            let cores = Some(d.system_info().await.cpu.cores).filter(|c| *c > 0);
            let bios = d.backends.bios.clone();
            let t = blocking(move || bios.read_with_cores(cores)).await?.map_err(RpcFail::from)?;
            to_json(&t)
        }
        "events.list" => events_list(d, &params).await,
        "events.subscribe" => {
            s.subscribe_events();
            Ok(json!({ "ok": true }))
        }
        "bench.tests" => {
            let b = d.backends.bench.clone();
            let t = blocking(move || b.tests()).await?.map_err(RpcFail::from)?;
            Ok(json!({ "builtin": t.builtin, "recipes": t.recipes }))
        }
        "bench.run" => bench_run(d, &params).await,
        "bench.stop" => bench_stop(d, &params).await,
        "bench.recipe_save" => recipe_save(d, &params).await,
        "ledger.query" => ledger_query(d, &params).await,
        "ledger.append" => ledger_append(d, &params).await,
        "status.get" => status_get(d, &params).await,
        "gpu.memory" => gpu_memory(d).await,
        "gpu.info" => gpu_info().await,
        "llm.bench.start" => llm_bench_start(&params),
        "llm.bench.status" => Ok(crate::llmbench::job_status(&crate::llmbench::default_models_dir())),
        "status.subscribe" => {
            s.subscribe_status();
            Ok(json!({ "ok": true }))
        }
        // classify_method says Served only for names handled above.
        other => Err(RpcFail::internal(format!("method {other} is served but has no handler"))),
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> RpcResult {
    serde_json::to_value(v).map_err(|e| RpcFail::internal(format!("cannot serialize result: {e}")))
}

// ---------- status ----------

#[derive(Deserialize, Default)]
struct StatusParams {
    #[serde(default)]
    refresh: bool,
}

/// The connection lamps. `refresh: true` checks everything now (the app's "check again"); otherwise the last check answers, and the
/// very first call (before the background check has run) does one.
async fn status_get(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let p: StatusParams = parse_params(params)?;
    let components = if p.refresh || d.status.is_empty() { d.refresh_status().await } else { d.status.get() };
    to_json(&cb_types::StatusResult { components })
}

// ---------- gpu.memory ----------

/// Per-adapter and per-process GPU memory from the Windows counters, matched to the `gpu.<i>` sensors by the latest snapshot. Read only; the
/// counters are read at most every 5 s however many clients ask, and only when one asks.
async fn gpu_memory(d: &Arc<Daemon>) -> RpcResult {
    let sample = d.gpu_mem.sample().await.unwrap_or_default();
    // the snapshot only names the GPUs; a bridge that is down just leaves every adapter unmatched
    let gpus = match d.sensors.snapshot(Duration::from_secs(5)).await {
        Ok(snap) => crate::gpumem::gpus_from_snapshot(&snap),
        Err(_) => Vec::new(),
    };
    to_json(&crate::gpumem::assemble(&sample, &gpus, crate::util::now_ts()))
}

// ---------- sensors ----------

#[derive(Deserialize, Default)]
struct SubscribeParams {
    #[serde(default)]
    interval_ms: Option<u64>,
}

fn sensors_subscribe(d: &Arc<Daemon>, s: &Arc<Session>, params: &Value) -> RpcResult {
    let p: SubscribeParams = parse_params(params)?;
    let ms = limits::check_sensor_interval(p.interval_ms.unwrap_or(limits::DEFAULT_SENSOR_INTERVAL_MS))?;
    s.subscribe_sensors(Duration::from_millis(ms));
    d.hub.interval_changed.notify_one();
    Ok(json!({ "ok": true }))
}

// ---------- tune.live ----------

fn smu_label(info_smu: &Option<String>) -> String {
    info_smu.clone().unwrap_or_else(|| "unknown version".into())
}

fn command_reason(e: &BridgeError) -> String {
    match e {
        BridgeError::Command { error, status: Some(s) } => format!("Unsupported: {error} ({s})"),
        BridgeError::Command { error, status: None } => format!("Unavailable: {error}"),
        other => format!("Unavailable: {other}"),
    }
}

/// `true` when this error means the whole bridge is gone (the call must fail with -32005) rather than one field being unreadable.
fn is_bridge_gone(e: &BridgeError) -> bool {
    matches!(e, BridgeError::Down | BridgeError::Timeout | BridgeError::Protocol(_))
}

/// The all-zero Shaper table is what ZenStates-Core's public call returns when the SMU answered UNKNOWN_CMD. Never a real value.
fn looks_like_unsupported_zeros(g: &ShaperGrid) -> bool {
    g.iter().flatten().all(|c| c.value.unwrap_or(0) == 0)
}

/// Sanity bound for a per-core CO value. Wider than anything the SMU encodes; it only catches garbage, it is not a tuning limit.
const CO_SANITY: i32 = 100;

async fn tune_live(d: &Arc<Daemon>) -> RpcResult {
    // `Down` can also mean "being restarted right now". A call goes through the supervisor's queue, so it waits out a restart
    // and only fails when the bridge really is gone.
    if d.backends.bridge.status() == BridgeStatus::Down {
        d.backends.bridge.call(BridgeCmd::Hello, json!({})).await.map_err(RpcFail::from)?;
    }
    let info = d.system_info().await;
    let smu = smu_label(&info.smu_version);
    let probe = d.last_probe.lock().unwrap().clone();
    let bridge = &d.backends.bridge;
    let mut t = LiveTune { read_at: util::now_ts(), co: None, co_reason: None, pbo: None, pbo_reason: None, shaper: None, shaper_reason: None };

    // Per-core CO
    if info.caps.co_read {
        match bridge.call(BridgeCmd::CoRead, json!({})).await {
            Ok(v) => match serde_json::from_value::<Vec<i32>>(v.get("co").cloned().unwrap_or(Value::Null)) {
                Ok(co) if info.cpu.cores > 0 && co.len() != info.cpu.cores as usize => {
                    t.co_reason = Some(format!("Refused: bridge returned {} CO values for {} cores", co.len(), info.cpu.cores));
                }
                Ok(co) if co.iter().any(|v| v.abs() > CO_SANITY) => {
                    t.co_reason = Some("Refused: bridge returned an out-of-range CO value".into());
                }
                Ok(co) => t.co = Some(co),
                Err(_) => t.co_reason = Some("Refused: bridge answer for co_read has no co array".into()),
            },
            Err(e) if is_bridge_gone(&e) => return Err(e.into()),
            Err(e) => t.co_reason = Some(command_reason(&e)),
        }
    } else {
        t.co_reason = Some(format!("Unsupported: the SMU did not report per-core CO read as OK on SMU {smu}"));
    }

    // PBO limits
    if info.caps.pbo_read {
        match bridge.call(BridgeCmd::PboRead, json!({})).await {
            Ok(v) => match serde_json::from_value::<Pbo>(v) {
                Ok(p) => t.pbo = Some(p),
                Err(_) => t.pbo_reason = Some("Refused: bridge answer for pbo_read does not match the Pbo shape".into()),
            },
            Err(e) if is_bridge_gone(&e) => return Err(e.into()),
            Err(e) => t.pbo_reason = Some(command_reason(&e)),
        }
    } else {
        t.pbo_reason = Some(format!("Unsupported: the SMU did not report PBO limits read as OK on SMU {smu}"));
    }

    // Curve Shaper: only when the probe said OK, and a zero table is never shown.
    if info.caps.shaper_read {
        match bridge.call(BridgeCmd::ShaperRead, json!({})).await {
            Ok(v) => {
                let grid_v = v.get("shaper").cloned().unwrap_or(v);
                match serde_json::from_value::<ShaperGrid>(grid_v) {
                    Ok(g) if looks_like_unsupported_zeros(&g) => {
                        t.shaper_reason = Some("Refused: the bridge returned an all-zero Shaper table, which is what an unsupported read looks like".into());
                    }
                    Ok(g) if g.iter().flatten().any(|c: &ShaperCell| c.state == cb_types::CellState::Enabled && c.value.is_none()) => {
                        t.shaper_reason = Some("Refused: an enabled Shaper cell has no value".into());
                    }
                    Ok(g) => t.shaper = Some(g),
                    Err(_) => t.shaper_reason = Some("Refused: bridge answer for shaper_read is not a 5x3 grid".into()),
                }
            }
            Err(e) if is_bridge_gone(&e) => return Err(e.into()),
            Err(e) => t.shaper_reason = Some(command_reason(&e)),
        }
    } else {
        let why = probe
            .as_ref()
            .and_then(crate::sysinfo::shaper_status)
            .map(|st| format!("Unsupported: SMU GetAllCurveShaperMargins answered {st} on SMU {smu}"))
            .unwrap_or_else(|| format!("Unsupported: the SMU did not report Curve Shaper read as OK on SMU {smu}"));
        t.shaper_reason = Some(why);
    }
    to_json(&t)
}

// ---------- events ----------

async fn events_list(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let q: EventQuery = parse_params(params)?;
    if let Some(since) = &q.since {
        if chrono::DateTime::parse_from_rfc3339(since).is_err() {
            return Err(RpcFail::invalid_params("since must be an RFC 3339 timestamp"));
        }
    }
    let src = d.backends.events.clone();
    let q2 = q.clone();
    let mut events = blocking(move || src.list(&q2)).await?.map_err(RpcFail::from)?;
    // Events benchd raised itself belong to this boot only.
    for e in d.local_events_since(q.since.as_deref(), q.boot != Some(BootSel::Previous)) {
        if !events.iter().any(|x| x.id == e.id) {
            events.push(e);
        }
    }
    events.sort_by(|a, b| {
        match (chrono::DateTime::parse_from_rfc3339(&a.ts), chrono::DateTime::parse_from_rfc3339(&b.ts)) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => a.ts.cmp(&b.ts),
        }
    });
    Ok(json!({ "events": events }))
}

// ---------- bench ----------

#[derive(Deserialize)]
struct RunParams {
    test: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    profile: Option<String>,
}

/// How long `bench.run` waits for the `tune.live` snapshot it writes into the run row.
const LIVE_TUNE_AT_RUN_SECS: u64 = 4;

async fn bench_run(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let p: RunParams = parse_params(params)?;
    let runner = d.backends.bench.clone();
    let tests = {
        let r = runner.clone();
        blocking(move || r.tests()).await?.map_err(RpcFail::from)?
    };
    let is_builtin = tests.builtin.iter().any(|t| t.id == p.test);

    // External recipes: approved, structurally valid, and unchanged since approval. The recipe benchd verified is the one it hands over.
    let (recipe, max_secs) = if is_builtin && p.test == "soak_heavy" {
        // The heavy soak launches an external recipe over and over: the same approval and hash check as any recipe launch, made here
        // on the recipe it names, and the verified recipe is what the runner is handed.
        let id = p.params.get("recipe").and_then(|v| v.as_str()).map(str::to_string).ok_or_else(|| RpcFail::invalid_params("soak_heavy needs params.recipe: the id of an approved recipe"))?;
        let r = runner.clone();
        let rid = id.clone();
        let rec = blocking(move || r.recipe(&rid)).await?.map_err(RpcFail::from)?.ok_or_else(|| RpcFail::not_found(format!("no recipe named {id}")))?;
        limits::validate_recipe(&rec)?;
        d.approvals.check_for_launch(&rec)?;
        (Some(rec), limits::builtin_cap_secs(&p.test))
    } else if is_builtin {
        (None, limits::builtin_cap_secs(&p.test))
    } else {
        let id = p.test.clone();
        let r = runner.clone();
        let rec = blocking(move || r.recipe(&id)).await?.map_err(RpcFail::from)?.ok_or_else(|| RpcFail::not_found(format!("no test or recipe named {}", p.test)))?;
        limits::validate_recipe(&rec)?;
        d.approvals.check_for_launch(&rec)?;
        let secs = rec.timeout_min as u64 * 60;
        (Some(rec), secs)
    };

    // The core probe picks each core's own CCD temperature, so the runner needs the CCD count. It is told when `system.info` is built (the
    // app asks at start); make sure that has happened, but never hold the start up long for it.
    if p.test == "probe" {
        let _ = tokio::time::timeout(Duration::from_secs(3), d.system_info()).await;
    }

    // One run at a time. Reserved before the runner is asked, so two requests cannot both start.
    let reservation = d.gate.reserve(&p.test, p.profile.clone(), Duration::from_secs(max_secs))?;
    if let Some(rec) = &recipe {
        d.gate.note_recipe(&reservation, &rec.id);
    }
    // What the chip runs right now (CO above all: Ryzen Master's Apply resends its own per-core CO, so the profile tag alone can be
    // wrong). Read before the load starts; a read that fails or takes too long is recorded as such, never invented.
    let live = match tokio::time::timeout(Duration::from_secs(LIVE_TUNE_AT_RUN_SECS), tune_live(d)).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => json!({ "read_at": util::now_ts(), "co": null, "co_reason": format!("tune.live failed at run start: {}", e.message) }),
        Err(_) => json!({ "read_at": util::now_ts(), "co": null, "co_reason": format!("tune.live took longer than {LIVE_TUNE_AT_RUN_SECS} s at run start") }),
    };
    d.gate.note_live(&reservation, live);
    let req = StartRequest { test: p.test.clone(), params: if p.params.is_null() { json!({}) } else { p.params.clone() }, profile: p.profile.clone(), recipe };
    let started = {
        let r = runner.clone();
        blocking(move || r.start(&req)).await
    };
    match started {
        Ok(Ok(run_id)) => {
            d.gate.bind(&reservation, &run_id);
            log_info!("bench.run {} started as {run_id} (profile {:?})", p.test, p.profile);
            Ok(json!({ "run_id": run_id }))
        }
        Ok(Err(e)) => {
            d.gate.cancel(&reservation);
            Err(e.into())
        }
        Err(e) => {
            d.gate.cancel(&reservation);
            Err(e)
        }
    }
}

#[derive(Deserialize)]
struct StopParams {
    run_id: String,
}

async fn bench_stop(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let p: StopParams = parse_params(params)?;
    if !d.gate.is_active(&p.run_id) {
        return Err(RpcFail::not_found(format!("no active run {}", p.run_id)));
    }
    let r = d.backends.bench.clone();
    let id = p.run_id.clone();
    blocking(move || r.stop(&id)).await?.map_err(RpcFail::from)?;
    Ok(json!({ "ok": true }))
}

#[derive(Deserialize)]
struct RecipeSaveParams {
    recipe: Recipe,
    #[serde(default)]
    approved_by: Option<String>,
}

async fn recipe_save(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let p: RecipeSaveParams = parse_params(params)?;
    let by = limits::check_approver(p.approved_by.as_deref())?.to_string();
    let mut recipe = p.recipe;
    limits::validate_recipe(&recipe)?;
    // Editing a recipe while it runs would let the stored file drift from what is executing.
    if d.gate.active().is_some_and(|a| a.test == recipe.id || a.recipe.as_deref() == Some(recipe.id.as_str())) {
        return Err(RpcFail::busy(d.gate.active().and_then(|a| a.run_id).as_deref().unwrap_or("")));
    }
    recipe.approved_by = Some(by.clone());
    recipe.approved_at = Some(util::now_ts());
    // Store first, record the approval second: if the second step fails the recipe exists but cannot run (the safe direction).
    let r = d.backends.bench.clone();
    let to_store = recipe.clone();
    blocking(move || r.save_recipe(&to_store)).await?.map_err(RpcFail::from)?;
    d.approvals.approve(&recipe, &by).map_err(|e| RpcFail::internal(format!("could not record the approval: {e}")))?;
    log_info!("recipe {} approved by {by}", recipe.id);
    Ok(json!({ "ok": true }))
}

// ---------- ledger ----------

const LEDGER_KINDS: [&str; 3] = ["run", "event", "profile"];
const LEDGER_MAX_ROWS: usize = 10_000;
const LEDGER_DEFAULT_ROWS: usize = 1_000;

async fn ledger_query(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let mut q: LedgerQuery = parse_params(params)?;
    if let Some(k) = &q.kind {
        if !LEDGER_KINDS.contains(&k.as_str()) {
            return Err(RpcFail::invalid_params("kind must be run, event or profile"));
        }
    }
    q.limit = Some(q.limit.unwrap_or(LEDGER_DEFAULT_ROWS).min(LEDGER_MAX_ROWS));
    let l = d.backends.ledger.clone();
    let rows = blocking(move || l.query(&q)).await?.map_err(RpcFail::from)?;
    Ok(json!({ "rows": rows }))
}

#[derive(Deserialize)]
struct AppendParams {
    row: LedgerRow,
}

async fn ledger_append(d: &Arc<Daemon>, params: &Value) -> RpcResult {
    let mut row = parse_params::<AppendParams>(params)?.row;
    if !LEDGER_KINDS.contains(&row.kind.as_str()) {
        return Err(RpcFail::invalid_params("row.kind must be run, event or profile"));
    }
    if chrono::DateTime::parse_from_rfc3339(&row.ts).is_err() {
        return Err(RpcFail::invalid_params("row.ts must be an RFC 3339 timestamp"));
    }
    if row.id.trim().is_empty() {
        row.id = util::new_id(&row.kind);
    }
    let l = d.backends.ledger.clone();
    let id = blocking(move || l.append(row)).await?.map_err(RpcFail::from)?;
    Ok(json!({ "id": id }))
}

/// `gpu.info` (plan G1): NVIDIA power limits, pstate, throttle reasons, bus width and the peak-bandwidth estimate, read only.
/// Linux reads NVML in-process; elsewhere the method answers an empty list (the Windows bridge has no such command yet).
async fn gpu_info() -> RpcResult {
    #[cfg(any(target_os = "linux", windows))]
    {
        let gpus = blocking(|| {
            let g = crate::gpu_nvml::NvGpu::new();
            (0..g.count()).map(|i| g.info(i)).collect::<Vec<_>>()
        })
        .await?;
        Ok(json!({ "gpus": gpus }))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Ok(json!({ "gpus": [] }))
    }
}

/// `llm.bench.start {mode?, url?, runs?, download?}` (docs/LLM-BENCH.md): starts the LLM bench in the background and returns at
/// once; `llm.bench.status` reports progress and results. Read-only towards any model server; one bench at a time.
fn llm_bench_start(params: &Value) -> RpcResult {
    let s = |k: &str| params.get(k).and_then(Value::as_str).map(str::to_string);
    let mut o = crate::llmbench::RunOpts { mode: s("mode"), url: s("url").filter(|u| !u.trim().is_empty()), download: params.get("download").and_then(Value::as_bool).unwrap_or(false), ..Default::default() };
    if let Some(r) = params.get("runs").and_then(Value::as_u64) {
        o.params.runs = (r as usize).clamp(1, 20);
    }
    if let Some(u) = &o.url {
        if !u.starts_with("http://127.0.0.1") && !u.starts_with("http://localhost") {
            return Err(RpcFail::invalid_params("llm.bench.start: url must be a local http://127.0.0.1 or http://localhost server"));
        }
    }
    crate::llmbench::start_job(o).map_err(RpcFail::invalid_params)?;
    Ok(json!({ "ok": true }))
}
