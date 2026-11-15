// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The JSON-RPC 2.0 pieces the server needs
//! (<https://www.jsonrpc.org/specification>): error codes, the error object
//! and the two response shapes.

use serde_json::{Value, json};

/// Invalid JSON was received.
pub const PARSE_ERROR: i64 = -32700;
/// The JSON sent is not a valid request object.
pub const INVALID_REQUEST: i64 = -32600;
/// The method does not exist.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// Invalid method parameters (MCP also uses it for an unknown tool,
/// <https://modelcontextprotocol.io/specification/2025-06-18/server/tools#error-handling>).
pub const INVALID_PARAMS: i64 = -32602;
/// Internal error.
pub const INTERNAL_ERROR: i64 = -32603;

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    /// One of the codes above.
    pub code: i64,
    /// A short description. It must carry no credential.
    pub message: String,
}

impl RpcError {
    /// An error with `code` and `message`.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// `{"jsonrpc":"2.0","id":id,"result":result}`.
pub fn success(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// `{"jsonrpc":"2.0","id":id,"error":{...}}`. `id` is `null` when the request's
/// id could not be determined (a parse error, an invalid request).
pub fn failure(id: &Value, error: &RpcError) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": error.code, "message": error.message},
    })
}

/// Whether `id` is a valid request id: a string or a number (JSON-RPC also
/// allows `null`, which MCP forbids for requests,
/// <https://modelcontextprotocol.io/specification/2025-06-18/basic#requests>).
pub fn is_valid_request_id(id: &Value) -> bool {
    matches!(id, Value::String(_) | Value::Number(_))
}
