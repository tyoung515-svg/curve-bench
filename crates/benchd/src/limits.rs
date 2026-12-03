//! The v1 hard limits (docs/CONTRACTS.md, "Hard limits benchd enforces"). Everything here is pure and unit tested.
//! The app and the agent can ask for anything; benchd refuses here whatever they send.

use crate::rpc::RpcFail;
use cb_types::Recipe;
use serde_json::Value;
use sha2::{Digest, Sha256};

// ---------- wire / sensor limits ----------

/// Sensor polling floor and default (CONTRACTS: min 250 ms, default 1000 ms).
pub const MIN_SENSOR_INTERVAL_MS: u64 = 250;
pub const DEFAULT_SENSOR_INTERVAL_MS: u64 = 1000;
/// A subscription slower than this is a mistake, not a request.
pub const MAX_SENSOR_INTERVAL_MS: u64 = 60_000;

/// One request line may not exceed this many bytes. Longer lines close the connection.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Concurrent clients per benchd.
pub const MAX_CLIENTS: usize = 16;
/// Requests being handled at once per client.
pub const MAX_INFLIGHT_PER_CLIENT: usize = 16;

// ---------- bench limits ----------

/// Largest recipe `timeout_min` benchd accepts (24 h).
pub const MAX_RECIPE_TIMEOUT_MIN: u32 = 24 * 60;
/// Backstop for built-in tests, which carry no timeout of their own: benchd stops the run after this many minutes.
pub const BUILTIN_RUN_CAP_MIN: u64 = 6 * 60;
/// The same backstop for the overnight soaks (`soak_light`, `soak_idle`, `soak_heavy`): their longest run, 16 hours, plus half an hour.
/// The runner ends a soak at its own clock; this only guarantees that a soak whose runner hangs is stopped.
pub const SOAK_RUN_CAP_MIN: u64 = 16 * 60 + 30;

/// The ids of the overnight soaks.
pub const SOAK_TESTS: [&str; 3] = ["soak_light", "soak_idle", "soak_heavy"];

/// Backstop (seconds) for a built-in test: 6 hours, 16.5 hours for an overnight soak.
pub fn builtin_cap_secs(test: &str) -> u64 {
    if SOAK_TESTS.contains(&test) {
        SOAK_RUN_CAP_MIN * 60
    } else {
        BUILTIN_RUN_CAP_MIN * 60
    }
}
/// After a run's deadline benchd waits this long for the runner to stop on its own before it calls stop.
pub const RUN_DEADLINE_GRACE_SECS: u64 = 60;
/// Who may approve a recipe (CONTRACTS `bench.recipe_save`).
pub const APPROVERS: [&str; 2] = ["user", "mode:yolo"];

// ---------- bridge allowlist ----------

/// The only commands benchd will ever put on the bridge's stdin. READ commands plus `hello`/`quit`.
/// The same list is enforced inside cb-bridge, which answers anything else with `refused`.
pub const BRIDGE_ALLOWLIST: [&str; 8] = ["hello", "probe", "sensors", "co_read", "pbo_read", "shaper_read", "status", "quit"];

pub fn bridge_cmd_allowed(cmd: &str) -> bool {
    BRIDGE_ALLOWLIST.contains(&cmd)
}

// ---------- method classes ----------

