// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `realtime-ws` dialogue backend against a server speaking the talker's
//! Realtime-subset protocol (Voice-Backend-System.md; Inference-Node.md IN2).
//!
//! **Why a fixture server.** The talker needs its model and a GPU; what is
//! under test is the client's side of the protocol: the bearer key on the
//! upgrade, the events it sends for a spoken and a typed turn, the mapping of
//! the server's events to `DialogueEvent`s (base64 audio decoded), and
//! manifest discovery. The fixture is an axum WebSocket server on loopback
//! that answers as `PoC/voice-mode/talker/server.py` does for these events
//! and records what it received; the backend is the production code.

#![cfg(feature = "realtime-ws")]

use std::sync::{Arc, Mutex};

use ah_voice::backend::{DialogueBackend, DialogueEvent, DialogueSessionOptions};
use ah_voice::config::VoiceBackendDefinition;
use ah_voice::realtime_ws::RealtimeWsDialogueBackend;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;

const KEY: &str = "s3cret";
/// Two samples of PCM16: what the fixture "says".
const SPOKEN: [u8; 4] = [1, 0, 2, 0];

#[derive(Default)]
struct Seen {
    /// The `type` of every client event, in order.
    events: Vec<String>,
    /// The decoded bytes of every `input_audio_buffer.append`.
    audio_in: Vec<u8>,
    session_update: Option<serde_json::Value>,
    typed: Vec<String>,
    manifest_hits: usize,
}

type Shared = Arc<Mutex<Seen>>;

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {KEY}"))
}

async fn realtime(State(s): State<Shared>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| talk(socket, s))
}

async fn send(socket: &mut WebSocket, event: serde_json::Value) {
    socket.send(Message::Text(event.to_string().into())).await.unwrap();
}

/// Answers a response request as the talker does: transcript and audio
/// deltas, then their done events.
async fn respond(socket: &mut WebSocket) {
    let audio = base64::engine::general_purpose::STANDARD.encode(SPOKEN);
    send(socket, serde_json::json!({"type": "response.created"})).await;
    send(
        socket,
        serde_json::json!({"type": "response.audio_transcript.delta", "delta": "Hello"}),
    )
    .await;
    send(
        socket,
        serde_json::json!({"type": "response.audio.delta", "delta": audio}),
    )
    .await;
    send(
        socket,
        serde_json::json!({"type": "response.audio.delta", "delta": audio}),
    )
    .await;
    send(
        socket,
        serde_json::json!({"type": "x.talker.timing", "first_audio_ms": 120}),
    )
    .await;
    send(socket, serde_json::json!({"type": "response.audio.done"})).await;
    send(
        socket,
        serde_json::json!({"type": "response.audio_transcript.done", "transcript": "Hello there"}),
    )
    .await;
    send(socket, serde_json::json!({"type": "response.done"})).await;
}

async fn talk(mut socket: WebSocket, s: Shared) {
    send(
        &mut socket,
        serde_json::json!({"type": "session.created", "session": {}}),
    )
    .await;
    while let Some(Ok(frame)) = socket.recv().await {
        let Message::Text(text) = frame else { continue };
        let event: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
        let kind = event["type"].as_str().unwrap_or_default().to_string();
        {
            let mut seen = s.lock().unwrap();
            seen.events.push(kind.clone());
            match kind.as_str() {
                "input_audio_buffer.append" => {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(event["audio"].as_str().unwrap())
                        .unwrap();
                    seen.audio_in.extend(bytes);
                }
                "session.update" => seen.session_update = Some(event["session"].clone()),
                "conversation.item.create" => {
                    seen.typed
                        .push(event["item"]["content"][0]["text"].as_str().unwrap().to_string());
                }
                _ => {}
            }
        }
        if kind == "response.create" {
            respond(&mut socket).await;
        }
    }
}

async fn manifest(State(s): State<Shared>) -> Response {
    s.lock().unwrap().manifest_hits += 1;
    axum::Json(serde_json::json!({
        "schema": "agent-harbor.inference-node.manifest.v1",
        "capabilities": [{
            "capability": "dialogue",
            "protocol": "realtime-ws",
            "model": {"id": "minicpm-o-4.5"},
            "limits": {"context_tokens": 4000}
        }]
    }))
    .into_response()
}

async fn start() -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(Seen::default()));
    let app = axum::Router::new()
        .route("/v1/realtime", axum::routing::get(realtime))
        .route("/v1/node", axum::routing::get(manifest))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("ws://{addr}/v1/realtime"), state)
}

fn definition(url: &str, key_env: Option<&str>) -> VoiceBackendDefinition {
    VoiceBackendDefinition {
        id: "talker".into(),
        kind: Some("realtime-ws".into()),
        url: Some(url.into()),
        api_key_env: key_env.map(str::to_string),
        ..Default::default()
    }
}

async fn events_until_response_done(
    session: &mut Box<dyn ah_voice::backend::DialogueSession>,
) -> Vec<DialogueEvent> {
    let mut out = Vec::new();
    while let Some(event) = session.next_event().await.unwrap() {
        let last = matches!(event, DialogueEvent::AssistantTextFinal { .. });
        out.push(event);
        if last {
            break;
        }
    }
    out
}

