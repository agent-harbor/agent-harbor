// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IN2's read-only check against a live voice executor (Inference-Node.md IN2
//! verification: "read-only requests with fixture audio to the voice
//! executor's current endpoints, with voice-mgr's agreement").
//!
//! Ignored by default: it reaches real services, so it runs only when asked,
//! with the endpoints named in the environment:
//!
//! - `AH_VOICE_LIVE_STT_URL` (for example `http://<host>:8771`) and optional
//!   `AH_VOICE_LIVE_STT_MODEL`;
//! - `AH_VOICE_LIVE_TTS_URL` and optional `AH_VOICE_LIVE_TTS_VOICE`;
//! - `AH_VOICE_LIVE_KEY_ENV`, the variable holding a bearer key, if the
//!   endpoints need one.
//!
//! It sends the latency bench's fixture WAVs one at a time to speech-to-text
//! and one short sentence to text-to-speech, through the production
//! `openai-audio-http` backends. Nothing is played or stored: the speech is
//! only checked to be WAV audio of a plausible length. No load: requests are
//! sequential.

#![cfg(feature = "openai-audio-http")]

use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use ah_voice::backend::{AsrBackend, AsrOptions, AudioInput, TtsBackend, TtsOptions};
use ah_voice::config::VoiceBackendDefinition;
use ah_voice::http_backends::{OpenAiAudioAsrBackend, OpenAiAudioTtsBackend};

fn definition(id: &str, url: String, model: Option<String>) -> VoiceBackendDefinition {
    VoiceBackendDefinition {
        id: id.into(),
        kind: Some("openai-audio-http".into()),
        url: Some(url),
        model,
        api_key_env: std::env::var("AH_VOICE_LIVE_KEY_ENV").ok(),
        ..Default::default()
    }
}

#[tokio::test]
#[ignore = "reaches a live voice executor; run with the AH_VOICE_LIVE_* variables set"]
async fn fixture_audio_against_a_live_voice_executor() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../PoC/voice-mode/latency/tests/fixtures");

    if let Ok(url) = std::env::var("AH_VOICE_LIVE_STT_URL") {
        let asr = OpenAiAudioAsrBackend::from_backend_definition(&definition(
            "live-stt",
            url.clone(),
            std::env::var("AH_VOICE_LIVE_STT_MODEL").ok(),
        ))
        .unwrap();
        for name in ["say-hello", "say-sure", "say-fine", "say-thanks"] {
            let wav = std::fs::read(fixtures.join(format!("{name}.wav"))).unwrap();
            let started = Instant::now();
            let transcript = asr
                .transcribe(
                    AudioInput::wav(wav),
                    AsrOptions {
                        language: Some("en".into()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let _ = writeln!(
                std::io::stderr(),
                "stt {url} {name}: {:?} in {} ms",
                transcript.text,
                started.elapsed().as_millis()
            );
            assert!(
                !transcript.text.trim().is_empty(),
                "{name}: an empty transcript"
            );
        }
    }

    if let Ok(url) = std::env::var("AH_VOICE_LIVE_TTS_URL") {
        let mut def = definition("live-tts", url.clone(), Some("kokoro".into()));
        def.voice =
            Some(std::env::var("AH_VOICE_LIVE_TTS_VOICE").unwrap_or_else(|_| "af_heart".into()));
        let tts = OpenAiAudioTtsBackend::from_backend_definition(&def).unwrap();
        let started = Instant::now();
        let audio = tts
            .synthesize("Hello from the voice check.", TtsOptions::default())
            .await
            .unwrap();
        let _ = writeln!(
            std::io::stderr(),
            "tts {url}: {} ms of audio at {} Hz in {} ms (not played, not stored)",
            audio.duration_ms,
            audio.sample_rate_hz,
            started.elapsed().as_millis()
        );
        assert!(
            (300..10_000).contains(&audio.duration_ms),
            "implausible speech length {} ms",
            audio.duration_ms
        );
    }
}
