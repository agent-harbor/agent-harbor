// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Strict NDJSON transport: bounded line framing, inbound classification and
//! outbound encoding.
//!
//! The wire is JSON-RPC 2.0-style messaging, one compact JSON object per line
//! (<https://www.jsonrpc.org/specification>, <https://github.com/ndjson/ndjson-spec>).
//! Stdout is **protocol-only**: every line a child writes must be a single
//! JSON object that is a response to an id this generation issued, a
//! notification, or a child-originated request. Anything else is a typed
//! [`ViolationKind`] that ends the child's generation. Violations never carry
//! the offending bytes, so they can be reported through health diagnostics
//! without leaking plugin payload.

use serde::Serialize;
use serde_json::{Map, Value};

/// A transport violation. Payload-free by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViolationKind {
    /// A line exceeded `max-line-bytes` before its newline.
    OversizedLine,
    /// A line was not valid UTF-8.
    InvalidUtf8,
    /// A message nested arrays/objects deeper than `max-json-depth`.
    ExcessiveNesting,
    /// A line was not JSON at all (stray output, blank line, …).
    NotJson,
    /// A line was JSON but not an object.
    NotAnObject,
    /// An object that is not a well-formed response, notification or request.
    MalformedEnvelope,
    /// A response named an id this generation never issued.
    UnknownResponseId,
    /// A response named an id that was already answered.
    DuplicateResponseId,
    /// A response named an id issued to an earlier generation of this child.
    StaleGenerationResponse,
}

impl std::fmt::Display for ViolationKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::OversizedLine => "oversized line",
            Self::InvalidUtf8 => "invalid UTF-8",
            Self::ExcessiveNesting => "excessive JSON nesting",
            Self::NotJson => "non-JSON stdout",
            Self::NotAnObject => "JSON value is not an object",
            Self::MalformedEnvelope => "malformed message envelope",
            Self::UnknownResponseId => "unknown response id",
            Self::DuplicateResponseId => "duplicate response id",
            Self::StaleGenerationResponse => "response id from a stale generation",
        };
        f.write_str(text)
    }
}

/// Splits a byte stream into newline-terminated lines without ever buffering
/// more than `max_line_bytes` of an unterminated line.
#[derive(Debug)]
pub struct LineFramer {
    max_line_bytes: usize,
    partial: Vec<u8>,
}

impl LineFramer {
    /// A framer accepting lines of at most `max_line_bytes` (excluding the
    /// terminating `\n` and an optional preceding `\r`).
    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            max_line_bytes,
            partial: Vec::new(),
        }
    }

    /// Feed a chunk; complete lines are appended to `out` in order. Returns
    /// [`ViolationKind::OversizedLine`] as soon as an unterminated line grows
    /// past the limit (the framer must then be discarded).
    pub fn feed(&mut self, mut chunk: &[u8], out: &mut Vec<Vec<u8>>) -> Result<(), ViolationKind> {
        while let Some(newline) = chunk.iter().position(|byte| *byte == b'\n') {
            let mut line = std::mem::take(&mut self.partial);
            line.extend_from_slice(&chunk[..newline]);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > self.max_line_bytes {
                return Err(ViolationKind::OversizedLine);
            }
            out.push(line);
            chunk = &chunk[newline + 1..];
        }
        // `\r` may be the last byte of a line whose `\n` has not arrived yet,
        // so one extra byte is tolerated while unterminated — only if it is
        // that `\r`.
        let len = self.partial.len() + chunk.len();
        if len > self.max_line_bytes {
            let last = chunk.last().or(self.partial.last());
            if len > self.max_line_bytes + 1 || last != Some(&b'\r') {
                return Err(ViolationKind::OversizedLine);
            }
        }
        self.partial.extend_from_slice(chunk);
        Ok(())
    }

    /// Bytes of the current unterminated line.
    pub fn pending_len(&self) -> usize {
        self.partial.len()
    }
}

