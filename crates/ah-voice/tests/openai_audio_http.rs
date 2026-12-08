// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the self-hosted server backends
//! (`kind = "openai-audio-http"`; Voice-Backend-System.md § Self-Hosted
//! Server Backends; Inference-Node.md IN-AREQ5 and IN-AREQ9).
//!
//! **Why a fixture server.** These backends' contract is the OpenAI audio
//! API over HTTP, which an inference node, Speaches, LocalAI and cloud
//! endpoints all serve. A real model server would make the tests depend on
//! GPUs and gigabytes of weights, and could not show what the client sent.
//! So the server is a small axum app on loopback that records each request
//! (headers and body), answers transcriptions with `verbose_json`, speech
//! with WAV bytes written by `hound`, and optionally publishes an
//! inference-node manifest. The backends run their production code against
//! it over real HTTP.
#![cfg(feature = "openai-audio-http")]

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use ah_voice::backend::{AsrBackend, AsrOptions, AudioInput, TtsBackend, TtsOptions};
use ah_voice::config::{VoiceBackendDefinition, VoiceConfig};
use ah_voice::http_backends::{OpenAiAudioAsrBackend, OpenAiAudioTtsBackend};
use ah_voice::registry::VoiceBackendRegistry;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

#[derive(Default)]
struct Seen {
    requests: Vec<(String, Option<String>, Vec<u8>)>,
    manifest: Option<serde_json::Value>,
    manifest_hits: usize,
    speech_body: Option<Vec<u8>>,
}

type Shared = Arc<Mutex<Seen>>;

fn wav(seconds_x10: u32, rate: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::new(&mut out, spec).unwrap();
    for i in 0..(rate * seconds_x10 / 10) {
        w.write_sample(((i % 64) as i16) * 100).unwrap();
    }
    w.finalize().unwrap();
    out.into_inner()
}

fn record(state: &Shared, path: &str, headers: &HeaderMap, body: &Bytes) {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string);
    state.lock().unwrap().requests.push((path.to_string(), auth, body.to_vec()));
}

async fn transcriptions(State(s): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    record(&s, "/v1/audio/transcriptions", &headers, &body);
    axum::Json(serde_json::json!({
        "text": " hello from the node ",
        "language": "en",
        "segments": [{"start": 0.0, "end": 0.5, "text": " hello"}, {"start": 0.5, "end": 1.25, "text": " from the node"}]
    }))
    .into_response()
}

async fn speech(State(s): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    record(&s, "/v1/audio/speech", &headers, &body);
    let custom = s.lock().unwrap().speech_body.clone();
    let bytes = custom.unwrap_or_else(|| wav(15, 24_000));
    ([("content-type", "audio/wav")], bytes).into_response()
}

async fn manifest(State(s): State<Shared>) -> Response {
    let mut seen = s.lock().unwrap();
    seen.manifest_hits += 1;
    match seen.manifest.clone() {
        Some(m) => axum::Json(m).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn start(seen: Seen) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(seen));
    let app = axum::Router::new()
        .route(
            "/v1/audio/transcriptions",
            axum::routing::post(transcriptions),
        )
        .route("/v1/audio/speech", axum::routing::post(speech))
        .route("/v1/node", axum::routing::get(manifest))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, state)
}

