// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repeatable benchmark harness for local voice backends.

use crate::backend::{
    AsrBackend, AsrOptions, AudioInput, BackendAvailability, TtsBackend, TtsOptions, VadBackend,
    VadOptions, VoiceCorrectionOptions, VoicePipeline, VoicePipelineOptions,
};
use crate::config::{VoiceBackendDefinition, VoiceConfig};
use crate::correction::DomainErrorCorrector;
use crate::fixtures::{
    FIXTURE_ASR_ID, FIXTURE_TTS_ID, FIXTURE_VAD_ID, FixtureAsrBackend, FixtureTtsBackend,
    FixtureVadBackend,
};
use crate::metrics::{
    DomainTermRecoveryMetrics, ErrorRateMetrics, LatencyMetrics, character_error_rate,
    domain_term_recovery, latency_metrics, word_error_rate,
};
use crate::pipeline::BackendVoicePipeline;
use crate::recorder::AudioRecorder;
use crate::sherpa_onnx_offline::{
    SherpaOnnxOfflineTransducerAsrBackend, is_sherpa_onnx_offline_transducer_asr_id,
};
use crate::sherpa_onnx_streaming::{
    SherpaOnnxStreamingAsrBackend, is_sherpa_onnx_streaming_asr_id,
};
use crate::sherpa_onnx_tts::{SherpaOnnxTtsBackend, is_sherpa_onnx_tts_id};
use crate::tts::{PIPER_TTS_ID, PiperTtsBackend, SYSTEM_TTS_ID, SystemTtsBackend};
use crate::vad::{ONNX_VAD_ID, OnnxVadBackend, THRESHOLD_VAD_ID, ThresholdVadBackend};
use crate::whisper_local::{WHISPER_LOCAL_BACKEND_ID, WhisperLocalOptions, WhisperLocalProvider};
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

const DEFAULT_SAMPLE_RATE_HZ: u32 = 16_000;

/// Benchmark suites supported by `ah voice bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceBenchmarkSuite {
    Asr,
    Tts,
    Vad,
    Pipeline,
}

impl VoiceBenchmarkSuite {
    fn as_str(self) -> &'static str {
        match self {
            Self::Asr => "asr",
            Self::Tts => "tts",
            Self::Vad => "vad",
            Self::Pipeline => "pipeline",
        }
    }
}

impl fmt::Display for VoiceBenchmarkSuite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for VoiceBenchmarkSuite {
    type Err = VoiceError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "asr" => Ok(Self::Asr),
            "tts" => Ok(Self::Tts),
            "vad" => Ok(Self::Vad),
            "pipeline" | "full-pipeline" | "full_pipeline" => Ok(Self::Pipeline),
            other => Err(VoiceError::Config(format!(
                "unsupported voice benchmark suite '{other}'"
            ))),
        }
    }
}

/// One benchmark utterance/reference pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceBenchmarkCase {
    pub id: String,
    pub text: String,
}

/// Parsed benchmark configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceBenchmarkConfig {
    pub config_id: String,
    pub sample_rate_hz: u32,
    pub suites: Vec<VoiceBenchmarkSuite>,
    pub domain_terms: Vec<String>,
    pub cases: Vec<VoiceBenchmarkCase>,
}

impl Default for VoiceBenchmarkConfig {
    fn default() -> Self {
        Self {
            config_id: "voice-local-backends-l8-default".to_string(),
            sample_rate_hz: DEFAULT_SAMPLE_RATE_HZ,
            suites: vec![
                VoiceBenchmarkSuite::Asr,
                VoiceBenchmarkSuite::Tts,
                VoiceBenchmarkSuite::Vad,
                VoiceBenchmarkSuite::Pipeline,
            ],
            domain_terms: vec![
                "AgentHarborFS".to_string(),
                "ACP".to_string(),
                "MCP".to_string(),
                "Slint".to_string(),
                "ZFS".to_string(),
                "WebUI".to_string(),
            ],
            cases: vec![VoiceBenchmarkCase {
                id: "fixture-transcript".to_string(),
                text: "fixture transcript".to_string(),
            }],
        }
    }
}

impl VoiceBenchmarkConfig {
    /// Parse `[voice.bench]` configuration from the same TOML document used for
    /// voice backend config. Missing benchmark config falls back to deterministic
    /// fixture-safe defaults.
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let root: RawBenchRoot =
            toml::from_str(input).map_err(|err| VoiceError::Config(err.to_string()))?;
        let Some(raw) = root.voice.and_then(|voice| voice.bench) else {
            return Ok(Self::default());
        };
        raw.into_config()
    }

    /// Serialize this benchmark config as stable pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|err| VoiceError::Serialization(format!("benchmark config JSON: {err}")))
    }

    fn validate(&self) -> Result<()> {
        if self.config_id.trim().is_empty() {
            return Err(VoiceError::Config(
                "voice benchmark config_id must not be empty".to_string(),
            ));
        }
        if self.sample_rate_hz == 0 {
            return Err(VoiceError::Config(
                "voice benchmark sample_rate_hz must be non-zero".to_string(),
            ));
        }
        if self.suites.is_empty() {
            return Err(VoiceError::Config(
                "voice benchmark suites must not be empty".to_string(),
            ));
        }
        if self.cases.is_empty() {
            return Err(VoiceError::Config(
                "voice benchmark cases must not be empty".to_string(),
            ));
        }

        let mut ids = BTreeSet::new();
        for case in &self.cases {
            if !is_safe_id(&case.id) {
                return Err(VoiceError::Config(format!(
                    "voice benchmark case id '{}' must contain only ASCII letters, digits, '-' or '_'",
                    case.id
                )));
            }
            if case.text.trim().is_empty() {
                return Err(VoiceError::Config(format!(
                    "voice benchmark case '{}' text must not be empty",
                    case.id
                )));
            }
            if !ids.insert(case.id.clone()) {
                return Err(VoiceError::Config(format!(
                    "duplicate voice benchmark case id '{}'",
                    case.id
                )));
            }
        }
        Ok(())
    }
}

