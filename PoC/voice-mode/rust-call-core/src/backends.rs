// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Backend assembly for the call core.
//!
//! The ASR and TTS backends come from `ah_voice`'s own config + registry, the
//! same way `ah-rest-server` builds a persistent-call pipeline
//! (`build_voice_call_pipeline`). Everything added here plugs into the core
//! through its public traits (`AsrBackend`, `TtsBackend`, `VadBackend`):
//!
//! - `Timed*` wrappers stamp per-turn timings and print live captions, because
//!   `VoiceCallSession::push_chunk` only returns its events after the whole
//!   turn (ASR, reply and TTS) has finished.
//! - `SileroVadBackend`: a neural VAD (sherpa-onnx Silero). The core ships a
//!   per-sample amplitude threshold VAD and an ONNX VAD stub that is not wired.
//! - `CachedKokoroTts`: Kokoro with the sherpa-onnx engine created once. The
//!   core's `SherpaOnnxTtsBackend` re-creates `OfflineTts` (reloads the model)
//!   on every `synthesize` call; `--tts kokoro-core` uses it unchanged.

use ah_voice::backend::{AsrOptions, TtsOptions};
use ah_voice::{
    AsrBackend, AsrCapabilities, AudioFormat, AudioInput, AudioOutput, AudioRecorder,
    BackendAvailability, Transcript, TtsBackend, TtsCapabilities, VadBackend, VadCapabilities,
    VadClosedSegment, VadOptions, VadSegment, VadSegmentEndReason, VadSegmentEvidence, VadStream,
    VadStreamChunk, VadStreamOutput, VoiceBackendRegistry, VoiceConfig, VoiceError,
};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const SAMPLE_RATE: u32 = 16_000;

/// Per-turn timestamps filled in by the wrappers as the turn progresses.
#[derive(Debug, Clone, Default)]
pub struct TurnTiming {
    /// Absolute input sample (16 kHz) where speech ended, per the VAD.
    pub speech_end_sample: usize,
    pub speech_ms: u64,
    pub segment_closed_at: Option<Instant>,
    pub asr_done_at: Option<Instant>,
    pub transcript: String,
    pub brain_called: bool,
    pub brain_first_token_at: Option<Instant>,
    pub brain_done_at: Option<Instant>,
    pub reply: String,
    pub tts_done_at: Option<Instant>,
    pub tts_audio_ms: u64,
}

pub type Timings = Arc<Mutex<Vec<TurnTiming>>>;

pub fn with_current<F: FnOnce(&mut TurnTiming)>(timings: &Timings, f: F) {
    let mut guard = timings.lock().unwrap();
    if guard.is_empty() {
        guard.push(TurnTiming::default());
    }
    f(guard.last_mut().unwrap());
}

// ---------------------------------------------------------------- config ---

pub struct BackendChoice {
    pub asr: Arc<dyn AsrBackend>,
    pub tts: Arc<dyn TtsBackend>,
    pub asr_label: String,
    pub tts_label: String,
    pub asr_load_ms: u128,
    pub tts_load_ms: u128,
}

/// Kokoro v1.0 in sherpa-onnx layout: `int8` (132 MB download) or `fp32`.
pub fn kokoro_paths(models_dir: &Path, variant: &str) -> (PathBuf, &'static str) {
    if variant == "int8" {
        (
            models_dir.join("kokoro-int8-multi-lang-v1_0"),
            "model.int8.onnx",
        )
    } else {
        (models_dir.join("kokoro-multi-lang-v1_0"), "model.onnx")
    }
}