/// A spoken turn and a typed turn over one session, with the key, session
/// options and manifest discovery.
#[tokio::test]
async fn a_spoken_and_a_typed_turn_map_to_dialogue_events() {
    let (url, seen) = start().await;
    // SAFETY: tests in this file do not read this variable concurrently.
    unsafe { std::env::set_var("AH_VOICE_REALTIME_TEST_KEY", KEY) };
    let backend = RealtimeWsDialogueBackend::from_backend_definition(&definition(
        &url,
        Some("AH_VOICE_REALTIME_TEST_KEY"),
    ))
    .unwrap();
    assert!(backend.availability().is_available());

    let mut session = backend
        .open_session(DialogueSessionOptions {
            instructions: Some("Be brief.".into()),
            voice: Some("calm".into()),
        })
        .await
        .unwrap();
    assert_eq!(
        seen.lock().unwrap().manifest_hits,
        1,
        "discovery ran on the first session"
    );
    assert_eq!(
        backend.capabilities().context_tokens,
        Some(4000),
        "filled from the manifest"
    );
    assert_eq!(backend.capabilities().sample_rate_hz, Some(24_000));

    assert_eq!(
        session.next_event().await.unwrap(),
        Some(DialogueEvent::SessionStarted {
            backend_id: "talker".into()
        })
    );

    session.push_audio(&[9, 0, 8, 0]).await.unwrap();
    session.commit_audio().await.unwrap();
    let events = events_until_response_done(&mut session).await;
    assert_eq!(
        events,
        vec![
            DialogueEvent::AssistantTextDelta {
                text: "Hello".into()
            },
            DialogueEvent::AssistantAudioStarted,
            DialogueEvent::AssistantAudioDelta {
                pcm16: SPOKEN.to_vec(),
                sample_rate_hz: 24_000
            },
            DialogueEvent::AssistantAudioDelta {
                pcm16: SPOKEN.to_vec(),
                sample_rate_hz: 24_000
            },
            DialogueEvent::AssistantAudioEnded { audio_ref: None },
            DialogueEvent::AssistantTextFinal {
                text: "Hello there".into()
            },
        ]
    );

    session.send_text("And in Bulgarian?").await.unwrap();
    let typed = events_until_response_done(&mut session).await;
    assert!(
        typed.contains(&DialogueEvent::AssistantAudioStarted),
        "a second response starts its audio again: {typed:?}"
    );
    session.close().await.unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.audio_in,
        vec![9, 0, 8, 0],
        "the user's audio arrives as sent"
    );
    assert_eq!(seen.typed, vec!["And in Bulgarian?"]);
    let update = seen.session_update.as_ref().expect("session.update sent");
    assert_eq!(update["instructions"], "Be brief.");
    assert_eq!(update["voice"], "calm");
    assert_eq!(
        seen.events,
        vec![
            "session.update",
            "input_audio_buffer.append",
            "input_audio_buffer.commit",
            "response.create",
            "conversation.item.create",
            "response.create",
        ]
    );
}

/// IN-AREQ9 from the client's side: without the key the server refuses the
/// upgrade, and the session does not open.
#[tokio::test]
async fn without_the_key_the_session_is_refused() {
    let (url, _) = start().await;
    let backend =
        RealtimeWsDialogueBackend::from_backend_definition(&definition(&url, None)).unwrap();
    let err = backend
        .open_session(DialogueSessionOptions::default())
        .await
        .err()
        .expect("refused");
    assert!(err.to_string().contains("401"), "{err}");
}

/// Configuration wins over the manifest (IN-AREQ5).
#[tokio::test]
async fn configured_context_wins_over_the_manifest() {
    let (url, _) = start().await;
    let mut def = definition(&url, None);
    def.context_tokens = Some(8000);
    let backend = RealtimeWsDialogueBackend::from_backend_definition(&def).unwrap();
    assert!(backend.discover().await);
    assert_eq!(backend.capabilities().context_tokens, Some(8000));
}

/// IN-AREQ5 (operator, 2026-12-07, (a)): a dialogue entry may name the node's
/// control URL (http or https). Discovery reads `/v1/node` there, and the
/// session opens on the port and path the manifest gives `dialogue`.
#[tokio::test]
async fn a_control_url_entry_opens_the_session_on_the_manifest_port_and_path() {
    let (engine_ws, seen) = start().await;
    let engine = url::Url::parse(&engine_ws).unwrap();
    let port = engine.port().unwrap();
    let control_app = axum::Router::new().route(
        "/v1/node",
        axum::routing::get(move || async move {
            axum::Json(serde_json::json!({
                "schema": "agent-harbor.inference-node.manifest.v1",
                "capabilities": [{
                    "capability": "dialogue",
                    "protocol": "realtime-ws",
                    "port": port,
                    "path": "/v1/realtime",
                    "limits": {}
                }]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, control_app).await.unwrap() });

    // SAFETY: tests in this file do not read this variable concurrently.
    unsafe { std::env::set_var("AH_VOICE_REALTIME_TEST_KEY", KEY) };
    let backend = RealtimeWsDialogueBackend::from_backend_definition(&definition(
        &control,
        Some("AH_VOICE_REALTIME_TEST_KEY"),
    ))
    .unwrap();
    let mut session = backend.open_session(DialogueSessionOptions::default()).await.unwrap();
    assert_eq!(
        session.next_event().await.unwrap(),
        Some(DialogueEvent::SessionStarted {
            backend_id: "talker".into()
        })
    );
    session.send_text("hi").await.unwrap();
    let _ = events_until_response_done(&mut session).await;
    session.close().await.unwrap();
    assert_eq!(
        seen.lock().unwrap().typed,
        vec!["hi"],
        "the session reached the engine"
    );
}

/// A control URL with no manifest cannot be reached: the error says so.
#[tokio::test]
async fn a_control_url_without_a_manifest_is_an_error() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, axum::Router::new()).await.unwrap() });
    let backend =
        RealtimeWsDialogueBackend::from_backend_definition(&definition(&control, None)).unwrap();
    let err = backend
        .open_session(DialogueSessionOptions::default())
        .await
        .err()
        .expect("no manifest");
    assert!(err.to_string().contains("/v1/node"), "{err}");
}