/// Measurement policy for volatile fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkMeasurementMode {
    /// Use deterministic measurements when all configured backends are
    /// deterministic fixture-style backends; otherwise use system measurements.
    Auto,
    /// Preserve live elapsed time and process resource snapshots.
    System,
    /// Emit stable synthetic measurements for golden reports and committed
    /// fixture artifacts.
    Deterministic,
}

/// Benchmark runner options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceBenchmarkOptions {
    pub measurement_mode: BenchmarkMeasurementMode,
}

impl Default for VoiceBenchmarkOptions {
    fn default() -> Self {
        Self {
            measurement_mode: BenchmarkMeasurementMode::Auto,
        }
    }
}

/// One process resource snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkResourceSnapshot {
    pub rss_bytes: Option<u64>,
    pub cpu_user_ms: Option<u64>,
    pub cpu_system_ms: Option<u64>,
    pub threads: Option<u64>,
    pub file_descriptors: Option<u64>,
}

/// Delta between two process resource snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkResourceDelta {
    pub rss_bytes: Option<i64>,
    pub cpu_user_ms: Option<i64>,
    pub cpu_system_ms: Option<i64>,
    pub threads: Option<i64>,
    pub file_descriptors: Option<i64>,
}

/// Resource evidence attached to one benchmark run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkResourceReport {
    pub before: BenchmarkResourceSnapshot,
    pub after: BenchmarkResourceSnapshot,
    pub delta: BenchmarkResourceDelta,
}

/// Resource sampler used by benchmarks. Tests can inject fixed snapshots.
pub trait BenchmarkResourceSampler {
    fn snapshot(&self) -> BenchmarkResourceSnapshot;
}

/// Live process resource sampler.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemBenchmarkResourceSampler;

impl BenchmarkResourceSampler for SystemBenchmarkResourceSampler {
    fn snapshot(&self) -> BenchmarkResourceSnapshot {
        system_resource_snapshot()
    }
}

/// Fixed sampler for golden tests.
#[derive(Debug, Clone)]
pub struct FixedBenchmarkResourceSampler {
    snapshot: BenchmarkResourceSnapshot,
}

impl FixedBenchmarkResourceSampler {
    pub fn new(snapshot: BenchmarkResourceSnapshot) -> Self {
        Self { snapshot }
    }

    pub fn deterministic() -> Self {
        Self::new(BenchmarkResourceSnapshot {
            rss_bytes: Some(1_000_000),
            cpu_user_ms: Some(20),
            cpu_system_ms: Some(5),
            threads: Some(3),
            file_descriptors: Some(7),
        })
    }
}

impl BenchmarkResourceSampler for FixedBenchmarkResourceSampler {
    fn snapshot(&self) -> BenchmarkResourceSnapshot {
        self.snapshot.clone()
    }
}

/// One benchmark run row in JSON and Markdown reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceBenchmarkRunReport {
    pub suite: VoiceBenchmarkSuite,
    pub backend_id: String,
    pub case_id: String,
    pub availability: BackendAvailability,
    pub resources: BenchmarkResourceReport,
    pub latency: Option<LatencyMetrics>,
    pub wer: Option<ErrorRateMetrics>,
    pub cer: Option<ErrorRateMetrics>,
    pub domain_recovery: Option<DomainTermRecoveryMetrics>,
    pub tts_rtf: Option<f64>,
    pub vad_speech_detected: Option<bool>,
    pub error: Option<String>,
}

/// Complete benchmark report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceBenchmarkReport {
    pub schema_version: u32,
    pub config_id: String,
    pub measurement_mode: BenchmarkMeasurementMode,
    pub sample_rate_hz: u32,
    pub suites: Vec<VoiceBenchmarkSuite>,
    pub cases: Vec<VoiceBenchmarkCase>,
    pub domain_terms: Vec<String>,
    pub runs: Vec<VoiceBenchmarkRunReport>,
}