/// Build ASR + TTS through `ah_voice::VoiceConfig` / `VoiceBackendRegistry`.
pub fn build_asr_tts(
    models_dir: &Path,
    whisper_dir: &Path,
    whisper_model: &str,
    tts: &str,
    voice: &str,
    kokoro_variant: &str,
) -> anyhow::Result<BackendChoice> {
    let (kokoro_dir, kokoro_file) = kokoro_paths(models_dir, kokoro_variant);
    let (tts_id, tts_backend_toml) = match tts {
        "say" | "say-core" => (
            "system-tts",
            "[[voice.backends.tts]]\nid = \"system-tts\"\n".to_string(),
        ),
        "kokoro" | "kokoro-core" => (
            "kokoro",
            format!(
                "[[voice.backends.tts]]\nid = \"kokoro\"\nmodel = \"{}\"\nvoice = \"{voice}\"\nnum_threads = 4\n",
                kokoro_dir.join(kokoro_file).display()
            ),
        ),
        other => anyhow::bail!("unknown --tts '{other}' (kokoro, kokoro-core, say, say-core)"),
    };
    let toml = format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"
default_tts = "{tts_id}"
default_vad = "threshold-vad"

[[voice.backends.asr]]
id = "whisper-local"
model = "{whisper_model}"
cache_dir = "{whisper_dir}"
language = "en"

{tts_backend_toml}
[[voice.backends.vad]]
id = "threshold-vad"
"#,
        whisper_dir = whisper_dir.display()
    );
    let config = VoiceConfig::from_toml_str(&toml)?;
    let t0 = Instant::now();
    // Loads Whisper (and verifies its SHA-256) — the registry builds eagerly.
    let registry = VoiceBackendRegistry::from_config(&config)?;
    let asr_load_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let asr = registry.asr("whisper-local").expect("asr registered");
    let core_tts = registry.tts(tts_id).expect("tts registered");
    if let BackendAvailability::Unavailable { reason } = core_tts.availability() {
        anyhow::bail!("TTS backend '{tts_id}' unavailable: {reason}");
    }
    let (tts, tts_label): (Arc<dyn TtsBackend>, String) = match tts {
        "kokoro" => (
            Arc::new(CachedKokoroTts::new(&kokoro_dir, kokoro_file, voice)?),
            format!("kokoro v1.0 {kokoro_variant} ({voice}), engine cached by this PoC"),
        ),
        "kokoro-core" => (
            core_tts,
            format!(
                "kokoro v1.0 {kokoro_variant} ({voice}) via ah_voice SherpaOnnxTtsBackend (reloads per turn)"
            ),
        ),
        "say-core" => (
            core_tts,
            "macOS say via ah_voice SystemTtsBackend".to_string(),
        ),
        _ => (
            Arc::new(SayTts),
            "macOS say (PoC wrapper; ah_voice SystemTtsBackend fails on this macOS, see README)"
                .to_string(),
        ),
    };
    let tts_load_ms = t1.elapsed().as_millis();
    Ok(BackendChoice {
        asr,
        tts,
        asr_load_ms,
        tts_load_ms,
        asr_label: format!("whisper.cpp {whisper_model} (ah_voice WhisperLocalProvider)"),
        tts_label,
    })
}

// ---------------------------------------------------------- timed ASR/TTS ---

pub struct TimedAsr {
    pub inner: Arc<dyn AsrBackend>,
    pub timings: Timings,
    pub captions: bool,
}

#[async_trait]
impl AsrBackend for TimedAsr {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn capabilities(&self) -> AsrCapabilities {
        self.inner.capabilities()
    }
    fn availability(&self) -> BackendAvailability {
        self.inner.availability()
    }
    async fn transcribe(
        &self,
        input: AudioInput,
        options: AsrOptions,
    ) -> ah_voice::Result<Transcript> {
        let result = self.inner.transcribe(input, options).await;
        let text = result.as_ref().map(|t| t.text.trim().to_string()).unwrap_or_default();
        with_current(&self.timings, |t| {
            t.asr_done_at = Some(Instant::now());
            t.transcript = text.clone();
        });
        if self.captions {
            println!("\x1b[1;36myou:\x1b[0m {text}");
        }
        result
    }
}

pub struct TimedTts {
    pub inner: Arc<dyn TtsBackend>,
    pub timings: Timings,
}

#[async_trait]
impl TtsBackend for TimedTts {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn capabilities(&self) -> TtsCapabilities {
        self.inner.capabilities()
    }
    fn availability(&self) -> BackendAvailability {
        self.inner.availability()
    }
    async fn synthesize(&self, text: &str, options: TtsOptions) -> ah_voice::Result<AudioOutput> {
        // An empty reply (ignored noise turn) still has to produce audio for
        // the core, which always synthesizes the responder's text.
        let output = if text.trim().is_empty() {
            silent_output(self.inner.id())
        } else {
            self.inner.synthesize(text, options).await?
        };
        with_current(&self.timings, |t| {
            t.tts_done_at = Some(Instant::now());
            t.tts_audio_ms = output.duration_ms;
        });
        Ok(output)
    }
}

fn silent_output(backend_id: &str) -> AudioOutput {
    AudioOutput {
        data: AudioRecorder::encode_wav(&[0.0; 160], SAMPLE_RATE).unwrap_or_default(),
        format: AudioFormat::Wav,
        sample_rate_hz: SAMPLE_RATE,
        channels: 1,
        duration_ms: 0,
        backend_id: backend_id.to_string(),
    }
}

