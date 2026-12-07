// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `realtime-ws` dialogue backend: a full voice dialogue with a server
//! that speaks the talker's Realtime-subset WebSocket protocol
//! (Voice-Backend-System.md § Self-Hosted Server Backends; Inference-Node.md
//! IN2), such as the Agent Harbor inference node's talker.
//!
//! The protocol is a subset of the OpenAI Realtime API
//! (<https://platform.openai.com/docs/api-reference/realtime-client-events>):
//! JSON text frames, with audio as base64 mono PCM16 little-endian at 24 kHz.
//! The client sends `session.update`, `input_audio_buffer.append` and
//! `.commit`, `conversation.item.create`, `response.create` and
//! `response.cancel`; the server answers with `session.created`,
//! `response.audio_transcript.delta`/`.done`, `response.audio.delta`/`.done`,
//! `response.done` and `error`. Turn detection is the client's: a spoken
//! turn ends when the client commits it.
//!
//! The connection sends `Authorization: Bearer <key>` when a key is
//! configured, as a node reachable from the network requires (IN-AREQ9).
//!
//! **Control URL or engine URL** (IN-AREQ5): an entry whose `url` is
//! `ws://` or `wss://` names the talker's WebSocket directly. One whose
//! `url` is `http://` or `https://` names an inference node's control URL:
//! the backend reads `/v1/node` there and opens sessions on the port and
//! path the manifest gives `dialogue` (`ws` for `http`, `wss` for `https`).
//!
//! **Configuration first** (IN-AREQ5): `context_tokens`, `sample_rate_hz`,
//! `model`, `protocol` and `limits` set in the backend's entry are used as
//! given. On the first session the backend reads the server's
//! inference-node manifest (`GET /v1/node` on the same host and port, over
//! HTTP) when there is one, fills what configuration leaves unset, and warns
//! once about each disagreement.

use std::collections::VecDeque;
use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::backend::{
    BackendAvailability, DialogueBackend, DialogueCapabilities, DialogueEvent, DialogueSession,
    DialogueSessionOptions,
};
use crate::config::{LimitValue, VoiceBackendDefinition};
use crate::http_backends::{Configured, Server, reconcile};
use crate::{Result, VoiceError};

/// The talker's audio rate (`SAMPLE_RATE` in the talker server).
pub const DEFAULT_SAMPLE_RATE_HZ: u32 = 24_000;
/// The protocol name an inference-node manifest gives this capability.
const PROTOCOL: &str = "realtime-ws";
/// How long the server has to answer the connection with `session.created`.
const SESSION_START_TIMEOUT: Duration = Duration::from_secs(15);