impl VoiceBenchmarkReport {
    /// Serialize as stable pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|err| VoiceError::Serialization(format!("benchmark report JSON: {err}")))
    }

    /// Write stable JSON and Markdown benchmark artifacts.
    pub fn write_artifacts(&self, json_path: &Path, markdown_path: &Path) -> Result<()> {
        if let Some(parent) = json_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(parent) = markdown_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(json_path, self.to_json_pretty()?)?;
        std::fs::write(markdown_path, self.to_markdown())?;
        Ok(())
    }

    /// Render a compact deterministic Markdown summary.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Voice Benchmark Report\n\n");
        out.push_str(&format!("- Config: `{}`\n", self.config_id));
        out.push_str(&format!(
            "- Measurement mode: `{:?}`\n",
            self.measurement_mode
        ));
        out.push_str(&format!("- Sample rate: `{}` Hz\n", self.sample_rate_hz));
        out.push_str(&format!("- Runs: `{}`\n\n", self.runs.len()));
        out.push_str("| Suite | Backend | Case | Availability | Latency RTF | WER | CER | Domain Recall | TTS RTF | VAD Speech | RSS Δ | CPU Δ ms | Threads Δ | FD Δ |\n");
        out.push_str("| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |\n");
        for run in &self.runs {
            out.push_str(&format!(
                "| {} | `{}` | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                run.suite,
                run.backend_id,
                run.case_id,
                availability_label(&run.availability),
                format_optional_f64(
                    run.latency.as_ref().and_then(|latency| latency.real_time_factor)
                ),
                format_optional_f64(run.wer.as_ref().map(|metrics| metrics.rate)),
                format_optional_f64(run.cer.as_ref().map(|metrics| metrics.rate)),
                format_optional_f64(
                    run.domain_recovery.as_ref().map(|metrics| metrics.corrected_recall)
                ),
                format_optional_f64(run.tts_rtf),
                run.vad_speech_detected
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                format_optional_i64(run.resources.delta.rss_bytes),
                format_optional_i64(
                    run.resources
                        .delta
                        .cpu_user_ms
                        .zip(run.resources.delta.cpu_system_ms)
                        .map(|(user, system)| user + system)
                ),
                format_optional_i64(run.resources.delta.threads),
                format_optional_i64(run.resources.delta.file_descriptors),
            ));
        }
        out
    }
}

/// Run voice benchmarks using the system resource sampler.
pub async fn run_voice_benchmark(
    voice_config: &VoiceConfig,
    benchmark_config: &VoiceBenchmarkConfig,
    options: VoiceBenchmarkOptions,
) -> Result<VoiceBenchmarkReport> {
    let measurement_mode = resolve_measurement_mode(voice_config, options.measurement_mode);
    if measurement_mode == BenchmarkMeasurementMode::Deterministic {
        run_voice_benchmark_with_sampler(
            voice_config,
            benchmark_config,
            VoiceBenchmarkOptions { measurement_mode },
            &FixedBenchmarkResourceSampler::deterministic(),
        )
        .await
    } else {
        run_voice_benchmark_with_sampler(
            voice_config,
            benchmark_config,
            VoiceBenchmarkOptions { measurement_mode },
            &SystemBenchmarkResourceSampler,
        )
        .await
    }
}

/// Run voice benchmarks with an injected resource sampler.
pub async fn run_voice_benchmark_with_sampler(
    voice_config: &VoiceConfig,
    benchmark_config: &VoiceBenchmarkConfig,
    options: VoiceBenchmarkOptions,
    sampler: &dyn BenchmarkResourceSampler,
) -> Result<VoiceBenchmarkReport> {
    benchmark_config.validate()?;
    let measurement_mode = resolve_measurement_mode(voice_config, options.measurement_mode);
    let mut runs = Vec::new();

    if benchmark_config.suites.contains(&VoiceBenchmarkSuite::Asr) {
        let targets = build_asr_targets(&voice_config.backends.asr);
        for target in targets {
            for case in &benchmark_config.cases {
                runs.push(
                    run_asr_target(
                        target.clone(),
                        case,
                        benchmark_config,
                        measurement_mode,
                        sampler,
                    )
                    .await,
                );
            }
        }
    }

    if benchmark_config.suites.contains(&VoiceBenchmarkSuite::Tts) {
        let targets = build_tts_targets(&voice_config.backends.tts);
        for target in targets {
            for case in &benchmark_config.cases {
                runs.push(
                    run_tts_target(
                        target.clone(),
                        case,
                        benchmark_config,
                        measurement_mode,
                        sampler,
                    )
                    .await,
                );
            }
        }
    }

    if benchmark_config.suites.contains(&VoiceBenchmarkSuite::Vad) {
        let targets = build_vad_targets(&voice_config.backends.vad);
        for target in targets {
            for case in &benchmark_config.cases {
                runs.push(
                    run_vad_target(
                        target.clone(),
                        case,
                        benchmark_config,
                        measurement_mode,
                        sampler,
                    )
                    .await,
                );
            }
        }
    }

    if benchmark_config.suites.contains(&VoiceBenchmarkSuite::Pipeline) {
        for case in &benchmark_config.cases {
            runs.push(
                run_pipeline_target(
                    voice_config,
                    case,
                    benchmark_config,
                    measurement_mode,
                    sampler,
                )
                .await,
            );
        }
    }

    Ok(VoiceBenchmarkReport {
        schema_version: 1,
        config_id: benchmark_config.config_id.clone(),
        measurement_mode,
        sample_rate_hz: benchmark_config.sample_rate_hz,
        suites: benchmark_config.suites.clone(),
        cases: benchmark_config.cases.clone(),
        domain_terms: benchmark_config.domain_terms.clone(),
        runs,
    })
}

#[derive(Clone)]
enum AsrTarget {
    Available(Arc<dyn AsrBackend>),
    Unavailable { backend_id: String, reason: String },
}