// ------------------------------------------------------- cached Kokoro TTS ---

pub struct CachedKokoroTts {
    tts: sherpa_onnx::OfflineTts,
    sid: i32,
}

impl CachedKokoroTts {
    pub fn new(dir: &Path, model_file: &str, voice: &str) -> anyhow::Result<Self> {
        let s = |p: PathBuf| Some(p.to_string_lossy().into_owned());
        let mut config = sherpa_onnx::OfflineTtsConfig::default();
        config.model.provider = Some("cpu".into());
        config.model.num_threads = 4;
        config.model.kokoro = sherpa_onnx::OfflineTtsKokoroModelConfig {
            model: s(dir.join(model_file)),
            voices: s(dir.join("voices.bin")),
            tokens: s(dir.join("tokens.txt")),
            data_dir: s(dir.join("espeak-ng-data")),
            lexicon: s(dir.join("lexicon-us-en.txt")),
            lang: Some("en".into()),
            ..Default::default()
        };
        let tts = sherpa_onnx::OfflineTts::create(&config).ok_or_else(|| {
            anyhow::anyhow!("failed to create Kokoro engine from {}", dir.display())
        })?;
        Ok(Self {
            tts,
            sid: kokoro_sid(voice),
        })
    }
}

fn kokoro_sid(voice: &str) -> i32 {
    const VOICES: &[&str] = &[
        "af_alloy",
        "af_aoede",
        "af_bella",
        "af_heart",
        "af_jessica",
        "af_kore",
        "af_nicole",
        "af_nova",
        "af_river",
        "af_sarah",
        "af_sky",
        "am_adam",
        "am_echo",
        "am_eric",
        "am_fenrir",
        "am_liam",
        "am_michael",
        "am_onyx",
        "am_puck",
        "am_santa",
        "bf_alice",
        "bf_emma",
        "bf_isabella",
        "bf_lily",
        "bm_daniel",
        "bm_fable",
        "bm_george",
        "bm_lewis",
    ];
    VOICES.iter().position(|v| *v == voice).map(|i| i as i32).unwrap_or(3)
}

#[async_trait]
impl TtsBackend for CachedKokoroTts {
    fn id(&self) -> &str {
        "kokoro-cached"
    }
    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: "kokoro-cached".into(),
            voices: vec![],
            output_formats: vec![AudioFormat::Wav],
            requires_model: true,
            deterministic: false,
        }
    }
    async fn synthesize(&self, text: &str, _options: TtsOptions) -> ah_voice::Result<AudioOutput> {
        let config = sherpa_onnx::GenerationConfig {
            sid: self.sid,
            ..Default::default()
        };
        let audio = self
            .tts
            .generate_with_config(text, &config, None::<fn(&[f32], f32) -> bool>)
            .ok_or_else(|| VoiceError::Recording("Kokoro generated no audio".into()))?;
        let sr = audio.sample_rate().max(1) as u32;
        let samples = audio.samples();
        Ok(AudioOutput {
            data: AudioRecorder::encode_wav(samples, sr)?,
            format: AudioFormat::Wav,
            sample_rate_hz: sr,
            channels: 1,
            duration_ms: samples.len() as u64 * 1000 / sr as u64,
            backend_id: "kokoro-cached".into(),
        })
    }
}

// ------------------------------------------------------------- macOS say ---

/// `say` with an explicit data format. The core's `SystemTtsBackend` runs
/// `say --file-format=WAVE -o out.wav`, which macOS 26 rejects ("Opening
/// output file failed: fmt?") without `--data-format`.
pub struct SayTts;

#[async_trait]
impl TtsBackend for SayTts {
    fn id(&self) -> &str {
        "say-poc"
    }
    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: "say-poc".into(),
            voices: vec![],
            output_formats: vec![AudioFormat::Wav],
            requires_model: false,
            deterministic: true,
        }
    }
    async fn synthesize(&self, text: &str, _options: TtsOptions) -> ah_voice::Result<AudioOutput> {
        let path = std::env::temp_dir().join(format!("voice-call-say-{}.wav", std::process::id()));
        let status = tokio::process::Command::new("say")
            .args(["--file-format=WAVE", "--data-format=LEI16@22050", "-o"])
            .arg(&path)
            .arg(text)
            .status()
            .await?;
        if !status.success() {
            return Err(VoiceError::Recording(format!("say failed: {status}")));
        }
        let data = std::fs::read(&path)?;
        let _ = std::fs::remove_file(&path);
        let (samples, sr) = AudioRecorder::decode_wav(&data)?;
        Ok(AudioOutput {
            duration_ms: samples.len() as u64 * 1000 / sr as u64,
            data,
            format: AudioFormat::Wav,
            sample_rate_hz: sr,
            channels: 1,
            backend_id: "say-poc".into(),
        })
    }
}