/// The HTTP base of a `ws://` or `wss://` URL: the same host and port, where
/// an inference node also answers `/health` and `/v1/node`.
pub fn http_base_of(ws_url: &str) -> std::result::Result<String, String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("url {ws_url:?}: {e}"))?;
    let scheme = match parsed.scheme() {
        "ws" => "http",
        "wss" => "https",
        other => return Err(format!("url {ws_url:?} must be ws or wss, not {other}")),
    };
    let host = parsed.host_str().ok_or_else(|| format!("url {ws_url:?} has no host"))?;
    Ok(match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// The WebSocket URL of the `dialogue` capability that a manifest found at
/// the control URL `control_base` describes: same host, the capability's
/// port and path, `ws` for `http` and `wss` for `https`.
pub fn session_url(control_base: &str, cap: &serde_json::Value) -> Option<String> {
    let port = cap["port"].as_u64().and_then(|p| u16::try_from(p).ok())?;
    let path = cap["path"].as_str().unwrap_or("/v1/realtime");
    let mut url = url::Url::parse(control_base).ok()?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    url.set_scheme(scheme).ok()?;
    url.set_port(Some(port)).ok()?;
    url.set_path(path);
    Some(url.to_string())
}

/// A dialogue backend over the talker's Realtime-subset WebSocket protocol.
#[derive(Debug)]
pub struct RealtimeWsDialogueBackend {
    id: String,
    /// The WebSocket URL sessions open: configured, or (for a control URL)
    /// built from the manifest.
    url: RwLock<Option<String>>,
    /// Whether the configured URL is a node's control URL.
    control: bool,
    /// The same host over HTTP, for the key, `/v1/node` and nothing else.
    server: Server,
    configured: Configured,
    configured_context: Option<u64>,
    configured_rate: Option<u32>,
    discovered_context: RwLock<Option<u64>>,
    discovered_rate: RwLock<Option<u32>>,
    discovery: tokio::sync::OnceCell<bool>,
}

impl RealtimeWsDialogueBackend {
    /// Builds the backend from its configuration entry.
    pub fn from_backend_definition(
        def: &VoiceBackendDefinition,
    ) -> std::result::Result<Self, String> {
        let url = def
            .url
            .clone()
            .ok_or_else(|| format!("a backend of kind {PROTOCOL} needs `url`"))?;
        let control = matches!(
            url::Url::parse(&url).map(|u| u.scheme().to_string()).as_deref(),
            Ok("http" | "https")
        );
        let mut http = def.clone();
        http.url = Some(if control {
            url.trim_end_matches('/').to_string()
        } else {
            http_base_of(&url)?
        });
        let mut configured = Configured::from_definition(def);
        // The dialogue fields are manifest limits too, under these names.
        if let Some(context) = def.context_tokens {
            let context =
                i64::try_from(context).map_err(|_| "context_tokens is too large".to_string())?;
            configured
                .limits
                .entry("context_tokens".into())
                .or_insert(LimitValue::Int(context));
        }
        if let Some(rate) = def.sample_rate_hz {
            configured
                .limits
                .entry("sample_rate_hz".into())
                .or_insert(LimitValue::Int(i64::from(rate)));
        }
        Ok(Self {
            id: def.id.clone(),
            url: RwLock::new(if control { None } else { Some(url) }),
            control,
            server: Server::from_definition(&http)?,
            configured,
            configured_context: def.context_tokens,
            configured_rate: def.sample_rate_hz,
            discovered_context: RwLock::new(None),
            discovered_rate: RwLock::new(None),
            discovery: tokio::sync::OnceCell::new(),
        })
    }

    /// Fills what configuration left unset from the server's inference-node
    /// manifest, and warns once about each disagreement. Runs once. Returns
    /// whether a manifest was found.
    pub async fn discover(&self) -> bool {
        *self
            .discovery
            .get_or_init(|| async {
                let Some(cap) = self.server.manifest_capability("dialogue").await else {
                    return false;
                };
                if self.control {
                    *self.url.write().expect("not poisoned") = session_url(&self.server.base, &cap);
                }
                let (_, found) = reconcile(&cap, &self.configured, PROTOCOL);
                for d in &found {
                    d.warn(&self.id);
                }
                let limits = &cap["limits"];
                if self.configured_context.is_none() {
                    *self.discovered_context.write().expect("not poisoned") =
                        limits["context_tokens"].as_u64();
                }
                if self.configured_rate.is_none() {
                    *self.discovered_rate.write().expect("not poisoned") =
                        limits["sample_rate_hz"].as_u64().and_then(|r| u32::try_from(r).ok());
                }
                true
            })
            .await
    }

    fn sample_rate_hz(&self) -> u32 {
        self.configured_rate
            .or(*self.discovered_rate.read().expect("not poisoned"))
            .unwrap_or(DEFAULT_SAMPLE_RATE_HZ)
    }
}

#[async_trait]
impl DialogueBackend for RealtimeWsDialogueBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> DialogueCapabilities {
        DialogueCapabilities {
            backend_id: self.id.clone(),
            audio_input: true,
            audio_output: true,
            text_input: true,
            sample_rate_hz: Some(self.sample_rate_hz()),
            context_tokens: self
                .configured_context
                .or(*self.discovered_context.read().expect("not poisoned")),
        }
    }

    fn availability(&self) -> BackendAvailability {
        match self.server.key.read() {
            Ok(_) => BackendAvailability::Available,
            Err(e) => BackendAvailability::Unavailable {
                reason: e.to_string(),
            },
        }
    }

    async fn open_session(
        &self,
        options: DialogueSessionOptions,
    ) -> Result<Box<dyn DialogueSession>> {
        self.discover().await;
        let url = self.url.read().expect("not poisoned").clone().ok_or_else(|| {
            VoiceError::Config(format!(
                "{}: {}/v1/node gives no dialogue capability with a port, so the control URL leads nowhere",
                self.id, self.server.base
            ))
        })?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| VoiceError::Config(format!("{url}: {e}")))?;
        if let Some(key) = self.server.key.read()? {
            let value = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| {
                VoiceError::Config("the API key is not a valid header value".into())
            })?;
            request.headers_mut().insert("authorization", value);
        }
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| VoiceError::Model(format!("{url}: {e}")))?;
        let mut session = RealtimeWsSession {
            backend_id: self.id.clone(),
            socket,
            sample_rate_hz: self.sample_rate_hz(),
            pending: VecDeque::new(),
            audio_started: false,
            ended: false,
        };
        session.await_session_created().await?;
        let mut update = serde_json::Map::new();
        if let Some(instructions) = options.instructions {
            update.insert("instructions".into(), instructions.into());
        }
        if let Some(voice) = options.voice {
            update.insert("voice".into(), voice.into());
        }
        if !update.is_empty() {
            session
                .send(serde_json::json!({"type": "session.update", "session": update}))
                .await?;
        }
        Ok(Box::new(session))
    }
}

