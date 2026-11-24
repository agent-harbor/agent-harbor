// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The backend side of the wire form: read one request, answer it.
//!
//! A backend process implements [`CacheBackend`] and calls [`serve`] from its
//! `main`. The envelope rules are applied here, identically for every
//! backend: the protocol version is checked first (another one, older or
//! newer, is answered with `unsupported-protocol-version` naming the version
//! found and the versions spoken), then the operation (one the version does
//! not define is answered with `unknown-operation`), then the request against
//! the published schema; only a valid request reaches the backend, and every
//! response is checked against the schema before it leaves.

use crate::backend::CacheBackend;
use crate::protocol::{ErrorCode, Operation, PROTOCOL_VERSION, ProtocolError, Response};
use crate::schema::{self, Definition, Direction};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{Read, Write};

/// Answer one request document. Returns the response and whether it is a
/// success.
pub fn handle(backend: &dyn CacheBackend, request: &str) -> (Value, bool) {
    let document: Value = match serde_json::from_str(request.trim()) {
        Ok(document) => document,
        Err(error) => {
            return failure(
                None,
                ProtocolError::new(
                    ErrorCode::InvalidRequest,
                    format!("the request is not JSON: {error}"),
                ),
            );
        }
    };
    handle_value(backend, &document)
}

/// [`handle`] over a parsed request document.
pub fn handle_value(backend: &dyn CacheBackend, document: &Value) -> (Value, bool) {
    let named = document.get("operation").and_then(Value::as_str).map(str::to_string);
    match document.get("protocol_version") {
        Some(Value::Number(n)) if n.as_u64() == Some(u64::from(PROTOCOL_VERSION)) => {}
        Some(other) => return failure(named, ProtocolError::unsupported_version(other)),
        None => return failure(named, ProtocolError::unsupported_version(&Value::Null)),
    }
    let Some(operation) = named.as_deref().and_then(Operation::parse) else {
        return failure(
            named,
            ProtocolError::unknown_operation(document.get("operation").unwrap_or(&Value::Null)),
        );
    };
    if let Err(errors) =
        schema::validate(Definition::Message(operation, Direction::Request), document)
    {
        return failure(
            named,
            ProtocolError::new(ErrorCode::InvalidRequest, errors.join("; ")),
        );
    }
    let params = document.get("params").cloned().unwrap_or(Value::Null);
    match operation {
        Operation::Describe => dispatch(operation, params, |_: Value| backend.describe()),
        Operation::Produce => dispatch(operation, params, |p| backend.produce(p)),
        Operation::Combine => dispatch(operation, params, |p| backend.combine(p)),
        Operation::Compatible => dispatch(operation, params, |p| backend.compatible(p)),
        Operation::Contract => dispatch(operation, params, |p| backend.contract(p)),
        Operation::Export => dispatch(operation, params, |p| backend.export(p)),
        Operation::Import => dispatch(operation, params, |p| backend.import(p)),
        Operation::Inspect => dispatch(operation, params, |p| backend.inspect(p)),
    }
}

fn dispatch<P: DeserializeOwned, R: Serialize>(
    operation: Operation,
    params: Value,
    run: impl FnOnce(P) -> Result<R, ProtocolError>,
) -> (Value, bool) {
    let named = Some(operation.as_str().to_string());
    let params: P = match serde_json::from_value(params) {
        Ok(params) => params,
        Err(error) => {
            return failure(
                named,
                ProtocolError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid params: {error}"),
                ),
            );
        }
    };
    let response = match run(params) {
        Ok(result) => match serde_json::to_value(Response::ok(operation, result)) {
            Ok(response) => response,
            Err(error) => {
                return failure(
                    named,
                    ProtocolError::new(
                        ErrorCode::Internal,
                        format!("the result does not serialize: {error}"),
                    ),
                );
            }
        },
        Err(error) => return failure(named, error),
    };
    // A backend must not send what the schema forbids; answering `internal`
    // instead keeps the violation on this side of the seam, named.
    if let Err(errors) = schema::validate_response(operation, &response) {
        return failure(
            named,
            ProtocolError::new(
                ErrorCode::Internal,
                format!(
                    "the backend's {operation} result violates the protocol schema: {}",
                    errors.join("; ")
                ),
            ),
        );
    }
    (response, true)
}

fn failure(operation: Option<String>, error: ProtocolError) -> (Value, bool) {
    let response =
        serde_json::to_value(Response::<Value>::error(operation, error)).unwrap_or_else(|_| {
            serde_json::json!({
                "protocol_version": PROTOCOL_VERSION,
                "error": { "code": "internal", "message": "the error does not serialize" }
            })
        });
    (response, false)
}

/// Read one request from `input`, write the response to `output`, and return
/// the process exit code (0 on success, 1 on a protocol error, 2 when the
/// request could not be read or the response written).
pub fn serve(backend: &dyn CacheBackend, mut input: impl Read, mut output: impl Write) -> i32 {
    let mut request = String::new();
    if let Err(error) = input.read_to_string(&mut request) {
        let _ = writeln!(std::io::stderr(), "cannot read the request: {error}");
        return 2;
    }
    let (response, ok) = handle(backend, &request);
    let written = serde_json::to_writer(&mut output, &response)
        .map_err(std::io::Error::other)
        .and_then(|()| output.write_all(b"\n"))
        .and_then(|()| output.flush());
    if let Err(error) = written {
        let _ = writeln!(std::io::stderr(), "cannot write the response: {error}");
        return 2;
    }
    if ok { 0 } else { 1 }
}