// ------------------------------------------------------------ Silero VAD ---

#[derive(Clone)]
pub struct SileroVadBackend {
    pub model: PathBuf,
    pub threshold: f32,
    pub timings: Timings,
}

pub fn silero_detector(
    model: &Path,
    threshold: f32,
    min_silence_s: f32,
    min_speech_s: f32,
    max_speech_s: f32,
) -> anyhow::Result<sherpa_onnx::VoiceActivityDetector> {
    let config = sherpa_onnx::VadModelConfig {
        silero_vad: sherpa_onnx::SileroVadModelConfig {
            model: Some(model.to_string_lossy().into_owned()),
            threshold,
            min_silence_duration: min_silence_s,
            min_speech_duration: min_speech_s,
            window_size: 512,
            max_speech_duration: max_speech_s,
        },
        sample_rate: SAMPLE_RATE as i32,
        num_threads: 1,
        provider: Some("cpu".into()),
        ..Default::default()
    };
    sherpa_onnx::VoiceActivityDetector::create(&config, 60.0)
        .ok_or_else(|| anyhow::anyhow!("failed to create Silero VAD from {}", model.display()))
}

#[async_trait]
impl VadBackend for SileroVadBackend {
    fn id(&self) -> &str {
        "silero-vad"
    }
    fn capabilities(&self) -> VadCapabilities {
        VadCapabilities {
            backend_id: "silero-vad".into(),
            streaming: true,
            segment_timestamps: true,
            confidence: false,
            requires_model: true,
            deterministic: true,
        }
    }
    async fn detect(
        &self,
        _input: AudioInput,
        _options: VadOptions,
    ) -> ah_voice::Result<ah_voice::backend::VadResult> {
        Err(VoiceError::Model(
            "silero-vad PoC backend is streaming-only".into(),
        ))
    }
    fn start_stream(
        &self,
        sample_rate_hz: u32,
        options: VadOptions,
    ) -> ah_voice::Result<Box<dyn VadStream>> {
        if sample_rate_hz != SAMPLE_RATE {
            return Err(VoiceError::Recording(
                "silero-vad needs 16 kHz input".into(),
            ));
        }
        let vad = silero_detector(
            &self.model,
            self.threshold,
            options.silence_timeout_ms as f32 / 1000.0,
            options.min_speech_ms as f32 / 1000.0,
            options.max_segment_ms as f32 / 1000.0,
        )
        .map_err(|e| VoiceError::Model(e.to_string()))?;
        Ok(Box::new(SileroVadStream {
            vad,
            options,
            history: Vec::new(),
            history_start: 0,
            total: 0,
            expected_sequence: 0,
            timings: self.timings.clone(),
        }))
    }
}

struct SileroVadStream {
    vad: sherpa_onnx::VoiceActivityDetector,
    options: VadOptions,
    /// Recent input, used to add pre/post roll around Silero's segments.
    history: Vec<f32>,
    history_start: usize,
    total: usize,
    expected_sequence: u64,
    timings: Timings,
}

impl SileroVadStream {
    fn drain(&mut self, reason: VadSegmentEndReason) -> Vec<VadClosedSegment> {
        let mut out = Vec::new();
        while let Some(seg) = self.vad.front() {
            let start = seg.start().max(0) as usize;
            let n = seg.n().max(0) as usize;
            self.vad.pop();
            let pre = (self.options.pre_roll_ms as usize * SAMPLE_RATE as usize) / 1000;
            let post = (self.options.post_roll_ms as usize * SAMPLE_RATE as usize) / 1000;
            let a = start.saturating_sub(pre).max(self.history_start);
            let b = (start + n + post).min(self.total);
            let samples = self.history[a - self.history_start..b - self.history_start].to_vec();
            let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
            let speech_end = start + n;
            self.timings.lock().unwrap().push(TurnTiming {
                speech_end_sample: speech_end,
                speech_ms: (n as u64 * 1000) / SAMPLE_RATE as u64,
                segment_closed_at: Some(Instant::now()),
                ..Default::default()
            });
            out.push(VadClosedSegment {
                segment: VadSegment {
                    start_ms: start as u64 * 1000 / SAMPLE_RATE as u64,
                    end_ms: speech_end as u64 * 1000 / SAMPLE_RATE as u64,
                    confidence: None,
                },
                samples,
                sample_rate_hz: SAMPLE_RATE,
                audio_start_sample: a,
                audio_end_sample: b,
                speech_start_sample: start,
                speech_end_sample: speech_end,
                peak_amplitude: peak,
                reason,
                evidence: VadSegmentEvidence {
                    threshold: "silero".into(),
                    speech_samples: n,
                    pre_roll_samples: start - a,
                    post_roll_samples: b - speech_end,
                    trailing_silence_samples: 0,
                    min_speech_samples: 0,
                    silence_timeout_samples: 0,
                    max_segment_samples: 0,
                },
            });
        }
        // Keep ~30 s of history.
        let keep = 30 * SAMPLE_RATE as usize;
        if self.history.len() > keep * 2 {
            let cut = self.history.len() - keep;
            self.history.drain(..cut);
            self.history_start += cut;
        }
        out
    }
}

