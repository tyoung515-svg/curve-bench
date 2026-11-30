//! JSON-RPC 2.0 envelope helpers. Every response carries `"v": 1` (in `result`, or in `error.data`).

use cb_types::{err, RpcError, RpcResponse, PROTOCOL_VERSION};
use serde_json::{json, Map, Value};

pub const JSONRPC: &str = "2.0";

// Standard JSON-RPC codes (the contract adds -32001..-32006).
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// A failed call: becomes `error` in the response.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcFail {
    pub code: i64,
    pub message: String,
    /// Extra fields merged into `error.data` next to `v`.
    pub data: Map<String, Value>,
}

impl RpcFail {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcFail { code, message: message.into(), data: Map::new() }
    }
    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.data.insert(key.to_string(), value);
        self
    }
    pub fn method_not_found(method: &str) -> Self {
        Self::new(METHOD_NOT_FOUND, format!("method not found: {method}"))
    }
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, msg)
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, msg)
    }
    pub fn not_in_v1(method: &str) -> Self {
        Self::new(err::NOT_IN_V1, format!("{method} is reserved for a later version; v1 is read-only")).with("method", json!(method))
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self::new(err::UNSUPPORTED, msg)
    }
    /// A hard limit refused the request. `limit` names it (machine readable, stable).
    pub fn limit(limit: &str, msg: impl Into<String>) -> Self {
        Self::new(err::LIMIT_REFUSED, msg).with("limit", json!(limit))
    }
    pub fn busy(active_run: &str) -> Self {
        Self::new(err::BUSY, "a test is already running").with("run_id", json!(active_run))
    }
    pub fn bridge_down() -> Self {
        Self::new(err::BRIDGE_DOWN, "cb-bridge is not running or not answering")
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(err::NOT_FOUND, msg)
    }
}

pub type RpcResult = Result<Value, RpcFail>;

/// Put `"v": 1` into a result object. Results are always objects in v1.
pub fn stamp_result(mut result: Value) -> Value {
    match result.as_object_mut() {
        Some(o) => {
            o.insert("v".into(), json!(PROTOCOL_VERSION));
            result
        }
        None => json!({ "value": result, "v": PROTOCOL_VERSION }),
    }
}

pub fn response(id: Value, res: RpcResult) -> RpcResponse {
    match res {
        Ok(r) => RpcResponse { jsonrpc: JSONRPC.into(), id, result: Some(stamp_result(r)), error: None },
        Err(f) => {
            let mut data = f.data;
            data.insert("v".into(), json!(PROTOCOL_VERSION));
            RpcResponse {
                jsonrpc: JSONRPC.into(),
                id,
                result: None,
                error: Some(RpcError { code: f.code, message: f.message, data: Some(Value::Object(data)) }),
            }
        }
    }
}

/// One line (no trailing newline) for a response.
pub fn to_line(r: &RpcResponse) -> String {
    serde_json::to_string(r).expect("RpcResponse always serializes")
}

/// A server to client notification line (no `id`).
pub fn notification_line(method: &str, params: &impl serde::Serialize) -> String {
    serde_json::to_string(&json!({ "jsonrpc": JSONRPC, "method": method, "params": params })).expect("notification serializes")
}

/// Deserialize `params` into `T`; absent params count as an empty object.
pub fn parse_params<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, RpcFail> {
    let v = if params.is_null() { json!({}) } else { params.clone() };
    serde_json::from_value(v).map_err(|e| RpcFail::invalid_params(format!("bad params: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_gets_v() {
        let r = response(json!(1), Ok(json!({"ok": true})));
        assert_eq!(r.result.unwrap()["v"], 1);
        assert!(r.error.is_none());
    }

    #[test]
    fn error_data_gets_v_and_limit() {
        let r = response(json!(2), Err(RpcFail::limit("x", "no")));
        let e = r.error.unwrap();
        assert_eq!(e.code, err::LIMIT_REFUSED);
        assert_eq!(e.data.as_ref().unwrap()["v"], 1);
        assert_eq!(e.data.as_ref().unwrap()["limit"], "x");
    }

    #[test]
    fn notification_has_no_id() {
        let l = notification_line("sensors.update", &json!({"a": 1}));
        let v: Value = serde_json::from_str(&l).unwrap();
        assert!(v.get("id").is_none());
        assert_eq!(v["method"], "sensors.update");
    }

    #[test]
    fn codes_match_contract() {
        assert_eq!(RpcFail::not_in_v1("tune.set_co").code, -32001);
        assert_eq!(RpcFail::unsupported("x").code, -32002);
        assert_eq!(RpcFail::limit("a", "b").code, -32003);
        assert_eq!(RpcFail::busy("r").code, -32004);
        assert_eq!(RpcFail::bridge_down().code, -32005);
        assert_eq!(RpcFail::not_found("x").code, -32006);
        assert_eq!(RpcFail::method_not_found("x").code, -32601);
    }
}