#[derive(Clone)]
enum TtsTarget {
    Available(Arc<dyn TtsBackend>),
    Unavailable { backend_id: String, reason: String },
}

#[derive(Clone)]
enum VadTarget {
    Available(Arc<dyn VadBackend>),
    Unavailable { backend_id: String, reason: String },
}

async fn run_asr_target(
    target: AsrTarget,
    case: &VoiceBenchmarkCase,
    config: &VoiceBenchmarkConfig,
    measurement_mode: BenchmarkMeasurementMode,
    sampler: &dyn BenchmarkResourceSampler,
) -> VoiceBenchmarkRunReport {
    match target {
        AsrTarget::Unavailable { backend_id, reason } => unavailable_run(
            VoiceBenchmarkSuite::Asr,
            backend_id,
            &case.id,
            reason,
            sampler,
        ),
        AsrTarget::Available(backend) => {
            let availability = backend.availability();
            if let BackendAvailability::Unavailable { reason } = availability {
                return unavailable_run(
                    VoiceBenchmarkSuite::Asr,
                    backend.id().to_string(),
                    &case.id,
                    reason,
                    sampler,
                );
            }

            let input = audio_input_for_case(case, config.sample_rate_hz);
            let before = sampler.snapshot();
            let start = Instant::now();
            let result = backend.transcribe(input, AsrOptions::default()).await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let after = sampler.snapshot();
            let resources = resource_report(before, after);

            match result {
                Ok(transcript) => {
                    let corrected = correct_for_benchmark(&transcript.text, &config.domain_terms);
                    let processing_ms = processing_ms(
                        measurement_mode,
                        elapsed_ms,
                        transcript.timing.processing_duration_ms,
                        10,
                    );
                    let audio_duration_ms = transcript
                        .timing
                        .audio_duration_ms
                        .unwrap_or_else(|| synthetic_audio_duration_ms(config.sample_rate_hz));
                    VoiceBenchmarkRunReport {
                        suite: VoiceBenchmarkSuite::Asr,
                        backend_id: backend.id().to_string(),
                        case_id: case.id.clone(),
                        availability: BackendAvailability::Available,
                        resources,
                        latency: Some(latency_metrics(audio_duration_ms, processing_ms)),
                        wer: Some(word_error_rate(&case.text, &transcript.text)),
                        cer: Some(character_error_rate(&case.text, &transcript.text)),
                        domain_recovery: Some(domain_term_recovery(
                            &case.text,
                            &transcript.text,
                            &corrected,
                            &config.domain_terms,
                        )),
                        tts_rtf: None,
                        vad_speech_detected: None,
                        error: None,
                    }
                }
                Err(err) => error_run(
                    VoiceBenchmarkSuite::Asr,
                    backend.id().to_string(),
                    &case.id,
                    resources,
                    err,
                ),
            }
        }
    }
}

async fn run_tts_target(
    target: TtsTarget,
    case: &VoiceBenchmarkCase,
    config: &VoiceBenchmarkConfig,
    measurement_mode: BenchmarkMeasurementMode,
    sampler: &dyn BenchmarkResourceSampler,
) -> VoiceBenchmarkRunReport {
    match target {
        TtsTarget::Unavailable { backend_id, reason } => unavailable_run(
            VoiceBenchmarkSuite::Tts,
            backend_id,
            &case.id,
            reason,
            sampler,
        ),
        TtsTarget::Available(backend) => {
            let availability = backend.availability();
            if let BackendAvailability::Unavailable { reason } = availability {
                return unavailable_run(
                    VoiceBenchmarkSuite::Tts,
                    backend.id().to_string(),
                    &case.id,
                    reason,
                    sampler,
                );
            }

            let before = sampler.snapshot();
            let start = Instant::now();
            let result = backend
                .synthesize(
                    &case.text,
                    TtsOptions {
                        voice: None,
                        sample_rate_hz: Some(config.sample_rate_hz),
                    },
                )
                .await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let after = sampler.snapshot();
            let resources = resource_report(before, after);

            match result {
                Ok(audio) => {
                    let processing_ms =
                        processing_ms(measurement_mode, elapsed_ms, None, audio.duration_ms / 10);
                    let latency = latency_metrics(audio.duration_ms, processing_ms.max(1));
                    VoiceBenchmarkRunReport {
                        suite: VoiceBenchmarkSuite::Tts,
                        backend_id: backend.id().to_string(),
                        case_id: case.id.clone(),
                        availability: BackendAvailability::Available,
                        resources,
                        tts_rtf: latency.real_time_factor,
                        latency: Some(latency),
                        wer: None,
                        cer: None,
                        domain_recovery: None,
                        vad_speech_detected: None,
                        error: None,
                    }
                }
                Err(err) => error_run(
                    VoiceBenchmarkSuite::Tts,
                    backend.id().to_string(),
                    &case.id,
                    resources,
                    err,
                ),
            }
        }
    }
}

