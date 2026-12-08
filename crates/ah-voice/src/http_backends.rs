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
//!
//! Discovery runs once per backend, on its first request (or when
//! `discover` is called). Configuration wins wherever both are set, and each
//! disagreement — protocol, model, a language or voice list, any limit — is
//! logged once as a warning naming both values. A missing `model` is filled
//! from the manifest's `alias` only: the alias is the name the engine
//! answers to, while a catalog id need not be.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;

use crate::backend::{
    AsrBackend, AsrCapabilities, AsrOptions, AudioFormat, AudioInput, AudioOutput,
    BackendAvailability, TtsBackend, TtsCapabilities, TtsOptions,
};
use crate::config::{LimitValue, VoiceBackendDefinition};
use crate::transcript::{Transcript, TranscriptSegment};
use crate::{Result, VoiceError};

pub use crate::OPENAI_AUDIO_HTTP_KIND;

/// The inference-node manifest schema these backends understand.
const MANIFEST_SCHEMA: &str = "agent-harbor.inference-node.manifest.v1";

/// Where a backend's key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeySource {
    None,
    Env(String),
    File(PathBuf),
}

impl KeySource {
    pub(crate) fn from_definition(
        def: &VoiceBackendDefinition,
    ) -> std::result::Result<Self, String> {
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
    pub(crate) fn read(&self) -> Result<Option<String>> {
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
pub(crate) struct Server {
    pub(crate) base: String,
    pub(crate) key: KeySource,
    /// Where requests go when the configured URL is a node's control URL:
    /// the same scheme and host on the port the manifest gives the
    /// capability (IN-AREQ5). Unset, requests go to `base`.
    engine_base: RwLock<Option<String>>,
    client: reqwest::Client,
}

impl Server {
    pub(crate) fn from_definition(
        def: &VoiceBackendDefinition,
    ) -> std::result::Result<Self, String> {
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
            engine_base: RwLock::new(None),
        })
    }

    /// The base URL requests go to.
    pub(crate) fn endpoint(&self) -> String {
        self.engine_base
            .read()
            .expect("not poisoned")
            .clone()
            .unwrap_or_else(|| self.base.clone())
    }

    /// Points requests at `port` on the configured scheme and host, when the
    /// manifest found at the configured URL gives the capability a port
    /// other than the configured one (the configured URL is then the node's
    /// control URL).
    pub(crate) fn follow_manifest_port(&self, cap: &serde_json::Value) {
        let Some(port) = cap["port"].as_u64().and_then(|p| u16::try_from(p).ok()) else {
            return;
        };
        if let Some(engine) = with_port(&self.base, port) {
            if engine != self.base {
                *self.engine_base.write().expect("not poisoned") = Some(engine);
            }
        }
    }

    pub(crate) fn request(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder> {
        Ok(match self.key.read()? {
            Some(key) => builder.bearer_auth(key),
            None => builder,
        })
    }

    /// The manifest's entry for `capability`, if the server publishes one.
    pub(crate) async fn manifest_capability(&self, capability: &str) -> Option<serde_json::Value> {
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

/// The sample rate, channel count and frame count of a WAV answer.
///
/// A server that streams its WAV (Kokoro-FastAPI does by default) writes the
/// header before it knows the length, with a placeholder in the RIFF and
/// `data` chunk sizes. When the strict reader refuses the header, the RIFF
/// chunks are read directly
/// (<https://www.mmsp.ece.mcgill.ca/Documents/AudioFormats/WAVE/WAVE.html>):
/// the `data` chunk runs to the end of what was received, and both sizes are
/// rewritten in `data` to the true lengths, so the audio handed on is a
/// well-formed WAV.
fn wav_facts(data: &mut [u8]) -> std::result::Result<(u32, u16, u64), String> {
    if let Ok(reader) = hound::WavReader::new(Cursor::new(&*data)) {
        let spec = reader.spec();
        return Ok((
            spec.sample_rate,
            spec.channels,
            u64::from(reader.duration()),
        ));
    }
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("no RIFF/WAVE header".into());
    }
    let u16_at = |d: &[u8], i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
    let u32_at = |d: &[u8], i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let mut format: Option<(u16, u32, u16)> = None;
    let mut at = 12;
    while at + 8 <= data.len() {
        let id = &data[at..at + 4];
        let size = u32_at(data, at + 4) as usize;
        let body = at + 8;
        if id == b"fmt " {
            if body + 16 > data.len() {
                return Err("a truncated fmt chunk".into());
            }
            format = Some((
                u16_at(data, body + 2),
                u32_at(data, body + 4),
                u16_at(data, body + 12),
            ));
        } else if id == b"data" {
            let (channels, sample_rate, block_align) =
                format.ok_or("a data chunk before the fmt chunk")?;
            if block_align == 0 || sample_rate == 0 {
                return Err("a fmt chunk with no sample size or rate".into());
            }
            let received = data.len() - body;
            let length = if size > received { received } else { size };
            let length = length - length % usize::from(block_align);
            if size > received {
                let total = u32::try_from(data.len() - 8).map_err(|_| "a WAV over 4 GiB")?;
                let length32 = u32::try_from(length).map_err(|_| "a WAV over 4 GiB")?;
                data[4..8].copy_from_slice(&total.to_le_bytes());
                data[at + 4..at + 8].copy_from_slice(&length32.to_le_bytes());
            }
            return Ok((
                sample_rate,
                channels,
                (length / usize::from(block_align)) as u64,
            ));
        }
        // Chunks are padded to an even length.
        at = body.saturating_add(size).saturating_add(size % 2);
    }
    Err("no data chunk".into())
}

/// `base` with its port replaced by `port`.
pub(crate) fn with_port(base: &str, port: u16) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    url.set_port(Some(port)).ok()?;
    Some(url.as_str().trim_end_matches('/').to_string())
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

/// What configuration set that a manifest can also report (IN-AREQ5).
#[derive(Debug, Clone, Default)]
pub(crate) struct Configured {
    pub(crate) model: Option<String>,
    pub(crate) protocol: Option<String>,
    pub(crate) limits: BTreeMap<String, LimitValue>,
}

impl Configured {
    pub(crate) fn from_definition(def: &VoiceBackendDefinition) -> Self {
        Self {
            model: def.model.clone(),
            protocol: def.protocol.clone(),
            limits: def.limits.clone(),
        }
    }
}

/// One field on which configuration and a manifest disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Disagreement {
    field: String,
    configured: String,
    discovered: String,
}

impl Disagreement {
    fn new(
        field: impl Into<String>,
        configured: impl Into<String>,
        discovered: impl Into<String>,
    ) -> Self {
        Self {
            field: field.into(),
            configured: configured.into(),
            discovered: discovered.into(),
        }
    }

    /// Logs it. Discovery runs once per backend, so each disagreement is
    /// reported once (IN-AREQ5).
    pub(crate) fn warn(&self, backend: &str) {
        tracing::warn!(
            backend = %backend,
            field = %self.field,
            configured = %self.configured,
            discovered = %self.discovered,
            "configuration and the server's inference-node manifest disagree; using configuration (IN-AREQ5)"
        );
    }
}

/// Compares a manifest capability with configuration. Returns the model to
/// fill in when configuration has none (the manifest's alias), and every
/// disagreement.
pub(crate) fn reconcile(
    cap: &serde_json::Value,
    configured: &Configured,
    speaks: &str,
) -> (Option<String>, Vec<Disagreement>) {
    let mut found = Vec::new();
    if let Some(protocol) = cap["protocol"].as_str() {
        let expected = configured.protocol.as_deref().unwrap_or(speaks);
        if protocol != expected {
            found.push(Disagreement::new("protocol", expected, protocol));
        }
    }
    let alias = cap["model"]["alias"].as_str().filter(|a| !a.is_empty());
    let id = cap["model"]["id"].as_str();
    let filled = match &configured.model {
        Some(model) => {
            if let Some(named) = alias.or(id) {
                if Some(model.as_str()) != alias && Some(model.as_str()) != id {
                    found.push(Disagreement::new("model", model.as_str(), named));
                }
            }
            None
        }
        None => alias.map(str::to_string),
    };
    if let Some(limits) = cap["limits"].as_object() {
        for (key, value) in &configured.limits {
            if let Some(theirs) = limits.get(key) {
                let mine = value.to_json();
                if &mine != theirs {
                    found.push(Disagreement::new(
                        format!("limits.{key}"),
                        mine.to_string(),
                        theirs.to_string(),
                    ));
                }
            }
        }
    }
    (filled, found)
}

/// A configured list (languages or voices) against the manifest's; warns
/// when both are set and differ, and returns the discovered list when
/// configuration left it empty.
fn reconcile_list(
    field: &str,
    configured: &[String],
    discovered: Vec<String>,
    found: &mut Vec<Disagreement>,
) -> Vec<String> {
    if configured.is_empty() {
        return discovered;
    }
    if !discovered.is_empty() && configured != discovered.as_slice() {
        found.push(Disagreement::new(
            field,
            configured.join(","),
            discovered.join(","),
        ));
    }
    Vec::new()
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
    configured: Configured,
    discovered_model: RwLock<Option<String>>,
    discovery: tokio::sync::OnceCell<bool>,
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
            configured: Configured::from_definition(def),
            discovered_model: RwLock::new(None),
            discovery: tokio::sync::OnceCell::new(),
        })
    }

    /// Fills what configuration left unset from the server's inference-node
    /// manifest, when it has one, and warns once about each disagreement.
    /// Configuration always wins. Runs once; later calls return the first
    /// result. Returns whether a manifest was found.
    pub async fn discover(&self) -> bool {
        *self
            .discovery
            .get_or_init(|| async {
                let Some(cap) = self.server.manifest_capability("stt").await else {
                    return false;
                };
                self.server.follow_manifest_port(&cap);
                let (model, mut found) =
                    reconcile(&cap, &self.configured, "openai-audio-transcriptions");
                *self.discovered_model.write().expect("not poisoned") = model;
                let languages = reconcile_list(
                    "languages",
                    &self.configured_languages,
                    strings(&cap["limits"]["languages"]),
                    &mut found,
                );
                *self.discovered_languages.write().expect("not poisoned") = languages;
                for d in &found {
                    d.warn(&self.id);
                }
                true
            })
            .await
    }

    /// The model sent with each request: configured, else the manifest's alias.
    fn model(&self) -> Option<String> {
        self.model
            .clone()
            .or_else(|| self.discovered_model.read().expect("not poisoned").clone())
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
        self.discover().await;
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
        if let Some(model) = self.model() {
            form = form.text("model", model);
        }
        if let Some(language) = options.language.or_else(|| self.language.clone()) {
            form = form.text("language", language);
        }
        if let Some(prompt) = options.prompt.or_else(|| self.prompt.clone()) {
            form = form.text("prompt", prompt);
        }
        let url = format!("{}/v1/audio/transcriptions", self.server.endpoint());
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
    configured: Configured,
    discovered_model: RwLock<Option<String>>,
    discovery: tokio::sync::OnceCell<bool>,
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
            configured: Configured::from_definition(def),
            discovered_model: RwLock::new(None),
            discovery: tokio::sync::OnceCell::new(),
        })
    }

    /// Fills the voice list and model from the server's manifest when
    /// configuration leaves them unset, and warns once about each
    /// disagreement. Runs once. Returns whether a manifest was found.
    pub async fn discover(&self) -> bool {
        *self
            .discovery
            .get_or_init(|| async {
                let Some(cap) = self.server.manifest_capability("tts").await else {
                    return false;
                };
                self.server.follow_manifest_port(&cap);
                let (model, mut found) = reconcile(&cap, &self.configured, "openai-audio-speech");
                *self.discovered_model.write().expect("not poisoned") = model;
                let voices = reconcile_list(
                    "voices",
                    &self.configured_voices,
                    strings(&cap["limits"]["voices"]),
                    &mut found,
                );
                *self.discovered_voices.write().expect("not poisoned") = voices;
                for d in &found {
                    d.warn(&self.id);
                }
                true
            })
            .await
    }

    /// The model sent with each request: configured, else the manifest's alias.
    fn model(&self) -> Option<String> {
        self.model
            .clone()
            .or_else(|| self.discovered_model.read().expect("not poisoned").clone())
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
        self.discover().await;
        let voice = options.voice.or_else(|| self.voice.clone()).ok_or_else(|| {
            VoiceError::Config(format!("{}: no voice configured or requested", self.id))
        })?;
        let mut body = serde_json::json!({
            "input": text,
            "voice": voice,
            "response_format": "wav",
        });
        if let Some(model) = self.model() {
            body["model"] = serde_json::Value::String(model);
        }
        let url = format!("{}/v1/audio/speech", self.server.endpoint());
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
        let mut data = response.bytes().await.map_err(|e| http_error(&url, e))?.to_vec();
        // The format is the server's claim; the WAV header is the evidence.
        let (sample_rate, channels, frames) = wav_facts(&mut data)
            .map_err(|e| VoiceError::Model(format!("{url}: the answer is not WAV audio: {e}")))?;
        let duration_ms = frames * 1000 / u64::from(sample_rate.max(1));
        Ok(AudioOutput {
            data,
            format: AudioFormat::Wav,
            sample_rate_hz: sample_rate,
            channels,
            duration_ms,
            backend_id: self.id.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(
        model: Option<&str>,
        protocol: Option<&str>,
        limits: &[(&str, LimitValue)],
    ) -> Configured {
        Configured {
            model: model.map(str::to_string),
            protocol: protocol.map(str::to_string),
            limits: limits.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        }
    }

    fn cap() -> serde_json::Value {
        serde_json::json!({
            "capability": "tts",
            "protocol": "openai-audio-speech",
            "model": {"id": "kokoro-82m-v1.0", "alias": "kokoro"},
            "limits": {"slots": 4, "voices": ["af_heart"]}
        })
    }

    /// IN-AREQ5: unset configuration is filled from the manifest (the model
    /// from its alias); matching configuration raises no disagreement.
    #[test]
    fn agreement_raises_nothing_and_an_unset_model_takes_the_alias() {
        let (filled, found) =
            reconcile(&cap(), &configured(None, None, &[]), "openai-audio-speech");
        assert_eq!(filled.as_deref(), Some("kokoro"));
        assert!(found.is_empty(), "{found:?}");
        let both = configured(
            Some("kokoro-82m-v1.0"),
            Some("openai-audio-speech"),
            &[("slots", LimitValue::Int(4))],
        );
        let (filled, found) = reconcile(&cap(), &both, "openai-audio-speech");
        assert_eq!(filled, None, "configuration's model is kept");
        assert!(found.is_empty(), "{found:?}");
    }

    /// IN-AREQ5: each disagreement names the field and both values, and
    /// configuration's value is the one kept.
    #[test]
    fn each_disagreement_names_the_field_and_both_values() {
        let mine = configured(
            Some("piper"),
            Some("openai-audio-http"),
            &[("slots", LimitValue::Int(2))],
        );
        let (filled, found) = reconcile(&cap(), &mine, "openai-audio-speech");
        assert_eq!(filled, None);
        assert_eq!(
            found,
            vec![
                Disagreement::new("protocol", "openai-audio-http", "openai-audio-speech"),
                Disagreement::new("model", "piper", "kokoro"),
                Disagreement::new("limits.slots", "2", "4"),
            ]
        );
        let mut more = found.clone();
        let kept = reconcile_list(
            "voices",
            &["bf_emma".to_string()],
            vec!["af_heart".to_string()],
            &mut more,
        );
        assert!(kept.is_empty(), "configuration's list is kept");
        assert_eq!(
            more.last(),
            Some(&Disagreement::new("voices", "bf_emma", "af_heart"))
        );
    }

    /// A manifest whose protocol is not the one this backend speaks is a
    /// disagreement even when configuration names no protocol.
    #[test]
    fn a_foreign_protocol_is_reported_without_configuration() {
        let mut other = cap();
        other["protocol"] = "realtime-ws".into();
        let (_, found) = reconcile(&other, &configured(None, None, &[]), "openai-audio-speech");
        assert_eq!(
            found,
            vec![Disagreement::new(
                "protocol",
                "openai-audio-speech",
                "realtime-ws"
            )]
        );
    }
}
