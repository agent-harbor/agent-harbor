// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-hosted server backends: speech-to-text and text-to-speech over an
//! OpenAI-compatible audio endpoint, by URL (Voice-Backend-System.md
//! § Self-Hosted Server Backends; Inference-Node.md § External inference
//! stacks).
//!
//! - ASR: `POST {url}/v1/audio/transcriptions`, multipart form with `file`,
//!   `model`, optional `language` and `prompt`, `response_format=verbose_json`
//!   (<https://platform.openai.com/docs/api-reference/audio/createTranscription>).
//!   A plain `{"text": …}` answer is accepted too.
//! - TTS: `POST {url}/v1/audio/speech`, JSON `{model, input, voice,
//!   response_format: "wav"}`, answered with WAV bytes
//!   (<https://platform.openai.com/docs/api-reference/audio/createSpeech>).
//!
//! Both send `Authorization: Bearer <key>` when a key is configured
//! (`api_key_env` or `api_key_file`), as an Agent Harbor inference node
//! reachable from the network requires (IN-AREQ9).
//!
//! **Capabilities come from configuration first** (IN-AREQ5): `languages`,
//! `voice` and `voices` set in the backend's entry are used as given. For
//! what configuration leaves unset, [`OpenAiAudioAsrBackend::discover`] and
//! [`OpenAiAudioTtsBackend::discover`] read the server's inference-node
//! manifest (`GET {url}/v1/node`, schema
//! `agent-harbor.inference-node.manifest.v1`) when the server has one; a
//! server without it (Speaches, LocalAI, a cloud endpoint) is used with its
//! configuration alone.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;

use crate::backend::{
    AsrBackend, AsrCapabilities, AsrOptions, AudioFormat, AudioInput, AudioOutput,
    BackendAvailability, TtsBackend, TtsCapabilities, TtsOptions,
};
use crate::config::VoiceBackendDefinition;
use crate::transcript::{Transcript, TranscriptSegment};
use crate::{Result, VoiceError};

pub use crate::OPENAI_AUDIO_HTTP_KIND;

/// The inference-node manifest schema these backends understand.
const MANIFEST_SCHEMA: &str = "agent-harbor.inference-node.manifest.v1";

/// Where a backend's key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeySource {
    None,
    Env(String),
    File(PathBuf),
}

impl KeySource {
    fn from_definition(def: &VoiceBackendDefinition) -> std::result::Result<Self, String> {
        match (&def.api_key_env, &def.api_key_file) {
            (Some(_), Some(_)) => Err("set api_key_env or api_key_file, not both".into()),
            (Some(var), None) => Ok(Self::Env(var.clone())),
            (None, Some(path)) => Ok(Self::File(path.clone())),
            (None, None) => Ok(Self::None),
        }
    }

    /// Reads the key at request time, so a rotated key file takes effect
    /// without a restart. A named source that is missing or empty is an
    /// error, never "no key".
    fn read(&self) -> Result<Option<String>> {
        let key = match self {
            Self::None => return Ok(None),
            Self::Env(var) => {
                std::env::var(var).map_err(|_| VoiceError::Config(format!("{var} is not set")))?
            }
            Self::File(path) => std::fs::read_to_string(path)
                .map_err(|e| VoiceError::Config(format!("cannot read {}: {e}", path.display())))?,
        };
        let key = key.trim().to_string();
        if key.is_empty() {
            return Err(VoiceError::Config("the configured API key is empty".into()));
        }
        Ok(Some(key))
    }
}

/// What both backends share: the server, its key and a client.
#[derive(Debug)]
struct Server {
    base: String,
    key: KeySource,
    client: reqwest::Client,
}

impl Server {
    fn from_definition(def: &VoiceBackendDefinition) -> std::result::Result<Self, String> {
        let url = def
            .url
            .as_deref()
            .ok_or_else(|| format!("a backend of kind {OPENAI_AUDIO_HTTP_KIND} needs `url`"))?;
        let parsed = url::Url::parse(url).map_err(|e| format!("url {url:?}: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("url {url:?} must be http or https"));
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base: url.trim_end_matches('/').to_string(),
            key: KeySource::from_definition(def)?,
            client,
        })
    }

    fn request(&self, builder: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        Ok(match self.key.read()? {
            Some(key) => builder.bearer_auth(key),
            None => builder,
        })
    }