/// One open session with a Realtime-subset server.
pub struct RealtimeWsSession {
    backend_id: String,
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    sample_rate_hz: u32,
    /// Events produced but not yet returned (one frame can yield two).
    pending: VecDeque<DialogueEvent>,
    /// Whether the current response's audio has started.
    audio_started: bool,
    ended: bool,
}

impl RealtimeWsSession {
    async fn send(&mut self, event: serde_json::Value) -> Result<()> {
        self.socket
            .send(Message::Text(event.to_string()))
            .await
            .map_err(|e| VoiceError::Model(format!("{}: {e}", self.backend_id)))
    }

    /// Waits for the server's `session.created`, which opens every session.
    async fn await_session_created(&mut self) -> Result<()> {
        let started = tokio::time::timeout(SESSION_START_TIMEOUT, async {
            while let Some(frame) = self.socket.next().await {
                let frame =
                    frame.map_err(|e| VoiceError::Model(format!("{}: {e}", self.backend_id)))?;
                if let Message::Text(text) = frame {
                    let event: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                        VoiceError::Serialization(format!("{}: {e}", self.backend_id))
                    })?;
                    match event["type"].as_str() {
                        Some("session.created") => return Ok(()),
                        Some("error") => return Err(VoiceError::Model(error_message(&event))),
                        _ => {}
                    }
                }
            }
            Err(VoiceError::Model(format!(
                "{}: closed before session.created",
                self.backend_id
            )))
        })
        .await
        .map_err(|_| {
            VoiceError::Model(format!(
                "{}: no session.created within {SESSION_START_TIMEOUT:?}",
                self.backend_id
            ))
        })?;
        started?;
        self.pending.push_back(DialogueEvent::SessionStarted {
            backend_id: self.backend_id.clone(),
        });
        Ok(())
    }

    /// Turns one server event into zero or more dialogue events.
    fn translate(&mut self, event: &serde_json::Value) -> Result<()> {
        match event["type"].as_str().unwrap_or_default() {
            "response.audio_transcript.delta" => {
                if let Some(text) = event["delta"].as_str() {
                    self.pending.push_back(DialogueEvent::AssistantTextDelta { text: text.into() });
                }
            }
            "response.audio_transcript.done" => {
                let text = event["transcript"].as_str().unwrap_or_default().to_string();
                self.pending.push_back(DialogueEvent::AssistantTextFinal { text });
            }
            "response.audio.delta" => {
                let encoded = event["delta"].as_str().unwrap_or_default();
                let pcm16 =
                    base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|e| {
                        VoiceError::Serialization(format!("{}: audio delta: {e}", self.backend_id))
                    })?;
                if !self.audio_started {
                    self.audio_started = true;
                    self.pending.push_back(DialogueEvent::AssistantAudioStarted);
                }
                self.pending.push_back(DialogueEvent::AssistantAudioDelta {
                    pcm16,
                    sample_rate_hz: self.sample_rate_hz,
                });
            }
            "response.audio.done" => {
                self.audio_started = false;
                self.pending.push_back(DialogueEvent::AssistantAudioEnded { audio_ref: None });
            }
            "error" => {
                self.pending.push_back(DialogueEvent::BackendDegraded {
                    reason: error_message(event),
                });
            }
            // Session, buffer, item and response bookkeeping, and the
            // talker's `x.*` extensions, carry nothing a caller acts on.
            _ => {}
        }
        Ok(())
    }
}