async fn run_vad_target(
    target: VadTarget,
    case: &VoiceBenchmarkCase,
    config: &VoiceBenchmarkConfig,
    measurement_mode: BenchmarkMeasurementMode,
    sampler: &dyn BenchmarkResourceSampler,
) -> VoiceBenchmarkRunReport {
    match target {
        VadTarget::Unavailable { backend_id, reason } => unavailable_run(
            VoiceBenchmarkSuite::Vad,
            backend_id,
            &case.id,
            reason,
            sampler,
        ),
        VadTarget::Available(backend) => {
            let availability = backend.availability();
            if let BackendAvailability::Unavailable { reason } = availability {
                return unavailable_run(
                    VoiceBenchmarkSuite::Vad,
                    backend.id().to_string(),
                    &case.id,
                    reason,
                    sampler,
                );
            }

            let before = sampler.snapshot();
            let start = Instant::now();
            let result = backend
                .detect(
                    audio_input_for_case(case, config.sample_rate_hz),
                    VadOptions::default(),
                )
                .await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            let after = sampler.snapshot();
            let resources = resource_report(before, after);

            match result {
                Ok(vad) => {
                    let processing_ms = processing_ms(measurement_mode, elapsed_ms, None, 1);
                    VoiceBenchmarkRunReport {
                        suite: VoiceBenchmarkSuite::Vad,
                        backend_id: backend.id().to_string(),
                        case_id: case.id.clone(),
                        availability: BackendAvailability::Available,
                        resources,
                        latency: Some(latency_metrics(vad.audio_duration_ms, processing_ms)),
                        wer: None,
                        cer: None,
                        domain_recovery: None,
                        tts_rtf: None,
                        vad_speech_detected: Some(vad.speech_detected),
                        error: None,
                    }
                }
                Err(err) => error_run(
                    VoiceBenchmarkSuite::Vad,
                    backend.id().to_string(),
                    &case.id,
                    resources,
                    err,
                ),
            }
        }
    }
}

async fn run_pipeline_target(
    voice_config: &VoiceConfig,
    case: &VoiceBenchmarkCase,
    config: &VoiceBenchmarkConfig,
    measurement_mode: BenchmarkMeasurementMode,
    sampler: &dyn BenchmarkResourceSampler,
) -> VoiceBenchmarkRunReport {
    let backend_id = format!(
        "pipeline:{}+{}+{}",
        voice_config.pipeline.default_asr,
        voice_config.pipeline.default_tts.as_deref().unwrap_or("none"),
        voice_config.pipeline.default_vad.as_deref().unwrap_or("none")
    );

    let asr = target_asr_by_id(
        &voice_config.backends.asr,
        &voice_config.pipeline.default_asr,
    );
    let AsrTarget::Available(asr) = asr else {
        let reason = unavailable_reason_asr(asr);
        return unavailable_run(
            VoiceBenchmarkSuite::Pipeline,
            backend_id,
            &case.id,
            reason,
            sampler,
        );
    };
    if let BackendAvailability::Unavailable { reason } = asr.availability() {
        return unavailable_run(
            VoiceBenchmarkSuite::Pipeline,
            backend_id,
            &case.id,
            format!("ASR backend unavailable: {reason}"),
            sampler,
        );
    }

    let tts = voice_config
        .pipeline
        .default_tts
        .as_deref()
        .map(|id| target_tts_by_id(&voice_config.backends.tts, id));
    let tts = match tts {
        Some(TtsTarget::Available(tts)) => {
            if let BackendAvailability::Unavailable { reason } = tts.availability() {
                return unavailable_run(
                    VoiceBenchmarkSuite::Pipeline,
                    backend_id,
                    &case.id,
                    format!("TTS backend unavailable: {reason}"),
                    sampler,
                );
            }
            Some(tts)
        }
        Some(target) => {
            return unavailable_run(
                VoiceBenchmarkSuite::Pipeline,
                backend_id,
                &case.id,
                unavailable_reason_tts(target),
                sampler,
            );
        }
        None => None,
    };

    let vad = voice_config
        .pipeline
        .default_vad
        .as_deref()
        .map(|id| target_vad_by_id(&voice_config.backends.vad, id));
    let vad = match vad {
        Some(VadTarget::Available(vad)) => {
            if let BackendAvailability::Unavailable { reason } = vad.availability() {
                return unavailable_run(
                    VoiceBenchmarkSuite::Pipeline,
                    backend_id,
                    &case.id,
                    format!("VAD backend unavailable: {reason}"),
                    sampler,
                );
            }
            Some(vad)
        }
        Some(target) => {
            return unavailable_run(
                VoiceBenchmarkSuite::Pipeline,
                backend_id,
                &case.id,
                unavailable_reason_vad(target),
                sampler,
            );
        }
        None => None,
    };

    let pipeline = BackendVoicePipeline::new("voice-bench-pipeline", asr, tts, vad);
    let before = sampler.snapshot();
    let start = Instant::now();
    let result = pipeline
        .transcribe_prompt(
            audio_input_for_case(case, config.sample_rate_hz),
            VoicePipelineOptions {
                correction: VoiceCorrectionOptions {
                    vocabulary: config.domain_terms.clone(),
                    known_corrections: Vec::new(),
                },
                ..VoicePipelineOptions::default()
            },
        )
        .await;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let after = sampler.snapshot();
    let resources = resource_report(before, after);

    match result {
        Ok(output) => {
            let processing_ms = processing_ms(
                measurement_mode,
                elapsed_ms,
                output.transcript.timing.processing_duration_ms,
                12,
            );
            let audio_duration_ms = output
                .transcript
                .timing
                .audio_duration_ms
                .or_else(|| output.vad.as_ref().map(|vad| vad.audio_duration_ms))
                .unwrap_or_else(|| synthetic_audio_duration_ms(config.sample_rate_hz));
            VoiceBenchmarkRunReport {
                suite: VoiceBenchmarkSuite::Pipeline,
                backend_id,
                case_id: case.id.clone(),
                availability: BackendAvailability::Available,
                resources,
                latency: Some(latency_metrics(audio_duration_ms, processing_ms)),
                wer: Some(word_error_rate(&case.text, &output.transcript.text)),
                cer: Some(character_error_rate(&case.text, &output.transcript.text)),
                domain_recovery: Some(domain_term_recovery(
                    &case.text,
                    &output.transcript.text,
                    &output.corrected_transcript,
                    &config.domain_terms,
                )),
                tts_rtf: None,
                vad_speech_detected: output.vad.as_ref().map(|vad| vad.speech_detected),
                error: None,
            }
        }
        Err(err) => error_run(
            VoiceBenchmarkSuite::Pipeline,
            backend_id,
            &case.id,
            resources,
            err,
        ),
    }
}

