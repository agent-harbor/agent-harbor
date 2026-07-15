// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unix-domain-socket transport for the egress (domain) broker.
//!
//! Unlike the sudo broker, a domain request passes **no file descriptors** (it
//! never runs a command — it only grants egress), so the wire protocol is a
//! plain one-line JSON request and one-line JSON response. Peer-credential
//! capture is reused from `ah-sudo-broker` (`SO_PEERCRED` / `getpeereid`).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Upper bound on a request/response line (defends against an unbounded peer).
const MAX_LINE_BYTES: usize = 64 * 1024;

/// A request from `ah agent request-domain`: the host to open, the human-facing
/// reason, and the requester's working directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DomainRequest {
    /// The fully-qualified hostname (or `*.suffix` wildcard) to request.
    pub host: String,
    /// A specific human-facing justification shown in the approval prompt.
    pub reason: String,
    /// The requester's working directory.
    pub cwd: String,
}

/// The broker's reply: whether the domain was granted and a human-readable
/// message (the granted host, or the denial reason).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DomainResponse {
    /// Whether the broker granted egress to the requested host.
    pub granted: bool,
    /// A human-readable message printed by the CLI (grant note or denial reason).
    pub message: String,
}

impl DomainResponse {
    /// A grant response.
    pub fn granted(message: impl Into<String>) -> Self {
        Self {
            granted: true,
            message: message.into(),
        }
    }

    /// A denial response (fail-closed default for any error).
    pub fn denied(message: impl Into<String>) -> Self {
        Self {
            granted: false,
            message: message.into(),
        }
    }
}

/// Send a value as a single newline-terminated JSON line.
pub fn send_json<T: Serialize>(stream: &mut UnixStream, value: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    if line.len() > MAX_LINE_BYTES {
        return std::io::Result::Err(std::io::Error::other("message too large"));
    }
    stream.write_all(&line)
}

/// Receive a single newline-terminated JSON line and parse it.
pub fn recv_json<T: DeserializeOwned>(stream: &mut UnixStream) -> std::io::Result<T> {
    let mut collected: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        collected.extend_from_slice(&buf[..n]);
        if collected.len() > MAX_LINE_BYTES {
            return Err(std::io::Error::other("message too large"));
        }
        if collected.contains(&b'\n') {
            break;
        }
    }
    let line_end = collected.iter().position(|&b| b == b'\n').unwrap_or(collected.len());
    let line = &collected[..line_end];
    if line.is_empty() {
        return Err(std::io::Error::other("empty message"));
    }
    serde_json::from_slice::<T>(line)
        .map_err(|e| std::io::Error::other(format!("invalid message: {e}")))
}