    /// The manifest's entry for `capability`, if the server publishes one.
    async fn manifest_capability(&self, capability: &str) -> Option<serde_json::Value> {
        let req = self.request(self.client.get(format!("{}/v1/node", self.base))).ok()?;
        let manifest: serde_json::Value =
            req.send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
        if manifest["schema"] != MANIFEST_SCHEMA {
            return None;
        }
        manifest["capabilities"]
            .as_array()?
            .iter()
            .find(|c| c["capability"] == capability)
            .cloned()
    }
}

fn http_error(what: &str, e: impl std::fmt::Display) -> VoiceError {
    VoiceError::Transcription(format!("{what}: {e}"))
}

fn strings(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Speech-to-text over an OpenAI-compatible transcription endpoint.
#[derive(Debug)]
pub struct OpenAiAudioAsrBackend {
    id: String,
    server: Server,
    model: Option<String>,
    language: Option<String>,
    prompt: Option<String>,
    configured_languages: Vec<String>,
    discovered_languages: RwLock<Vec<String>>,
}

impl OpenAiAudioAsrBackend {
    /// Builds the backend from its configuration entry.
    pub fn from_backend_definition(
        def: &VoiceBackendDefinition,
    ) -> std::result::Result<Self, String> {
        Ok(Self {
            id: def.id.clone(),
            server: Server::from_definition(def)?,
            model: def.model.clone(),
            language: def.language.clone(),
            prompt: def.prompt.clone(),
            configured_languages: def.languages.clone(),
            discovered_languages: RwLock::new(Vec::new()),
        })
    }

    /// Fills what configuration left unset from the server's inference-node
    /// manifest, when it has one. Configuration always wins. Returns whether
    /// a manifest was found.
    pub async fn discover(&self) -> bool {
        let Some(cap) = self.server.manifest_capability("stt").await else {
            return false;
        };
        let languages = strings(&cap["limits"]["languages"]);
        if !languages.is_empty() && self.configured_languages.is_empty() {
            *self.discovered_languages.write().expect("not poisoned") = languages;
        }
        true
    }
}

#[derive(serde::Deserialize)]
struct TranscriptionResponse {
    text: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    segments: Vec<TranscriptionSegment>,
}

#[derive(serde::Deserialize)]
struct TranscriptionSegment {
    #[serde(default)]
    start: Option<f64>,
    #[serde(default)]
    end: Option<f64>,
    text: String,
}

fn seconds_to_ms(s: Option<f64>) -> Option<u64> {
    s.filter(|v| v.is_finite() && *v >= 0.0).map(|v| (v * 1000.0).round() as u64)
}

#[async_trait]
impl AsrBackend for OpenAiAudioAsrBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> AsrCapabilities {
        let languages = if self.configured_languages.is_empty() {
            self.discovered_languages.read().expect("not poisoned").clone()
        } else {
            self.configured_languages.clone()
        };
        AsrCapabilities {
            backend_id: self.id.clone(),
            languages,
            streaming: false,
            segment_timestamps: true,
            word_timestamps: false,
            confidence: false,
            requires_model: false,
            deterministic: false,
        }
    }

    fn availability(&self) -> BackendAvailability {
        // Checked without touching the network (the trait's contract); the
        // server's own health is the node's /health.
        match self.server.key.read() {
            Ok(_) => BackendAvailability::Available,
            Err(e) => BackendAvailability::Unavailable {
                reason: e.to_string(),
            },
        }
    }

    async fn transcribe(&self, input: AudioInput, options: AsrOptions) -> Result<Transcript> {
        let (mime, name) = match input.format {
            AudioFormat::Wav => ("audio/wav", "audio.wav"),
            other => {
                return Err(VoiceError::Transcription(format!(
                    "{}: send WAV audio; {other:?} is not supported over HTTP",
                    self.id
                )));
            }
        };
        let file = reqwest::multipart::Part::bytes(input.data)
            .file_name(name)
            .mime_str(mime)
            .map_err(|e| http_error(&self.id, e))?;
        let mut form = reqwest::multipart::Form::new()
            .part("file", file)
            .text("response_format", "verbose_json");
        if let Some(model) = &self.model {
            form = form.text("model", model.clone());
        }
        if let Some(language) = options.language.or_else(|| self.language.clone()) {
            form = form.text("language", language);
        }
        if let Some(prompt) = options.prompt.or_else(|| self.prompt.clone()) {
            form = form.text("prompt", prompt);
        }
        let url = format!("{}/v1/audio/transcriptions", self.server.base);
        let started = std::time::Instant::now();
        let response = self
            .server
            .request(self.server.client.post(&url).multipart(form))?
            .send()
            .await
            .map_err(|e| http_error(&url, e))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(VoiceError::Transcription(format!(
                "{url}: HTTP {status}: {}",
                body.trim()
            )));
        }
        let parsed: TranscriptionResponse =
            response.json().await.map_err(|e| http_error(&url, e))?;
        let mut transcript = Transcript::from_plain_text(self.id.clone(), parsed.text.trim());
        if !parsed.segments.is_empty() {
            transcript.segments = parsed
                .segments
                .into_iter()
                .map(|s| TranscriptSegment {
                    text: s.text.trim().to_string(),
                    start_ms: seconds_to_ms(s.start),
                    end_ms: seconds_to_ms(s.end),
                    language: None,
                    confidence: None,
                })
                .collect();
        }
        transcript.language = parsed.language;
        transcript.timing.processing_duration_ms = Some(started.elapsed().as_millis() as u64);
        Ok(transcript)
    }
}