fn build_asr_targets(definitions: &[VoiceBackendDefinition]) -> Vec<AsrTarget> {
    definitions.iter().map(build_asr_target).collect()
}

fn build_tts_targets(definitions: &[VoiceBackendDefinition]) -> Vec<TtsTarget> {
    definitions.iter().map(build_tts_target).collect()
}

fn build_vad_targets(definitions: &[VoiceBackendDefinition]) -> Vec<VadTarget> {
    definitions.iter().map(build_vad_target).collect()
}

fn target_asr_by_id(definitions: &[VoiceBackendDefinition], backend_id: &str) -> AsrTarget {
    definitions
        .iter()
        .find(|definition| definition.id == backend_id)
        .map(build_asr_target)
        .unwrap_or_else(|| AsrTarget::Unavailable {
            backend_id: backend_id.to_string(),
            reason: format!("ASR backend '{backend_id}' is not configured"),
        })
}

fn target_tts_by_id(definitions: &[VoiceBackendDefinition], backend_id: &str) -> TtsTarget {
    definitions
        .iter()
        .find(|definition| definition.id == backend_id)
        .map(build_tts_target)
        .unwrap_or_else(|| TtsTarget::Unavailable {
            backend_id: backend_id.to_string(),
            reason: format!("TTS backend '{backend_id}' is not configured"),
        })
}

fn target_vad_by_id(definitions: &[VoiceBackendDefinition], backend_id: &str) -> VadTarget {
    definitions
        .iter()
        .find(|definition| definition.id == backend_id)
        .map(build_vad_target)
        .unwrap_or_else(|| VadTarget::Unavailable {
            backend_id: backend_id.to_string(),
            reason: format!("VAD backend '{backend_id}' is not configured"),
        })
}

fn build_asr_target(definition: &VoiceBackendDefinition) -> AsrTarget {
    match definition.id.as_str() {
        FIXTURE_ASR_ID => AsrTarget::Available(Arc::new(
            definition
                .transcript
                .as_deref()
                .map(FixtureAsrBackend::with_default_text)
                .unwrap_or_default(),
        )),
        WHISPER_LOCAL_BACKEND_ID => {
            let options = match WhisperLocalOptions::from_backend_definition(definition) {
                Ok(options) => options,
                Err(err) => {
                    return AsrTarget::Unavailable {
                        backend_id: definition.id.clone(),
                        reason: err.to_string(),
                    };
                }
            };
            if let Err(err) = options.resolve_model_path() {
                return AsrTarget::Unavailable {
                    backend_id: definition.id.clone(),
                    reason: err.to_string(),
                };
            }
            match WhisperLocalProvider::from_options(options) {
                Ok(provider) => AsrTarget::Available(Arc::new(provider)),
                Err(err) => AsrTarget::Unavailable {
                    backend_id: definition.id.clone(),
                    reason: err.to_string(),
                },
            }
        }
        id if is_sherpa_onnx_streaming_asr_id(id) => AsrTarget::Available(Arc::new(
            SherpaOnnxStreamingAsrBackend::from_backend_definition(definition),
        )),
        id if is_sherpa_onnx_offline_transducer_asr_id(id) => AsrTarget::Available(Arc::new(
            SherpaOnnxOfflineTransducerAsrBackend::from_backend_definition(definition),
        )),
        other => AsrTarget::Unavailable {
            backend_id: other.to_string(),
            reason: format!("unsupported ASR backend id '{other}'"),
        },
    }
}

fn build_tts_target(definition: &VoiceBackendDefinition) -> TtsTarget {
    match definition.id.as_str() {
        FIXTURE_TTS_ID => TtsTarget::Available(Arc::new(FixtureTtsBackend::default())),
        SYSTEM_TTS_ID => TtsTarget::Available(Arc::new(SystemTtsBackend::from_backend_definition(
            definition,
        ))),
        PIPER_TTS_ID => TtsTarget::Available(Arc::new(PiperTtsBackend::from_backend_definition(
            definition,
        ))),
        id if is_sherpa_onnx_tts_id(id) => TtsTarget::Available(Arc::new(
            SherpaOnnxTtsBackend::from_backend_definition(definition),
        )),
        other => TtsTarget::Unavailable {
            backend_id: other.to_string(),
            reason: format!("unsupported TTS backend id '{other}'"),
        },
    }
}

