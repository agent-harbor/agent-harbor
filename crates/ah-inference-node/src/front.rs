// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The key-checking front for every engine of a node reachable from the
//! network (Inference-Node.md IN-AREQ9: every endpoint requires the key).
//!
//! The talker and Kokoro-FastAPI accept any client, and the engines that do
//! check a key leave some endpoints open: llama-server skips its `--api-key`
//! check for `/health`, `/v1/health`, `/models` and `/v1/models`
//! (`tools/server/server.cpp`, its public endpoints), and vLLM's
//! `VLLM_API_KEY` guards only the `/v1` routes. So when the node has a key
//! and listens beyond loopback, every engine binds to `127.0.0.1` on an
//! internal port, and the node listens on the engine's public port instead.
//! An engine that checks the key itself still gets it, as a second check.
//! For each connection the front reads the first request's head, checks its
//! `Authorization: Bearer` header (RFC 6750 §2.1) in constant time, and
//! answers 401 without forwarding anything when the key is missing or wrong.
//! With the key it connects to the engine, forwards the head unchanged and
//! then copies bytes both ways, so plain HTTP, keep-alive and the talker's
//! WebSocket upgrade (RFC 6455 §4) all pass through untouched.
//!
//! The internal port is a fixed function of the configuration
//! ([`internal_port`]), so the systemd mode's `run-engine` (which starts the
//! engine) and `serve` (which runs the front) agree without talking to each
//! other.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::config::{EngineConfig, NodeConfig};

/// The largest request head the front reads before deciding.
const MAX_HEAD: usize = 16 * 1024;
/// How long a client may take to send its request head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// The offset from an engine's public port to its internal one.
pub const INTERNAL_PORT_OFFSET: u16 = 10000;

/// Whether this engine checks the key itself (on some of its endpoints; see
/// the module documentation). Such an engine is given the key as well as
/// being fronted.
pub fn engine_supports_key(engine: &str) -> bool {
    matches!(engine, "llama-cpp" | "speaches" | "vllm" | "vllm-omni")
}

/// Whether the node must front this engine: it has a key and it is reachable
/// from the network. Every engine is fronted then, whether or not it checks
/// the key itself, because no engine's own check covers every endpoint.
pub fn needs_front(node: &NodeConfig, _cfg: &EngineConfig) -> bool {
    node.api_key_file.is_some() && !node.is_loopback_only()
}

/// The loopback port a fronted engine binds to.
pub fn internal_port(cfg: &EngineConfig) -> Option<u16> {
    cfg.port.checked_add(INTERNAL_PORT_OFFSET)
}

/// The configuration an engine is started with: unchanged, or, for a fronted
/// engine, bound to loopback on its internal port. Returns the listen address
/// too.
pub fn effective(node: &NodeConfig, cfg: &EngineConfig) -> (EngineConfig, String) {
    if needs_front(node, cfg) {
        if let Some(port) = internal_port(cfg) {
            let mut inner = cfg.clone();
            inner.port = port;
            return (inner, "127.0.0.1".to_string());
        }
    }
    (cfg.clone(), node.listen.clone())
}

/// The loopback port where the node itself reaches an engine (its health
/// probe, warm-up and load queries): the engine's own port, or a fronted
/// engine's internal port. The public port of a fronted engine is the front,
/// which answers 401 to anything without the key.
pub fn engine_port(node: &NodeConfig, cfg: &EngineConfig) -> u16 {
    effective(node, cfg).0.port
}

/// Compares two byte strings in time that depends only on their lengths.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Whether a request head carries `Authorization: Bearer <key>`.
pub fn head_has_key(head: &[u8], key: &str) -> bool {
    let Ok(text) = std::str::from_utf8(head) else {
        return false;
    };
    text.split("\r\n").skip(1).any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("authorization")
            && value.trim().strip_prefix("Bearer ").is_some_and(|presented| {
                constant_time_eq(presented.trim().as_bytes(), key.as_bytes())
            })
    })
}

/// Reads until the end of the request head (`\r\n\r\n`), the size limit or
/// the client closing; returns what was read.
async fn read_head(client: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Ok(buf);
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_HEAD {
            return Ok(buf);
        }
    }
}

const UNAUTHORIZED: &[u8] = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer\r\nContent-Type: text/plain\r\nContent-Length: 30\r\nConnection: close\r\n\r\na valid bearer key is required";

async fn serve_connection(mut client: TcpStream, internal: u16, key: Arc<String>) {
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut client)).await {
        Ok(Ok(head)) if !head.is_empty() => head,
        _ => return,
    };
    if !head_has_key(&head, &key) {
        let _ = client.write_all(UNAUTHORIZED).await;
        let _ = client.shutdown().await;
        return;
    }
    let mut engine = match TcpStream::connect(("127.0.0.1", internal)).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(internal, error = %e, "the fronted engine is not reachable");
            let _ = client
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            return;
        }
    };
    if engine.write_all(&head).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut engine).await;
}

/// Runs the front for one engine until `shutdown` turns true.
pub async fn run_front(
    listen: String,
    public_port: u16,
    internal: u16,
    key: Arc<String>,
    mut shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind((listen.as_str(), public_port)).await?;
    tracing::info!(public_port, internal, "key-checking front listening");
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                if let Ok((client, _)) = accepted {
                    tokio::spawn(serve_connection(client, internal, key.clone()));
                }
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() { return Ok(()); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_found_in_any_header_case_and_only_exactly() {
        let ok = b"GET /health HTTP/1.1\r\nHost: x\r\nauthorization: Bearer s3cret\r\n\r\n";
        assert!(head_has_key(ok, "s3cret"));
        assert!(!head_has_key(ok, "s3cre"));
        assert!(!head_has_key(
            b"GET / HTTP/1.1\r\nHost: x\r\n\r\n",
            "s3cret"
        ));
        assert!(!head_has_key(
            b"GET / HTTP/1.1\r\nX-Authorization: Bearer s3cret\r\n\r\n",
            "s3cret"
        ));
        // The request line is never read as a header.
        assert!(!head_has_key(
            b"Authorization: Bearer s3cret\r\n\r\n",
            "s3cret"
        ));
    }
}