/// Methods v1 serves. Anything else is classified by `classify_method`.
pub const SERVED_METHODS: [&str; 21] = [
    "system.info",
    "sensors.snapshot",
    "sensors.subscribe",
    "sensors.stats",
    "sensors.reset_stats",
    "tune.live",
    "tune.bios",
    "events.list",
    "events.subscribe",
    "bench.tests",
    "bench.run",
    "bench.stop",
    "bench.recipe_save",
    "ledger.query",
    "ledger.append",
    "status.get",
    "status.subscribe",
    "gpu.memory",
    "gpu.info",
    "llm.bench.start",
    "llm.bench.status",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodClass {
    /// A v1 method; the dispatcher routes it.
    Served,
    /// Reserved for a later version (tune writes, fans): error -32001.
    NotInV1,
    /// Raw hardware access that v1 never offers (SMU, SMN, MSR, NVRAM write, PawnIO, the bridge itself): error -32003.
    RawHardware(&'static str),
    /// Not a method at all: -32601.
    Unknown,
}

pub fn classify_method(method: &str) -> MethodClass {
    if SERVED_METHODS.contains(&method) {
        return MethodClass::Served;
    }
    // Every tune.* name other than the two reads is a write (set_co, set_pbo, set_shaper, apply, reset, ...).
    if method.starts_with("tune.") || method.starts_with("fans.") {
        return MethodClass::NotInV1;
    }
    if method.starts_with("nvram.") {
        return MethodClass::RawHardware("no_nvram_writes");
    }
    for p in ["smu.", "smn.", "msr.", "pawnio.", "bridge.", "hw.", "pm."] {
        if method.starts_with(p) {
            return MethodClass::RawHardware("no_raw_hardware_access");
        }
    }
    MethodClass::Unknown
}

// ---------- sensors ----------

/// Validate a requested subscription interval. Below the floor is refused (not silently clamped), so the UI knows.
pub fn check_sensor_interval(ms: u64) -> Result<u64, RpcFail> {
    if ms < MIN_SENSOR_INTERVAL_MS {
        return Err(RpcFail::limit(
            "sensors.min_interval_ms",
            format!("interval_ms must be at least {MIN_SENSOR_INTERVAL_MS} (got {ms})"),
        ));
    }
    if ms > MAX_SENSOR_INTERVAL_MS {
        return Err(RpcFail::invalid_params(format!("interval_ms must be at most {MAX_SENSOR_INTERVAL_MS} (got {ms})")));
    }
    Ok(ms)
}

// ---------- recipes ----------

/// Recipe ids become file names in the recipe store: keep them boring.
pub fn valid_recipe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !id.starts_with('.')
        && !id.contains("..")
}

/// `approved_by` must be one of the contract's approvers.
pub fn check_approver(approved_by: Option<&str>) -> Result<&str, RpcFail> {
    match approved_by {
        Some(a) if APPROVERS.contains(&a) => Ok(a),
        Some(a) => Err(RpcFail::limit("recipe.approval", format!("approved_by must be \"user\" or \"mode:yolo\" (got {a:?})"))),
        None => Err(RpcFail::limit("recipe.approval", "a recipe is saved only with approved_by set")),
    }
}

/// Structural checks a recipe must pass before benchd will store or run it.
pub fn validate_recipe(r: &Recipe) -> Result<(), RpcFail> {
    if !valid_recipe_id(&r.id) {
        return Err(RpcFail::invalid_params("recipe id must be 1-64 chars of [A-Za-z0-9._-] and not start with a dot"));
    }
    if r.launch.exe.trim().is_empty() {
        return Err(RpcFail::invalid_params("recipe launch.exe is empty"));
    }
    if r.timeout_min == 0 {
        return Err(RpcFail::limit("recipe.timeout", "a recipe needs timeout_min >= 1: every external run stops itself at a timeout"));
    }
    if r.timeout_min > MAX_RECIPE_TIMEOUT_MIN {
        return Err(RpcFail::limit(
            "recipe.timeout",
            format!("timeout_min {} is above the {} minute ceiling", r.timeout_min, MAX_RECIPE_TIMEOUT_MIN),
        ));
    }
    Ok(())
}

fn canon(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap());
                out.push(':');
                canon(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canon(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap()),
    }
}

