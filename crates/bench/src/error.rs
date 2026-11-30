//! Errors the bench runner hands back to benchd, with the JSON-RPC code each one maps to.

use cb_types::{err, RpcError};
use std::fmt;

#[derive(Debug)]
pub enum BenchError {
    /// A run is already active (-32004).
    Busy { run_id: String },
    /// Unknown test, recipe or run id (-32006).
    NotFound(String),
    /// A hard limit refused the request (-32003). `limit` names it.
    LimitRefused { limit: &'static str, message: String },
    /// Malformed request: bad params, invalid recipe, bad approver (-32602).
    Invalid(String),
    /// The sensor source is down (-32005), for tests that cannot run without readings.
    SensorsDown(String),
    /// Disk or process error.
    Io(String),
}

impl BenchError {
    pub fn limit(limit: &'static str, message: impl Into<String>) -> Self {
        BenchError::LimitRefused { limit, message: message.into() }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        BenchError::Invalid(message.into())
    }

    /// JSON-RPC error code. `Invalid` and `Io` use the standard -32602 / -32603.
    pub fn code(&self) -> i64 {
        match self {
            BenchError::Busy { .. } => err::BUSY,
            BenchError::NotFound(_) => err::NOT_FOUND,
            BenchError::LimitRefused { .. } => err::LIMIT_REFUSED,
            BenchError::SensorsDown(_) => err::BRIDGE_DOWN,
            BenchError::Invalid(_) => -32602,
            BenchError::Io(_) => -32603,
        }
    }

    pub fn to_rpc_error(&self) -> RpcError {
        let data = match self {
            BenchError::LimitRefused { limit, .. } => Some(serde_json::json!({ "limit": limit })),
            BenchError::Busy { run_id } => Some(serde_json::json!({ "run_id": run_id })),
            _ => None,
        };
        RpcError { code: self.code(), message: self.to_string(), data }
    }
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BenchError::Busy { run_id } => write!(f, "a test is already running ({run_id})"),
            BenchError::NotFound(what) => write!(f, "not found: {what}"),
            BenchError::LimitRefused { limit, message } => write!(f, "limit refused ({limit}): {message}"),
            BenchError::Invalid(m) => write!(f, "invalid request: {m}"),
            BenchError::SensorsDown(m) => write!(f, "sensors unavailable: {m}"),
            BenchError::Io(m) => write!(f, "io error: {m}"),
        }
    }
}

impl std::error::Error for BenchError {}

impl From<std::io::Error> for BenchError {
    fn from(e: std::io::Error) -> Self {
        BenchError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, BenchError>;