/// Text-to-speech over an OpenAI-compatible speech endpoint.
#[derive(Debug)]
pub struct OpenAiAudioTtsBackend {
    id: String,
    server: Server,
    model: Option<String>,
    voice: Option<String>,
    configured_voices: Vec<String>,
    discovered_voices: RwLock<Vec<String>>,
}

impl OpenAiAudioTtsBackend {
    /// Builds the backend from its configuration entry.
    pub fn from_backend_definition(
        def: &VoiceBackendDefinition,
    ) -> std::result::Result<Self, String> {
        Ok(Self {
            id: def.id.clone(),
            server: Server::from_definition(def)?,
            model: def.model.clone(),
            voice: def.voice.clone(),
            configured_voices: def.voice_names.clone(),
            discovered_voices: RwLock::new(Vec::new()),
        })
    }

    /// Fills the voice list from the server's manifest when configuration
    /// leaves it unset. Returns whether a manifest was found.
    pub async fn discover(&self) -> bool {
        let Some(cap) = self.server.manifest_capability("tts").await else {
            return false;
        };
        let voices = strings(&cap["limits"]["voices"]);
        if !voices.is_empty() && self.configured_voices.is_empty() {
            *self.discovered_voices.write().expect("not poisoned") = voices;
        }
        true
    }
}

#[async_trait]
impl TtsBackend for OpenAiAudioTtsBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> TtsCapabilities {
        let mut voices = if self.configured_voices.is_empty() {
            self.discovered_voices.read().expect("not poisoned").clone()
        } else {
            self.configured_voices.clone()
        };
        if voices.is_empty() {
            voices.extend(self.voice.clone());
        }
        TtsCapabilities {
            backend_id: self.id.clone(),
            voices,
            output_formats: vec![AudioFormat::Wav],
            requires_model: false,
            deterministic: false,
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

    async fn synthesize(&self, text: &str, options: TtsOptions) -> Result<AudioOutput> {
        let voice = options.voice.or_else(|| self.voice.clone()).ok_or_else(|| {
            VoiceError::Config(format!("{}: no voice configured or requested", self.id))
        })?;
        let mut body = serde_json::json!({
            "input": text,
            "voice": voice,
            "response_format": "wav",
        });
        if let Some(model) = &self.model {
            body["model"] = serde_json::Value::String(model.clone());
        }
        let url = format!("{}/v1/audio/speech", self.server.base);
        let response = self
            .server
            .request(self.server.client.post(&url).json(&body))?
            .send()
            .await
            .map_err(|e| http_error(&url, e))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(VoiceError::Model(format!(
                "{url}: HTTP {status}: {}",
                body.trim()
            )));
        }
        let data = response.bytes().await.map_err(|e| http_error(&url, e))?.to_vec();
        // The format is the server's claim; the WAV header is the evidence.
        let reader = hound::WavReader::new(Cursor::new(&data))
            .map_err(|e| VoiceError::Model(format!("{url}: the answer is not WAV audio: {e}")))?;
        let spec = reader.spec();
        let frames = u64::from(reader.duration());
        let duration_ms = frames * 1000 / u64::from(spec.sample_rate.max(1));
        Ok(AudioOutput {
            data,
            format: AudioFormat::Wav,
            sample_rate_hz: spec.sample_rate,
            channels: spec.channels,
            duration_ms,
            backend_id: self.id.clone(),
        })
    }
}