fn build_vad_target(definition: &VoiceBackendDefinition) -> VadTarget {
    match definition.id.as_str() {
        FIXTURE_VAD_ID => VadTarget::Available(Arc::new(FixtureVadBackend::default())),
        THRESHOLD_VAD_ID => VadTarget::Available(Arc::new(ThresholdVadBackend::default())),
        ONNX_VAD_ID => VadTarget::Available(Arc::new(OnnxVadBackend::new(
            definition.model.clone().map(Into::into),
        ))),
        other => VadTarget::Unavailable {
            backend_id: other.to_string(),
            reason: format!("unsupported VAD backend id '{other}'"),
        },
    }
}

fn unavailable_reason_asr(target: AsrTarget) -> String {
    match target {
        AsrTarget::Unavailable { reason, .. } => reason,
        AsrTarget::Available(backend) => format!("ASR backend '{}' unavailable", backend.id()),
    }
}

fn unavailable_reason_tts(target: TtsTarget) -> String {
    match target {
        TtsTarget::Unavailable { reason, .. } => reason,
        TtsTarget::Available(backend) => format!("TTS backend '{}' unavailable", backend.id()),
    }
}

fn unavailable_reason_vad(target: VadTarget) -> String {
    match target {
        VadTarget::Unavailable { reason, .. } => reason,
        VadTarget::Available(backend) => format!("VAD backend '{}' unavailable", backend.id()),
    }
}

fn unavailable_run(
    suite: VoiceBenchmarkSuite,
    backend_id: String,
    case_id: &str,
    reason: String,
    sampler: &dyn BenchmarkResourceSampler,
) -> VoiceBenchmarkRunReport {
    let snapshot = sampler.snapshot();
    VoiceBenchmarkRunReport {
        suite,
        backend_id,
        case_id: case_id.to_string(),
        availability: BackendAvailability::Unavailable { reason },
        resources: resource_report(snapshot.clone(), snapshot),
        latency: None,
        wer: None,
        cer: None,
        domain_recovery: None,
        tts_rtf: None,
        vad_speech_detected: None,
        error: None,
    }
}

fn error_run(
    suite: VoiceBenchmarkSuite,
    backend_id: String,
    case_id: &str,
    resources: BenchmarkResourceReport,
    err: VoiceError,
) -> VoiceBenchmarkRunReport {
    VoiceBenchmarkRunReport {
        suite,
        backend_id,
        case_id: case_id.to_string(),
        availability: BackendAvailability::Available,
        resources,
        latency: None,
        wer: None,
        cer: None,
        domain_recovery: None,
        tts_rtf: None,
        vad_speech_detected: None,
        error: Some(err.to_string()),
    }
}

fn audio_input_for_case(case: &VoiceBenchmarkCase, sample_rate_hz: u32) -> AudioInput {
    let frames = (sample_rate_hz / 4).max(1) as usize;
    let samples = (0..frames)
        .map(|index| {
            let t = index as f32 / sample_rate_hz as f32;
            (t * 440.0 * std::f32::consts::TAU).sin() * 0.25
        })
        .collect::<Vec<_>>();
    let wav = AudioRecorder::encode_wav(&samples, sample_rate_hz).unwrap_or_default();
    AudioInput::wav(wav).with_fixture_id(case.id.clone())
}

fn synthetic_audio_duration_ms(sample_rate_hz: u32) -> u64 {
    ((u128::from(sample_rate_hz / 4) * 1_000) / u128::from(sample_rate_hz.max(1))) as u64
}

fn correct_for_benchmark(raw: &str, domain_terms: &[String]) -> String {
    DomainErrorCorrector::new(domain_terms.to_vec()).correct(raw)
}

fn processing_ms(
    measurement_mode: BenchmarkMeasurementMode,
    elapsed_ms: u64,
    reported_ms: Option<u64>,
    deterministic_ms: u64,
) -> u64 {
    match measurement_mode {
        BenchmarkMeasurementMode::Deterministic => deterministic_ms.max(1),
        BenchmarkMeasurementMode::System | BenchmarkMeasurementMode::Auto => {
            reported_ms.unwrap_or(elapsed_ms).max(1)
        }
    }
}

fn resolve_measurement_mode(
    voice_config: &VoiceConfig,
    requested: BenchmarkMeasurementMode,
) -> BenchmarkMeasurementMode {
    match requested {
        BenchmarkMeasurementMode::Auto => {
            let only_fixture_asr =
                voice_config.backends.asr.iter().all(|backend| backend.id == FIXTURE_ASR_ID);
            let only_fixture_tts =
                voice_config.backends.tts.iter().all(|backend| backend.id == FIXTURE_TTS_ID);
            let only_fixture_vad =
                voice_config.backends.vad.iter().all(|backend| backend.id == FIXTURE_VAD_ID);
            if only_fixture_asr && only_fixture_tts && only_fixture_vad {
                BenchmarkMeasurementMode::Deterministic
            } else {
                BenchmarkMeasurementMode::System
            }
        }
        other => other,
    }
}

