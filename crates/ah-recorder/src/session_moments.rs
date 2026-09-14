// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC29 (AF 1.1): in-VM recorder ingestion endpoint for per-agent
//! `SessionMoment` hooks.
//!
//! The per-agent hook scripts
//! (`packaging/devcontainers/agents-base/hooks/{claude,codex}/*`, via
//! `ah-emit-session-moment.sh`) POST a JSON moment to the recorder's
//! Unix-domain socket at `$AH_RECORDER_SOCKET` (default
//! `/run/ah-recorder/session.sock`) as `POST /v1/session-moments`. SC25
//! shipped the producers; this module is the recorder-side consumer:
//! it binds that socket and feeds each moment into the
//! [`EventFusionBuffer`] as an `AgentEvent`, alongside the existing
//! Snapshot / AgentEvent / SessionFileEvent sources (per
//! AHR-Event-Fusion §Design step 4). The hook's file mirror at
//! `$AH_SESSION_MOMENT_LOG` remains the offline fallback.
//!
//! The endpoint speaks a deliberately tiny subset of HTTP/1.x — a single
//! request with an optional `Content-Length` body — so the recorder
//! needs no HTTP framework dependency. The curl (`--unix-socket`),
//! socat, python, and nc transports the hook falls back through all send
//! exactly this shape.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};

use crate::FusionOutput;
use crate::event_fusion::EventFusionBuffer;
use crate::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE};

/// Wire shape the per-agent hooks POST (see
/// `packaging/devcontainers/agents-base/hooks/ah-emit-session-moment.sh`).
/// Every field is optional so a partial moment still ingests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMomentIngest {
    /// RFC3339 timestamp the hook stamped.
    #[serde(default)]
    pub ts: String,
    /// Moment kind: `message`, `thinking`, `tool`, `user`, …
    #[serde(default)]
    pub kind: String,
    /// Tool name / `tool_use_id` correlation key, when the moment is a
    /// tool execution.
    #[serde(default)]
    pub tool: String,
    /// Free-form details (tool args, message excerpt, …).
    #[serde(default)]
    pub details: String,
    /// Human-readable label.
    #[serde(default)]
    pub label: String,
    /// Optional longer description.
    #[serde(default)]
    pub description: String,
    /// Session id the hook is bound to.
    #[serde(default)]
    pub session_id: String,
}

impl SessionMomentIngest {
    /// Map the moment's `kind` onto an AHR `EVENT_TAG_*` discriminant.
    fn event_tag(&self) -> u8 {
        match self.kind.as_str() {
            "tool" | "tool_use" | "tool-use" => EVENT_TAG_TOOL_EXECUTION,
            "user" | "user_message" => EVENT_TAG_USER_MESSAGE,
            // `message`, `thinking`, and anything else annotate the
            // timeline as agent messages.
            _ => EVENT_TAG_AGENT_MESSAGE,
        }
    }

    /// The `tool_use_id` correlation key (the hook's `tool` field), if
    /// the moment carries one.
    fn tool_use_id(&self) -> Option<&str> {
        if self.tool.is_empty() {
            None
        } else {
            Some(self.tool.as_str())
        }
    }
}

/// Feed one parsed moment into the fusion buffer and return the records
/// the caller should append to the AHR. Session moments are emitted as
/// non-snapshot `AgentEvent`s (immediate flush) — they annotate the
/// timeline and do not themselves trigger AgentHarborFS snapshots, so they are
/// never buffered waiting for a snapshot to correlate.
pub fn ingest_into_fusion(
    fusion: &Arc<Mutex<EventFusionBuffer>>,
    moment: &SessionMomentIngest,
) -> FusionOutput {
    let payload = serde_json::to_vec(moment).unwrap_or_default();
    let tag = moment.event_tag();
    let tool_use_id = moment.tool_use_id();
    let mut buf = fusion.lock().expect("fusion buffer mutex poisoned");
    buf.register_session_event(tool_use_id, tag, payload, false)
}

/// Bind `socket_path` and serve `POST /v1/session-moments`, feeding each
/// moment into `fusion` and forwarding the resulting AHR records to
/// `sink` (the recorder runtime appends them to the open `.ahr`). Runs
/// until the listener errors; spawn it as a background task.
pub async fn serve_session_moments(
    socket_path: &Path,
    fusion: Arc<Mutex<EventFusionBuffer>>,
    sink: UnboundedSender<FusionOutput>,
) -> std::io::Result<()> {
    if let Some(parent) = socket_path.parent() {
        let _ = std::fs::create_dir_all(parent);
        // Restrict the containing directory to the recorder's uid so a
        // hostile local user cannot pre-create or swap the socket path.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    // Clear a stale socket from a previous run before binding.
    let _ = std::fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)?;
    // Lock the socket down to the recorder's own uid so only this user can
    // inject session "moments"; without this it inherits the process umask
    // and may be world-writable.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    }
    debug!(
        socket = %socket_path.display(),
        "SC29 (AF 1.1): session-moments ingestion endpoint listening"
    );
    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => {
                let fusion = fusion.clone();
                let sink = sink.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_conn(stream, &fusion, &sink).await {
                        debug!(error = %e, "session-moment connection handler error");
                    }
                });
            }
            Err(e) => {
                warn!(error = %e, "session-moments listener accept failed; stopping");
                return Err(e);
            }
        }
    }
}