/// Whether `bytes` (a JSON text) nests arrays/objects deeper than `max_depth`.
/// Brackets inside strings (including escaped quotes) are ignored. Runs before
/// parsing so a hostile line cannot drive the parser's recursion.
pub fn exceeds_depth(bytes: &[u8], max_depth: u32) -> bool {
    let mut depth: u32 = 0;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > max_depth {
                    return true;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// A JSON-RPC error object returned by a child.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemoteError {
    /// The error code.
    pub code: i64,
    /// The error message.
    pub message: String,
    /// Optional structured data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// One classified inbound message.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// A response to a host request. `id` is the raw wire id (correlated by
    /// [`PendingTable::resolve`](crate::PendingTable::resolve)).
    Response {
        /// The wire id (always a string for ids this host issues).
        id: Value,
        /// `result` or `error`.
        outcome: Result<Value, RemoteError>,
    },
    /// A child notification (no id).
    Notification {
        /// The method.
        method: String,
        /// The params, if present.
        params: Option<Value>,
        /// Any other top-level members, preserved verbatim.
        extra: Map<String, Value>,
    },
    /// A child-originated request (method and id).
    Request {
        /// The child's id (string or number).
        id: Value,
        /// The method.
        method: String,
        /// The params, if present.
        params: Option<Value>,
        /// Any other top-level members, preserved verbatim.
        extra: Map<String, Value>,
    },
}

/// Decode one line under the transport's strict rules.
pub fn decode_line(line: &[u8], max_depth: u32) -> Result<Inbound, ViolationKind> {
    let text = std::str::from_utf8(line).map_err(|_| ViolationKind::InvalidUtf8)?;
    if exceeds_depth(text.as_bytes(), max_depth) {
        return Err(ViolationKind::ExcessiveNesting);
    }
    let value: Value = serde_json::from_str(text).map_err(|_| ViolationKind::NotJson)?;
    let Value::Object(mut object) = value else {
        return Err(ViolationKind::NotAnObject);
    };
    match object.remove("jsonrpc") {
        None => {}
        Some(Value::String(version)) if version == "2.0" => {}
        Some(_) => return Err(ViolationKind::MalformedEnvelope),
    }
    let id = object.remove("id");
    let method = object.remove("method");
    let params = object.remove("params");
    if params.as_ref().is_some_and(|params| !(params.is_object() || params.is_array())) {
        return Err(ViolationKind::MalformedEnvelope);
    }
    match (id, method) {
        (Some(id), None) => {
            if params.is_some() {
                return Err(ViolationKind::MalformedEnvelope);
            }
            let result = object.remove("result");
            let error = object.remove("error");
            if !object.is_empty() {
                return Err(ViolationKind::MalformedEnvelope);
            }
            let outcome = match (result, error) {
                (Some(result), None) => Ok(result),
                (None, Some(error)) => Err(decode_error(error)?),
                _ => return Err(ViolationKind::MalformedEnvelope),
            };
            Ok(Inbound::Response { id, outcome })
        }
        (id, Some(Value::String(method))) => {
            if method.is_empty() || object.contains_key("result") || object.contains_key("error") {
                return Err(ViolationKind::MalformedEnvelope);
            }
            match id {
                None => Ok(Inbound::Notification {
                    method,
                    params,
                    extra: object,
                }),
                Some(id @ (Value::String(_) | Value::Number(_))) => Ok(Inbound::Request {
                    id,
                    method,
                    params,
                    extra: object,
                }),
                Some(_) => Err(ViolationKind::MalformedEnvelope),
            }
        }
        _ => Err(ViolationKind::MalformedEnvelope),
    }
}

fn decode_error(error: Value) -> Result<RemoteError, ViolationKind> {
    let Value::Object(mut error) = error else {
        return Err(ViolationKind::MalformedEnvelope);
    };
    let code = error.remove("code").and_then(|code| code.as_i64());
    let message = match error.remove("message") {
        Some(Value::String(message)) => Some(message),
        _ => None,
    };
    let data = error.remove("data");
    match (code, message) {
        (Some(code), Some(message)) if error.is_empty() => Ok(RemoteError {
            code,
            message,
            data,
        }),
        _ => Err(ViolationKind::MalformedEnvelope),
    }
}

/// The method-and-params tail of a host request, pre-encoded at submission so
/// its size is checked before it is queued; the id is spliced in at write
/// time (ids are assigned only when a request is actually written).
#[derive(Debug, Clone)]
pub(crate) struct EncodedTail(String);

impl EncodedTail {
    /// Encode `"method":…,"params":…}`.
    pub(crate) fn new(method: &str, params: Option<&Value>) -> Self {
        let mut tail = String::from("\"method\":");
        tail.push_str(&Value::String(method.to_owned()).to_string());
        if let Some(params) = params {
            tail.push_str(",\"params\":");
            tail.push_str(&params.to_string());
        }
        tail.push('}');
        Self(tail)
    }

    /// Bytes of the encoded tail.
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// A complete request line with `id`.
    pub(crate) fn request_line(&self, id: &str) -> Vec<u8> {
        let mut line = String::with_capacity(self.0.len() + id.len() + 32);
        line.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
        line.push_str(&Value::String(id.to_owned()).to_string());
        line.push(',');
        line.push_str(&self.0);
        line.push('\n');
        line.into_bytes()
    }

    /// A complete notification line (no id).
    pub(crate) fn notification_line(&self) -> Vec<u8> {
        let mut line = String::with_capacity(self.0.len() + 20);
        line.push_str("{\"jsonrpc\":\"2.0\",");
        line.push_str(&self.0);
        line.push('\n');
        line.into_bytes()
    }
}

/// Upper bound on the bytes a request line adds around its tail
/// (`{"jsonrpc":"2.0","id":"<u64>:<u64>",` plus the newline).
pub(crate) const REQUEST_ENVELOPE_OVERHEAD: usize = 64;

/// Encode a response to a child-originated request.
pub(crate) fn response_line(id: &Value, outcome: &Result<Value, RemoteError>) -> Vec<u8> {
    let mut object = Map::new();
    object.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
    object.insert("id".to_owned(), id.clone());
    match outcome {
        Ok(result) => {
            object.insert("result".to_owned(), result.clone());
        }
        Err(error) => {
            let mut encoded = Map::new();
            encoded.insert("code".to_owned(), Value::from(error.code));
            encoded.insert("message".to_owned(), Value::String(error.message.clone()));
            if let Some(data) = &error.data {
                encoded.insert("data".to_owned(), data.clone());
            }
            object.insert("error".to_owned(), Value::Object(encoded));
        }
    }
    let mut line = Value::Object(object).to_string().into_bytes();
    line.push(b'\n');
    line
}
