// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal HTTP/1.1 server for the fake forge.
//!
//! Hand-rolled over a [`tokio::net::TcpListener`] rather than built on an HTTP
//! framework because the fake must be able to **drop a response after
//! applying a write** — close the connection without sending a byte — which is
//! exactly the ambiguous outcome the client has to resolve. Frameworks always
//! answer a request; a raw socket lets the fake simply not. Each connection
//! serves one request and answers with `Connection: close`
//! (<https://www.rfc-editor.org/rfc/rfc9112#name-tear-down>), so no pooled
//! connection outlives its request and a dropped response cannot be confused
//! with a stale keep-alive connection.

use std::collections::HashMap;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Upper bound on a request's header block and body.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

/// One parsed request.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub method: String,
    /// Path without the query string, still percent-encoded.
    pub path: String,
    /// Raw query string (without `?`).
    pub query: String,
    /// Lower-cased header names.
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    /// Percent-decoded query parameters.
    pub fn query_params(&self) -> HashMap<String, String> {
        self.query
            .split('&')
            .filter(|kv| !kv.is_empty())
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                (decode(k), decode(v))
            })
            .collect()
    }

    /// The bearer token (or `token` scheme credential), if any.
    pub fn bearer(&self) -> Option<String> {
        let h = self.headers.get("authorization")?;
        let (scheme, value) = h.split_once(' ')?;
        match scheme.to_ascii_lowercase().as_str() {
            "bearer" | "token" => Some(value.trim().to_string()),
            _ => None,
        }
    }

    /// Body as JSON (`Null` when empty or malformed).
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

/// Percent-decode a URL component (`+` is not a space in paths, and GitHub
/// clients encode spaces as `%20`).
pub(crate) fn decode(s: &str) -> String {
    urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string())
}

/// What to do with a request.
pub(crate) enum Reply {
    /// Send this response.
    Respond {
        status: u16,
        headers: Vec<(String, String)>,
        body: serde_json::Value,
    },
    /// Close the connection without responding.
    Drop,
}

impl Reply {
    pub fn json(status: u16, body: serde_json::Value) -> Self {
        Self::Respond {
            status,
            headers: Vec::new(),
            body,
        }
    }

    pub fn message(status: u16, message: impl Into<String>) -> Self {
        Self::json(
            status,
            serde_json::json!({
                "message": message.into(),
                "documentation_url": "https://docs.github.com/rest",
            }),
        )
    }
}

/// Read one request from `stream`. `Ok(None)` when the peer closed early.
pub(crate) async fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_REQUEST_BYTES {
            return Err(std::io::Error::other("request headers too large"));
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_length: usize =
        headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if content_length > MAX_REQUEST_BYTES {
        return Err(std::io::Error::other("request body too large"));
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    Ok(Some(Request {
        method,
        path,
        query,
        headers,
        body,
    }))
}

/// Write `reply` to `stream` and close it.
pub(crate) async fn write_reply(stream: &mut TcpStream, reply: Reply) -> std::io::Result<()> {
    match reply {
        Reply::Drop => {
            // Close without a response: the client sees the connection end
            // before any status line, i.e. an ambiguous outcome.
            stream.shutdown().await.ok();
            Ok(())
        }
        Reply::Respond {
            status,
            headers,
            body,
        } => {
            let body_bytes = if status == 204 || body.is_null() {
                Vec::new()
            } else {
                serde_json::to_vec(&body).unwrap_or_default()
            };
            let mut out = format!("HTTP/1.1 {status} {}\r\n", reason(status));
            out.push_str("Content-Type: application/json; charset=utf-8\r\n");
            out.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
            out.push_str("Connection: close\r\n");
            for (k, v) in headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str("\r\n");
            stream.write_all(out.as_bytes()).await?;
            stream.write_all(&body_bytes).await?;
            stream.flush().await?;
            stream.shutdown().await.ok();
            Ok(())
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}