async fn handle_conn(
    mut stream: UnixStream,
    fusion: &Arc<Mutex<EventFusionBuffer>>,
    sink: &UnboundedSender<FusionOutput>,
) -> std::io::Result<()> {
    let status = match read_request_body(&mut stream).await {
        Ok(body) => match serde_json::from_slice::<SessionMomentIngest>(&body) {
            Ok(moment) => {
                let out = ingest_into_fusion(fusion, &moment);
                // A closed receiver means the recorder is shutting down;
                // dropping the records is acceptable (the hook's file
                // mirror is the durable fallback).
                let _ = sink.send(out);
                "204 No Content"
            }
            Err(_) => "400 Bad Request",
        },
        Err(_) => "400 Bad Request",
    };
    // The hook ignores the response body; reply with an empty,
    // Connection: close envelope so every transport (HTTP/1.0 and 1.1)
    // sees a clean end-of-message.
    let resp = format!("HTTP/1.0 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// Read an HTTP/1.x request from `stream` and return the body bytes.
/// Parses headers up to the CRLFCRLF terminator and honours
/// `Content-Length`. Reads are bounded so a misbehaving client cannot
/// force unbounded buffering.
async fn read_request_body(stream: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    const MAX: usize = 1 << 20; // 1 MiB ceiling for headers + body.
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = find_crlf_crlf(&buf) {
            break pos;
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before request headers completed",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request headers exceeded 1 MiB",
            ));
        }
    };

    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);

    let body_start = header_end + 4; // skip the CRLFCRLF
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
        if body.len() > MAX {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request body exceeded 1 MiB",
            ));
        }
    }
    body.truncate(content_length.min(body.len()));
    Ok(body)
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_fusion::FusionConfig;
    use std::time::Duration;

    fn test_buffer() -> Arc<Mutex<EventFusionBuffer>> {
        Arc::new(Mutex::new(EventFusionBuffer::new(FusionConfig::default())))
    }

    #[test]
    fn kind_maps_to_event_tag() {
        let mk = |kind: &str| SessionMomentIngest {
            kind: kind.to_string(),
            ..Default::default()
        };
        assert_eq!(mk("tool").event_tag(), EVENT_TAG_TOOL_EXECUTION);
        assert_eq!(mk("user").event_tag(), EVENT_TAG_USER_MESSAGE);
        assert_eq!(mk("message").event_tag(), EVENT_TAG_AGENT_MESSAGE);
        assert_eq!(mk("thinking").event_tag(), EVENT_TAG_AGENT_MESSAGE);
    }

    #[test]
    fn ingest_emits_immediate_agent_event() {
        let fusion = test_buffer();
        let moment = SessionMomentIngest {
            kind: "message".to_string(),
            label: "hello".to_string(),
            session_id: "s1".to_string(),
            ..Default::default()
        };
        let out = ingest_into_fusion(&fusion, &moment);
        // Non-snapshot events flush immediately as one AgentEvent record.
        assert_eq!(out.records.len(), 1);
    }

    #[tokio::test]
    async fn serve_accepts_post_and_feeds_fusion() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("session.sock");
        let fusion = test_buffer();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        let sock_srv = sock.clone();
        let fusion_srv = fusion.clone();
        let server =
            tokio::spawn(async move { serve_session_moments(&sock_srv, fusion_srv, tx).await });

        // Wait for the listener to bind.
        for _ in 0..100 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // POST exactly as `ah-emit-session-moment.sh` does over the UDS.
        let payload = r#"{"ts":"2026-06-16T00:00:00Z","kind":"message","tool":"","details":"d","label":"hello","description":"","session_id":"s1"}"#;
        let req = format!(
            "POST /v1/session-moments HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        );
        let mut client = UnixStream::connect(&sock).await.unwrap();
        client.write_all(req.as_bytes()).await.unwrap();
        client.flush().await.unwrap();

        let mut resp = Vec::new();
        client.read_to_end(&mut resp).await.unwrap();
        assert!(
            String::from_utf8_lossy(&resp).contains("204"),
            "expected 204 response, got: {}",
            String::from_utf8_lossy(&resp)
        );

        // The moment was fed into the fusion buffer, producing a record.
        let out = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("record within timeout")
            .expect("sink open");
        assert_eq!(out.records.len(), 1);

        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serve_socket_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("session.sock");
        let fusion = test_buffer();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        let sock_srv = sock.clone();
        let server =
            tokio::spawn(async move { serve_session_moments(&sock_srv, fusion, tx).await });

        for _ in 0..100 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "session-moments socket must be uid-private");

        server.abort();
    }

    #[tokio::test]
    async fn serve_rejects_malformed_json() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("session.sock");
        let fusion = test_buffer();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let sock_srv = sock.clone();
        let server =
            tokio::spawn(async move { serve_session_moments(&sock_srv, fusion, tx).await });
        for _ in 0..100 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let payload = "not json";
        let req = format!(
            "POST /v1/session-moments HTTP/1.0\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        );
        let mut client = UnixStream::connect(&sock).await.unwrap();
        client.write_all(req.as_bytes()).await.unwrap();
        client.flush().await.unwrap();
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).contains("400"));
        server.abort();
    }
}