impl VadStream for SileroVadStream {
    fn push_chunk(&mut self, chunk: VadStreamChunk) -> ah_voice::Result<VadStreamOutput> {
        if chunk.sequence != self.expected_sequence {
            return Err(VoiceError::Recording(format!(
                "expected VAD chunk sequence {}, got {}",
                self.expected_sequence, chunk.sequence
            )));
        }
        self.expected_sequence += 1;
        self.history.extend_from_slice(&chunk.samples);
        self.total += chunk.samples.len();
        self.vad.accept_waveform(&chunk.samples);
        if chunk.end_of_input {
            self.vad.flush();
        }
        let closed = self.drain(if chunk.end_of_input {
            VadSegmentEndReason::EndOfInput
        } else {
            VadSegmentEndReason::SilenceTimeout
        });
        Ok(VadStreamOutput {
            backend_id: "silero-vad".into(),
            sequence: chunk.sequence,
            next_sequence: self.expected_sequence,
            open_segment: self.vad.detected(),
            closed_segments: closed,
            discarded_segments: vec![],
        })
    }

    fn finish(&mut self) -> ah_voice::Result<VadStreamOutput> {
        self.vad.flush();
        let closed = self.drain(VadSegmentEndReason::EndOfInput);
        Ok(VadStreamOutput {
            backend_id: "silero-vad".into(),
            sequence: self.expected_sequence,
            next_sequence: self.expected_sequence,
            open_segment: false,
            closed_segments: closed,
            discarded_segments: vec![],
        })
    }
}

// --------------------------------------------- recording wrapper for core VAD ---

/// Wraps the core threshold VAD so segment closes are timestamped too.
pub struct RecordingVad {
    pub inner: Arc<dyn VadBackend>,
    pub timings: Timings,
}

#[async_trait]
impl VadBackend for RecordingVad {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn capabilities(&self) -> VadCapabilities {
        self.inner.capabilities()
    }
    async fn detect(
        &self,
        input: AudioInput,
        options: VadOptions,
    ) -> ah_voice::Result<ah_voice::backend::VadResult> {
        self.inner.detect(input, options).await
    }
    fn start_stream(
        &self,
        sample_rate_hz: u32,
        options: VadOptions,
    ) -> ah_voice::Result<Box<dyn VadStream>> {
        Ok(Box::new(RecordingVadStream {
            inner: self.inner.start_stream(sample_rate_hz, options)?,
            timings: self.timings.clone(),
        }))
    }
}

struct RecordingVadStream {
    inner: Box<dyn VadStream>,
    timings: Timings,
}

impl RecordingVadStream {
    fn record(&self, out: &VadStreamOutput) {
        for seg in &out.closed_segments {
            self.timings.lock().unwrap().push(TurnTiming {
                speech_end_sample: seg.speech_end_sample,
                speech_ms: (seg.speech_end_sample - seg.speech_start_sample) as u64 * 1000
                    / seg.sample_rate_hz as u64,
                segment_closed_at: Some(Instant::now()),
                ..Default::default()
            });
        }
    }
}

impl VadStream for RecordingVadStream {
    fn push_chunk(&mut self, chunk: VadStreamChunk) -> ah_voice::Result<VadStreamOutput> {
        let out = self.inner.push_chunk(chunk)?;
        self.record(&out);
        Ok(out)
    }
    fn finish(&mut self) -> ah_voice::Result<VadStreamOutput> {
        let out = self.inner.finish()?;
        self.record(&out);
        Ok(out)
    }
}