/// SHA-256 (hex) of the recipe's canonical JSON: keys sorted at every level, compact, and the approval stamp
/// (`approved_by`, `approved_at`) left out, so approving does not change the hash but any change to what runs does.
/// benchd keeps this hash itself and re-checks it at launch, independent of whoever stores the recipe file.
pub fn recipe_hash(r: &Recipe) -> String {
    let mut v = serde_json::to_value(r).expect("recipe serializes");
    if let Some(o) = v.as_object_mut() {
        o.remove("approved_by");
        o.remove("approved_at");
    }
    let mut s = String::new();
    canon(&v, &mut s);
    hex::encode(Sha256::digest(s.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::{err, Launch};
    use std::collections::BTreeMap;

    fn recipe() -> Recipe {
        serde_json::from_str(include_str!("../../../fixtures/json/recipe_corecycler.json")).unwrap()
    }

    #[test]
    fn allowlist_is_exactly_the_contract_set() {
        for c in ["hello", "probe", "sensors", "co_read", "pbo_read", "shaper_read", "status", "quit"] {
            assert!(bridge_cmd_allowed(c), "{c}");
        }
        for c in ["set_co", "write", "smu_send", "co_write", "pbo_write", "shaper_write", "raw_smn", "exec", "", "HELLO", "sensors ", "quit\n", "status.set", "hwinfo_restart", "restart_hwinfo"] {
            assert!(!bridge_cmd_allowed(c), "{c:?} must be refused");
        }
        assert_eq!(BRIDGE_ALLOWLIST.len(), 8);
    }

    #[test]
    fn tune_writes_and_fans_are_not_in_v1() {
        for m in ["tune.set_co", "tune.set_pbo", "tune.set_shaper", "tune.set_anything", "tune.apply", "fans.set", "fans.list", "fans.curve.save"] {
            assert_eq!(classify_method(m), MethodClass::NotInV1, "{m}");
        }
    }

    #[test]
    fn served_methods_are_served() {
        for m in [
            "system.info", "sensors.snapshot", "sensors.subscribe", "sensors.stats", "sensors.reset_stats", "tune.live", "tune.bios",
            "events.list", "events.subscribe", "bench.tests", "bench.run", "bench.stop", "bench.recipe_save", "ledger.query", "ledger.append",
            "status.get", "status.subscribe", "gpu.memory", "gpu.info", "llm.bench.start", "llm.bench.status",
        ] {
            assert_eq!(classify_method(m), MethodClass::Served, "{m}");
        }
    }

    #[test]
    fn raw_hardware_is_refused_by_name() {
        assert_eq!(classify_method("nvram.write"), MethodClass::RawHardware("no_nvram_writes"));
        assert_eq!(classify_method("nvram.read"), MethodClass::RawHardware("no_nvram_writes"));
        for m in ["smu.send", "smn.write", "msr.write", "pawnio.load", "bridge.cmd", "hw.poke", "pm.read"] {
            assert_eq!(classify_method(m), MethodClass::RawHardware("no_raw_hardware_access"), "{m}");
        }
        assert_eq!(classify_method("what.ever"), MethodClass::Unknown);
        // there is no way to act on HWiNFO or any other program from here: the status methods only read
        for m in ["hwinfo.restart", "status.set", "status.fix"] {
            assert_eq!(classify_method(m), MethodClass::Unknown, "{m}");
        }
        assert_eq!(classify_method(""), MethodClass::Unknown);
    }

    #[test]
    fn sensor_interval_limits() {
        assert_eq!(check_sensor_interval(250).unwrap(), 250);
        assert_eq!(check_sensor_interval(1000).unwrap(), 1000);
        let e = check_sensor_interval(249).unwrap_err();
        assert_eq!(e.code, err::LIMIT_REFUSED);
        assert_eq!(e.data["limit"], "sensors.min_interval_ms");
        assert!(check_sensor_interval(0).is_err());
        assert_eq!(check_sensor_interval(MAX_SENSOR_INTERVAL_MS + 1).unwrap_err().code, crate::rpc::INVALID_PARAMS);
    }

    #[test]
    fn a_soak_gets_a_longer_backstop_than_the_other_builtin_tests() {
        for t in ["catch", "screen", "idle", "vmap", "probe"] {
            assert_eq!(builtin_cap_secs(t), 6 * 3600, "{t}");
        }
        for t in SOAK_TESTS {
            assert_eq!(builtin_cap_secs(t), (16 * 60 + 30) * 60, "{t}");
        }
        // the longest soak the runner accepts (16 h) fits under the backstop, and the two lists of soak ids are the same list
        assert!(builtin_cap_secs("soak_light") > 16 * 3600);
        assert_eq!(SOAK_TESTS, cb_bench::soak::SOAK_IDS);
        assert_eq!(SOAK_RUN_CAP_MIN, (cb_bench::soak::MAX_HOURS as u64) * 60 + 30);
    }

    #[test]
    fn approver_rules() {
        assert_eq!(check_approver(Some("user")).unwrap(), "user");
        assert_eq!(check_approver(Some("mode:yolo")).unwrap(), "mode:yolo");
        for bad in [Some("agent"), Some(""), Some("mode:auto"), None] {
            let e = check_approver(bad).unwrap_err();
            assert_eq!(e.code, err::LIMIT_REFUSED);
            assert_eq!(e.data["limit"], "recipe.approval");
        }
    }

    #[test]
    fn recipe_id_rules() {
        assert!(valid_recipe_id("corecycler-screen-1iter"));
        assert!(valid_recipe_id("r23_multi.v2"));
        for bad in ["", ".hidden", "a/b", "a\\b", "..", "a..b", "a b", "C:evil", &"x".repeat(65)] {
            assert!(!valid_recipe_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn recipe_timeout_rules() {
        let mut r = recipe();
        assert!(validate_recipe(&r).is_ok());
        r.timeout_min = 0;
        assert_eq!(validate_recipe(&r).unwrap_err().data["limit"], "recipe.timeout");
        r.timeout_min = MAX_RECIPE_TIMEOUT_MIN + 1;
        assert_eq!(validate_recipe(&r).unwrap_err().data["limit"], "recipe.timeout");
        r.timeout_min = MAX_RECIPE_TIMEOUT_MIN;
        assert!(validate_recipe(&r).is_ok());
        r.launch = Launch { exe: " ".into(), args: vec![], cwd: String::new(), env: BTreeMap::new() };
        assert!(validate_recipe(&r).is_err());
    }

    #[test]
    fn hash_ignores_approval_stamp_and_key_order() {
        let a = recipe();
        let mut b = recipe();
        b.approved_by = Some("mode:yolo".into());
        b.approved_at = Some("2030-01-01T00:00:00+00:00".into());
        assert_eq!(recipe_hash(&a), recipe_hash(&b));
        // key order inside the free-form objects does not matter
        let mut c = recipe();
        c.done = serde_json::from_str(r#"{"pattern":"CoreCycler finished!","log_glob":"logs/CoreCycler_*.log"}"#).unwrap();
        assert_eq!(recipe_hash(&a), recipe_hash(&c));
        assert_eq!(recipe_hash(&a).len(), 64);
    }

    #[test]
    fn hash_changes_when_anything_that_runs_changes() {
        let base = recipe_hash(&recipe());
        let mut r = recipe();
        r.launch.exe = "evil.exe".into();
        assert_ne!(recipe_hash(&r), base);
        let mut r = recipe();
        r.launch.args.push("-Extra".into());
        assert_ne!(recipe_hash(&r), base);
        let mut r = recipe();
        r.launch.env.insert("X".into(), "1".into());
        assert_ne!(recipe_hash(&r), base);
        let mut r = recipe();
        r.timeout_min += 1;
        assert_ne!(recipe_hash(&r), base);
        let mut r = recipe();
        r.fail = serde_json::json!({"patterns": [], "whea": false, "unclean_shutdown": false});
        assert_ne!(recipe_hash(&r), base);
        let mut r = recipe();
        r.launch.cwd = "C:/elsewhere".into();
        assert_ne!(recipe_hash(&r), base);
    }
}