fn definition(id: &str, url: &str) -> VoiceBackendDefinition {
    VoiceBackendDefinition {
        id: id.into(),
        kind: Some("openai-audio-http".into()),
        url: Some(url.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn transcription_sends_the_audio_model_language_and_key_and_reads_segments() {
    let (base, seen) = start(Seen::default()).await;
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "node-key\n").unwrap();
    let mut def = definition("gpu-stt", &base);
    def.model = Some("deepdml/faster-whisper-large-v3-turbo-ct2".into());
    def.language = Some("bg".into());
    def.api_key_file = Some(key.path().to_path_buf());
    let asr = OpenAiAudioAsrBackend::from_backend_definition(&def).unwrap();

    let t = asr
        .transcribe(AudioInput::wav(wav(10, 16_000)), AsrOptions::default())
        .await
        .unwrap();
    assert_eq!(t.text, "hello from the node");
    assert_eq!(t.segments.len(), 2);
    assert_eq!(t.segments[1].start_ms, Some(500));
    assert_eq!(t.segments[1].end_ms, Some(1250));
    assert_eq!(t.language.as_deref(), Some("en"));
    assert_eq!(t.backend_id, "gpu-stt");

    let seen = seen.lock().unwrap();
    let (path, auth, body) = &seen.requests[0];
    assert_eq!(path, "/v1/audio/transcriptions");
    assert_eq!(auth.as_deref(), Some("Bearer node-key"));
    let body = String::from_utf8_lossy(body);
    for want in [
        "name=\"file\"",
        "filename=\"audio.wav\"",
        "deepdml/faster-whisper-large-v3-turbo-ct2",
        "verbose_json",
        "name=\"language\"",
    ] {
        assert!(body.contains(want), "the form must carry {want:?}");
    }
    assert!(
        body.contains("\r\n\r\nbg\r\n"),
        "the configured language is sent"
    );
}

#[tokio::test]
async fn speech_returns_the_servers_wav_and_refuses_anything_else() {
    let (base, seen) = start(Seen::default()).await;
    let mut def = definition("gpu-tts", &base);
    def.voice = Some("af_heart".into());
    def.model = Some("kokoro".into());
    let tts = OpenAiAudioTtsBackend::from_backend_definition(&def).unwrap();

    let out = tts.synthesize("Hello.", TtsOptions::default()).await.unwrap();
    assert_eq!(out.sample_rate_hz, 24_000);
    assert_eq!(out.channels, 1);
    assert_eq!(out.duration_ms, 1500);
    let body: serde_json::Value =
        serde_json::from_slice(&seen.lock().unwrap().requests[0].2).unwrap();
    assert_eq!(body["voice"], "af_heart");
    assert_eq!(body["model"], "kokoro");
    assert_eq!(body["response_format"], "wav");
    assert_eq!(
        seen.lock().unwrap().requests[0].1,
        None,
        "no key configured, none sent"
    );

    seen.lock().unwrap().speech_body = Some(b"{\"error\":\"not audio\"}".to_vec());
    let err = tts.synthesize("Hello.", TtsOptions::default()).await.unwrap_err().to_string();
    assert!(err.contains("not WAV audio"), "{err}");
}

#[tokio::test]
async fn discovery_fills_only_what_configuration_leaves_unset() {
    let manifest = serde_json::json!({
        "schema": "agent-harbor.inference-node.manifest.v1",
        "capabilities": [
            {"capability": "stt", "limits": {"languages": ["en", "bg"]}},
            {"capability": "tts", "limits": {"voices": ["af_heart", "bf_emma"]}}
        ]
    });
    let (base, _) = start(Seen {
        manifest: Some(manifest),
        ..Default::default()
    })
    .await;

    let unset = OpenAiAudioAsrBackend::from_backend_definition(&definition("a", &base)).unwrap();
    assert!(unset.capabilities().languages.is_empty());
    assert!(unset.discover().await);
    assert_eq!(unset.capabilities().languages, vec!["en", "bg"]);

    let mut set = definition("b", &base);
    set.languages = vec!["de".into()];
    let configured = OpenAiAudioAsrBackend::from_backend_definition(&set).unwrap();
    assert!(configured.discover().await);
    assert_eq!(
        configured.capabilities().languages,
        vec!["de"],
        "configuration wins"
    );

    let tts = OpenAiAudioTtsBackend::from_backend_definition(&definition("c", &base)).unwrap();
    assert!(tts.discover().await);
    assert_eq!(tts.capabilities().voices, vec!["af_heart", "bf_emma"]);

    // A server with no manifest is used as configured.
    let (plain, _) = start(Seen::default()).await;
    let asr = OpenAiAudioAsrBackend::from_backend_definition(&definition("d", &plain)).unwrap();
    assert!(!asr.discover().await);
}

/// IN-AREQ5 in use: discovery runs by itself on the first request, once,
/// and an unset model is filled from the manifest's alias.
#[tokio::test]
async fn the_first_request_discovers_once_and_sends_the_manifest_alias() {
    let manifest = serde_json::json!({
        "schema": "agent-harbor.inference-node.manifest.v1",
        "capabilities": [{
            "capability": "tts",
            "protocol": "openai-audio-speech",
            "model": {"id": "kokoro-82m-v1.0", "alias": "kokoro"},
            "limits": {"voices": ["af_heart"]}
        }]
    });
    let (base, seen) = start(Seen {
        manifest: Some(manifest),
        ..Default::default()
    })
    .await;
    let mut def = definition("lazy", &base);
    def.voice = Some("af_heart".into());
    let tts = OpenAiAudioTtsBackend::from_backend_definition(&def).unwrap();
    assert_eq!(
        seen.lock().unwrap().manifest_hits,
        0,
        "nothing is fetched before the first request"
    );
    for _ in 0..2 {
        tts.synthesize("hello", TtsOptions::default()).await.unwrap();
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.manifest_hits, 1, "discovery runs once");
    let speech: Vec<_> = seen.requests.iter().filter(|r| r.0 == "/v1/audio/speech").collect();
    assert_eq!(speech.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(&speech[0].2).unwrap();
    assert_eq!(
        body["model"], "kokoro",
        "the unset model is the manifest's alias"
    );
    assert_eq!(tts.capabilities().voices, vec!["af_heart"]);
}

#[test]
fn a_missing_key_makes_the_backend_unavailable_not_keyless() {
    let mut def = definition("e", "http://127.0.0.1:9");
    def.api_key_env = Some("AH_VOICE_TEST_KEY_THAT_IS_NOT_SET".into());
    let asr = OpenAiAudioAsrBackend::from_backend_definition(&def).unwrap();
    assert!(!asr.availability().is_available());
}

#[test]
fn the_registry_builds_server_backends_by_kind_and_refuses_one_without_a_url() {
    let config = VoiceConfig::from_toml_str(
        r#"
[voice.pipeline]
default_asr = "gpu-stt"
default_tts = "gpu-tts"

[[voice.backends.asr]]
id = "gpu-stt"
kind = "openai-audio-http"
url = "http://127.0.0.1:8771"

[[voice.backends.tts]]
id = "gpu-tts"
kind = "openai-audio-http"
url = "http://127.0.0.1:8772"
voice = "af_heart"
"#,
    )
    .unwrap();
    let registry = VoiceBackendRegistry::from_config(&config).unwrap();
    assert!(registry.asr("gpu-stt").is_some());
    assert!(registry.tts("gpu-tts").is_some());

    let no_url = VoiceConfig::from_toml_str(
        "[voice.pipeline]\ndefault_asr = \"x\"\n[[voice.backends.asr]]\nid = \"x\"\nkind = \"openai-audio-http\"\n",
    )
    .unwrap();
    let err = VoiceBackendRegistry::from_config(&no_url)
        .err()
        .expect("no url must be refused")
        .to_string();
    assert!(err.contains("needs `url`"), "{err}");
}

/// IN-AREQ5 (operator, 2026-12-07, (a)): an entry may name the node's control
/// URL. Discovery reads `/v1/node` there and the requests go to the port the
/// manifest gives the capability, not to the control port.
#[tokio::test]
async fn a_control_url_entry_reaches_the_engine_on_the_manifest_port() {
    // The engine: answers the audio requests, serves no manifest.
    let (engine, engine_seen) = start(Seen::default()).await;
    let engine_port: u16 = engine.rsplit(':').next().unwrap().parse().unwrap();
    // The control port: serves only the manifest pointing at the engine.
    let manifest = serde_json::json!({
        "schema": "agent-harbor.inference-node.manifest.v1",
        "capabilities": [
            {"capability": "stt", "protocol": "openai-audio-transcriptions", "port": engine_port, "path": "/v1", "limits": {}},
            {"capability": "tts", "protocol": "openai-audio-speech", "port": engine_port, "path": "/v1", "limits": {}}
        ]
    });
    let control_state: Shared = Arc::new(Mutex::new(Seen {
        manifest: Some(manifest),
        ..Default::default()
    }));
    let control_app = axum::Router::new()
        .route("/v1/node", axum::routing::get(self::manifest))
        .with_state(control_state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, control_app).await.unwrap() });

    let asr = OpenAiAudioAsrBackend::from_backend_definition(&definition("via-control", &control))
        .unwrap();
    let wav = wav(5, 16_000);
    asr.transcribe(AudioInput::wav(wav), AsrOptions::default()).await.unwrap();
    let mut def = definition("tts-via-control", &control);
    def.voice = Some("af_heart".into());
    let tts = OpenAiAudioTtsBackend::from_backend_definition(&def).unwrap();
    tts.synthesize("hello", TtsOptions::default()).await.unwrap();

    let seen = engine_seen.lock().unwrap();
    let paths: Vec<&str> = seen.requests.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        paths,
        vec!["/v1/audio/transcriptions", "/v1/audio/speech"],
        "both requests reached the engine"
    );
    assert!(
        control_state.lock().unwrap().requests.is_empty(),
        "nothing but the manifest went to the control port"
    );
}

/// A server that streams its WAV (Kokoro-FastAPI does by default) cannot know
/// the data length when it writes the header, so it writes a placeholder
/// (0xFFFFFFFF here). The client takes the length from the bytes it received.
/// Found by IN2's live check against the voice executor on 2026-12-07.
#[tokio::test]
async fn a_streamed_wav_with_a_placeholder_length_is_accepted() {
    let mut streamed = wav(15, 24_000);
    // RIFF chunk size at 4..8 and the data chunk size at 40..44 (the canonical
    // 44-byte header hound writes).
    streamed[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    streamed[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    let (base, _) = start(Seen {
        speech_body: Some(streamed),
        ..Default::default()
    })
    .await;
    let mut def = definition("streamed", &base);
    def.voice = Some("af_heart".into());
    let tts = OpenAiAudioTtsBackend::from_backend_definition(&def).unwrap();
    let out = tts.synthesize("Hello.", TtsOptions::default()).await.unwrap();
    assert_eq!(out.sample_rate_hz, 24_000);
    assert_eq!(out.channels, 1);
    assert_eq!(
        out.duration_ms, 1500,
        "the length comes from the received bytes"
    );
}