fn resource_report(
    before: BenchmarkResourceSnapshot,
    after: BenchmarkResourceSnapshot,
) -> BenchmarkResourceReport {
    BenchmarkResourceReport {
        delta: BenchmarkResourceDelta {
            rss_bytes: option_delta(before.rss_bytes, after.rss_bytes),
            cpu_user_ms: option_delta(before.cpu_user_ms, after.cpu_user_ms),
            cpu_system_ms: option_delta(before.cpu_system_ms, after.cpu_system_ms),
            threads: option_delta(before.threads, after.threads),
            file_descriptors: option_delta(before.file_descriptors, after.file_descriptors),
        },
        before,
        after,
    }
}

fn option_delta(before: Option<u64>, after: Option<u64>) -> Option<i64> {
    Some(after? as i64 - before? as i64)
}

fn system_resource_snapshot() -> BenchmarkResourceSnapshot {
    let (cpu_user_ms, cpu_system_ms, rss_bytes) = getrusage_snapshot();
    BenchmarkResourceSnapshot {
        rss_bytes,
        cpu_user_ms,
        cpu_system_ms,
        threads: thread_count(),
        file_descriptors: fd_count(),
    }
}

#[cfg(unix)]
fn getrusage_snapshot() -> (Option<u64>, Option<u64>, Option<u64>) {
    // SAFETY: getrusage initializes the provided rusage struct for RUSAGE_SELF.
    unsafe {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
            return (None, None, None);
        }
        let usage = usage.assume_init();
        let user = timeval_ms(usage.ru_utime);
        let system = timeval_ms(usage.ru_stime);
        #[cfg(target_os = "linux")]
        let rss = u64::try_from(usage.ru_maxrss).ok().map(|kb| kb * 1_024);
        #[cfg(not(target_os = "linux"))]
        let rss = u64::try_from(usage.ru_maxrss).ok();
        (Some(user), Some(system), rss)
    }
}

/// `getrusage` is a POSIX API with no equivalent in `libc` on Windows. The
/// benchmark resource snapshot degrades gracefully there (CPU times and RSS
/// reported as unavailable), matching the existing `getrusage`-failed path.
#[cfg(not(unix))]
fn getrusage_snapshot() -> (Option<u64>, Option<u64>, Option<u64>) {
    (None, None, None)
}

#[cfg(unix)]
fn timeval_ms(value: libc::timeval) -> u64 {
    u64::try_from(value.tv_sec).unwrap_or(0) * 1_000
        + u64::try_from(value.tv_usec).unwrap_or(0) / 1_000
}

#[cfg(target_os = "linux")]
fn thread_count() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("Threads:").and_then(|value| value.trim().parse::<u64>().ok())
    })
}

#[cfg(not(target_os = "linux"))]
fn thread_count() -> Option<u64> {
    None
}

#[cfg(target_family = "unix")]
fn fd_count() -> Option<u64> {
    std::fs::read_dir("/dev/fd")
        .or_else(|_| std::fs::read_dir("/proc/self/fd"))
        .ok()
        .map(|entries| entries.filter_map(std::result::Result::ok).count() as u64)
}

#[cfg(not(target_family = "unix"))]
fn fd_count() -> Option<u64> {
    None
}

fn format_optional_f64(value: Option<f64>) -> String {
    value.map(|value| format!("{value:.3}")).unwrap_or_else(|| "-".to_string())
}

fn format_optional_i64(value: Option<i64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_else(|| "-".to_string())
}

fn availability_label(availability: &BackendAvailability) -> String {
    match availability {
        BackendAvailability::Available => "available".to_string(),
        BackendAvailability::Unavailable { reason } => {
            format!("unavailable: {}", reason.replace('|', "\\|"))
        }
    }
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[derive(Debug, Deserialize)]
struct RawBenchRoot {
    voice: Option<RawBenchVoice>,
}

#[derive(Debug, Deserialize)]
struct RawBenchVoice {
    bench: Option<RawVoiceBenchmarkConfig>,
}

#[derive(Debug, Deserialize)]
struct RawVoiceBenchmarkConfig {
    config_id: Option<String>,
    sample_rate_hz: Option<u32>,
    suites: Option<Vec<String>>,
    domain_terms: Option<Vec<String>>,
    cases: Option<Vec<RawVoiceBenchmarkCase>>,
}

#[derive(Debug, Deserialize)]
struct RawVoiceBenchmarkCase {
    id: String,
    text: String,
}

impl RawVoiceBenchmarkConfig {
    fn into_config(self) -> Result<VoiceBenchmarkConfig> {
        let defaults = VoiceBenchmarkConfig::default();
        let suites = match self.suites {
            Some(suites) => suites.iter().map(|suite| suite.parse()).collect::<Result<Vec<_>>>()?,
            None => defaults.suites,
        };
        let cases = self
            .cases
            .map(|cases| {
                cases
                    .into_iter()
                    .map(|case| VoiceBenchmarkCase {
                        id: case.id,
                        text: case.text,
                    })
                    .collect()
            })
            .unwrap_or(defaults.cases);
        let config = VoiceBenchmarkConfig {
            config_id: self.config_id.unwrap_or(defaults.config_id),
            sample_rate_hz: self.sample_rate_hz.unwrap_or(defaults.sample_rate_hz),
            suites,
            domain_terms: self.domain_terms.unwrap_or(defaults.domain_terms),
            cases,
        };
        config.validate()?;
        Ok(config)
    }
}