fn error_message(event: &serde_json::Value) -> String {
    event["error"]["message"]
        .as_str()
        .or_else(|| event["message"].as_str())
        .unwrap_or("the server reported an error")
        .to_string()
}

#[async_trait]
impl DialogueSession for RealtimeWsSession {
    async fn push_audio(&mut self, pcm16: &[u8]) -> Result<()> {
        let audio = base64::engine::general_purpose::STANDARD.encode(pcm16);
        self.send(serde_json::json!({"type": "input_audio_buffer.append", "audio": audio}))
            .await
    }

    async fn commit_audio(&mut self) -> Result<()> {
        self.send(serde_json::json!({"type": "input_audio_buffer.commit"})).await?;
        self.send(serde_json::json!({"type": "response.create"})).await
    }

    async fn send_text(&mut self, text: &str) -> Result<()> {
        self.send(serde_json::json!({
            "type": "conversation.item.create",
            "item": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}
        }))
        .await?;
        self.send(serde_json::json!({"type": "response.create"})).await
    }

    async fn cancel_response(&mut self) -> Result<()> {
        self.send(serde_json::json!({"type": "response.cancel"})).await
    }

    async fn next_event(&mut self) -> Result<Option<DialogueEvent>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(Some(event));
            }
            if self.ended {
                return Ok(None);
            }
            match self.socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let event: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                        VoiceError::Serialization(format!("{}: {e}", self.backend_id))
                    })?;
                    self.translate(&event)?;
                }
                Some(Ok(Message::Close(_))) | None => {
                    self.ended = true;
                    self.pending.push_back(DialogueEvent::SessionEnded);
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    self.ended = true;
                    self.pending.push_back(DialogueEvent::BackendDegraded {
                        reason: e.to_string(),
                    });
                    self.pending.push_back(DialogueEvent::SessionEnded);
                }
            }
        }
    }

    async fn close(&mut self) -> Result<()> {
        if !self.ended {
            self.ended = true;
            let _ = self.socket.close(None).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_is_read_over_http_on_the_same_host_and_port() {
        assert_eq!(
            http_base_of("ws://node.example:8770/v1/realtime").unwrap(),
            "http://node.example:8770"
        );
        assert_eq!(
            http_base_of("wss://node.example/v1/realtime").unwrap(),
            "https://node.example"
        );
        assert!(http_base_of("http://node.example:8770").is_err());
    }

    #[test]
    fn a_control_url_leads_to_the_manifests_port_and_path() {
        let cap = serde_json::json!({"port": 8770, "path": "/v1/realtime"});
        assert_eq!(
            session_url("http://node.example:8769", &cap).as_deref(),
            Some("ws://node.example:8770/v1/realtime")
        );
        assert_eq!(
            session_url("https://node.example", &cap).as_deref(),
            Some("wss://node.example:8770/v1/realtime")
        );
        assert_eq!(
            session_url("http://node.example:8769", &serde_json::json!({})),
            None
        );
    }
}
