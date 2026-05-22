// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resident-resource budget diagnostics for local voice backends.
//!
//! The health path in this module is intentionally config-only. It checks
//! binaries and model paths but does not construct providers that load model
//! weights. The loaded phases below are explicit diagnostic phases.

use crate::backend::{
    AsrBackend, AsrOptions, AudioInput, BackendAvailability, TtsBackend, TtsOptions,
    VoiceCorrectionOptions,
};
use crate::benchmark::{
    BenchmarkMeasurementMode, BenchmarkResourceDelta, BenchmarkResourceReport,
    BenchmarkResourceSampler, BenchmarkResourceSnapshot, FixedBenchmarkResourceSampler,
    SystemBenchmarkResourceSampler,
};
use crate::config::{VoiceBackendDefinition, VoiceConfig};
use crate::fixtures::{
    FIXTURE_ASR_ID, FIXTURE_TTS_ID, FIXTURE_VAD_ID, FixtureAsrBackend, FixtureTtsBackend,
    FixtureVadBackend,
};
use crate::manager_call::{
    ManagerAudioCallOptions, MockManagerCallScript, run_mock_manager_audio_call,
};
use crate::pipeline::BackendVoicePipeline;
use crate::recorder::AudioRecorder;
use crate::registry::VoiceBackendRegistry;
use crate::sherpa_onnx_offline::{
    SherpaOnnxOfflineTransducerAsrBackend, is_sherpa_onnx_offline_transducer_asr_id,
};
use crate::sherpa_onnx_streaming::{
    SherpaOnnxStreamingAsrBackend, is_sherpa_onnx_streaming_asr_id,
};
use crate::sherpa_onnx_tts::{SherpaOnnxTtsBackend, is_sherpa_onnx_tts_id};
use crate::tts::{PIPER_TTS_ID, PiperTtsBackend, SYSTEM_TTS_ID, SystemTtsBackend};
use crate::vad::{ONNX_VAD_ID, OnnxVadBackend, THRESHOLD_VAD_ID};
use crate::whisper_local::{WHISPER_LOCAL_BACKEND_ID, WhisperLocalOptions};
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

const BUDGET_SCHEMA_VERSION: u32 = 1;
const FIXTURE_SAMPLE_RATE_HZ: u32 = 16_000;

/// Backend role represented in a health report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceBackendHealthRole {
    Asr,
    Tts,
    Vad,
}

/// No-load health row for one configured backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceBackendHealth {
    pub role: VoiceBackendHealthRole,
    pub backend_id: String,
    pub selected: bool,
    pub availability: BackendAvailability,
    pub requires_model: bool,
    pub deterministic: bool,
}

/// No-load health and selection summary for configured voice backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceBackendHealthReport {
    pub schema_version: u32,
    pub enabled: bool,
    pub selected_asr: String,
    pub selected_tts: Option<String>,
    pub selected_vad: Option<String>,
    pub degraded: bool,
    pub backends: Vec<VoiceBackendHealth>,
}

impl VoiceBackendHealthReport {
    /// Build a health report without constructing model-heavy providers.
    pub fn from_config(config: &VoiceConfig) -> Self {
        let mut backends = Vec::new();
        for definition in &config.backends.asr {
            backends.push(asr_health(
                definition,
                definition.id == config.pipeline.default_asr,
            ));
        }
        for definition in &config.backends.tts {
            backends.push(tts_health(
                definition,
                config.pipeline.default_tts.as_deref() == Some(definition.id.as_str()),
            ));
        }
        for definition in &config.backends.vad {
            backends.push(vad_health(
                definition,
                config.pipeline.default_vad.as_deref() == Some(definition.id.as_str()),
            ));
        }

        let degraded = backends
            .iter()
            .any(|backend| backend.selected && !backend.availability.is_available());

        Self {
            schema_version: BUDGET_SCHEMA_VERSION,
            enabled: config.enabled,
            selected_asr: config.pipeline.default_asr.clone(),
            selected_tts: config.pipeline.default_tts.clone(),
            selected_vad: config.pipeline.default_vad.clone(),
            degraded,
            backends,
        }
    }

    fn selected_available(&self, role: VoiceBackendHealthRole) -> bool {
        self.backends.iter().any(|backend| {
            backend.role == role && backend.selected && backend.availability.is_available()
        })
    }
}

/// Budget diagnostic phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceResourceBudgetPhase {
    Tier1BaselineHidden,
    HoldToTalkIdle,
    ActiveCapture,
    AlwaysOn,
    AsrLoaded,
    TtsLoaded,
    FullLocalManagerCall,
}

impl VoiceResourceBudgetPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tier1BaselineHidden => "tier1-baseline-hidden",
            Self::HoldToTalkIdle => "hold-to-talk-idle",
            Self::ActiveCapture => "active-capture",
            Self::AlwaysOn => "always-on",
            Self::AsrLoaded => "asr-loaded",
            Self::TtsLoaded => "tts-loaded",
            Self::FullLocalManagerCall => "full-local-manager-call",
        }
    }
}

impl fmt::Display for VoiceResourceBudgetPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Options for the budget diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceResourceBudgetOptions {
    pub measurement_mode: BenchmarkMeasurementMode,
}

impl Default for VoiceResourceBudgetOptions {
    fn default() -> Self {
        Self {
            measurement_mode: BenchmarkMeasurementMode::Auto,
        }
    }
}

/// One measured budget phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceResourceBudgetPhaseReport {
    pub phase: VoiceResourceBudgetPhase,
    pub description: String,
    pub resources: BenchmarkResourceReport,
    pub availability: BackendAvailability,
    pub budget_note: String,
}

/// Complete budget report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceResourceBudgetReport {
    pub schema_version: u32,
    pub measurement_mode: BenchmarkMeasurementMode,
    pub health: VoiceBackendHealthReport,
    pub phases: Vec<VoiceResourceBudgetPhaseReport>,
}

impl VoiceResourceBudgetReport {
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|err| VoiceError::Serialization(format!("resource budget JSON: {err}")))
    }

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

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Voice Resource Budget Report\n\n");
        out.push_str(&format!(
            "- Measurement mode: `{:?}`\n",
            self.measurement_mode
        ));
        out.push_str(&format!(
            "- Voice config enabled: `{}`\n",
            self.health.enabled
        ));
        out.push_str(&format!("- Degraded: `{}`\n\n", self.health.degraded));
        out.push_str("## Backend Health\n\n");
        out.push_str(
            "| Role | Backend | Selected | Availability | Requires model | Deterministic |\n",
        );
        out.push_str("| --- | --- | --- | --- | --- | --- |\n");
        for backend in &self.health.backends {
            out.push_str(&format!(
                "| {:?} | `{}` | {} | {} | {} | {} |\n",
                backend.role,
                backend.backend_id,
                backend.selected,
                availability_label(&backend.availability),
                backend.requires_model,
                backend.deterministic
            ));
        }
        out.push_str("\n## Phase Deltas\n\n");
        out.push_str("| Phase | Availability | RSS Delta | CPU Delta ms | Thread Delta | FD Delta | Budget note |\n");
        out.push_str("| --- | --- | ---: | ---: | ---: | ---: | --- |\n");
        for phase in &self.phases {
            let cpu_delta = phase
                .resources
                .delta
                .cpu_user_ms
                .zip(phase.resources.delta.cpu_system_ms)
                .map(|(user, system)| user + system);
            out.push_str(&format!(
                "| `{}` | {} | {} | {} | {} | {} | {} |\n",
                phase.phase,
                availability_label(&phase.availability),
                format_optional_i64(phase.resources.delta.rss_bytes),
                format_optional_i64(cpu_delta),
                format_optional_i64(phase.resources.delta.threads),
                format_optional_i64(phase.resources.delta.file_descriptors),
                phase.budget_note,
            ));
        }
        out
    }
}

/// Run budget diagnostics using the system sampler unless fixture-stable output is requested.
pub async fn run_voice_resource_budget(
    config: &VoiceConfig,
    options: VoiceResourceBudgetOptions,
) -> Result<VoiceResourceBudgetReport> {
    let mode = resolve_budget_measurement_mode(config, options.measurement_mode);
    if mode == BenchmarkMeasurementMode::Deterministic {
        run_voice_resource_budget_with_sampler(
            config,
            VoiceResourceBudgetOptions {
                measurement_mode: mode,
            },
            &FixedBenchmarkResourceSampler::deterministic(),
        )
        .await
    } else {
        run_voice_resource_budget_with_sampler(
            config,
            VoiceResourceBudgetOptions {
                measurement_mode: mode,
            },
            &SystemBenchmarkResourceSampler,
        )
        .await
    }
}

/// Run budget diagnostics with an injected sampler for tests.
pub async fn run_voice_resource_budget_with_sampler(
    config: &VoiceConfig,
    options: VoiceResourceBudgetOptions,
    sampler: &dyn BenchmarkResourceSampler,
) -> Result<VoiceResourceBudgetReport> {
    let measurement_mode = resolve_budget_measurement_mode(config, options.measurement_mode);
    let health = VoiceBackendHealthReport::from_config(config);
    let mut phases = Vec::new();

    phases.push(measure_phase(
        VoiceResourceBudgetPhase::Tier1BaselineHidden,
        "hidden Tier-1 baseline health wiring without provider construction",
        "must keep ASR/TTS model loading out of resident hidden state",
        BackendAvailability::Available,
        sampler,
        || Ok(()),
    ));
    phases.push(measure_phase(
        VoiceResourceBudgetPhase::HoldToTalkIdle,
        "hold-to-talk command handoff is idle until the user presses the shortcut",
        "idle path should add no model-resident RSS",
        BackendAvailability::Available,
        sampler,
        || Ok(()),
    ));
    phases.push(measure_phase(
        VoiceResourceBudgetPhase::ActiveCapture,
        "active capture fixture encodes a short WAV without microphone hardware",
        "capture buffers should stay bounded and short-lived",
        BackendAvailability::Available,
        sampler,
        || {
            let samples = vec![0.2_f32; 1_600];
            let wav = AudioRecorder::encode_wav(&samples, FIXTURE_SAMPLE_RATE_HZ)?;
            std::hint::black_box(wav);
            Ok(())
        },
    ));
    phases.push(measure_phase(
        VoiceResourceBudgetPhase::AlwaysOn,
        "always-on fixture reserves only the rolling VAD window, not ASR/TTS models",
        "always-on resident state may hold VAD/capture buffers but must not load ASR/TTS models",
        BackendAvailability::Available,
        sampler,
        || {
            let rolling_buffer = vec![0.0_f32; (FIXTURE_SAMPLE_RATE_HZ as usize) * 4];
            std::hint::black_box(rolling_buffer);
            Ok(())
        },
    ));

    phases.push(
        measure_asr_loaded(config, &health, sampler).await.unwrap_or_else(|err| {
            unavailable_phase(VoiceResourceBudgetPhase::AsrLoaded, err, sampler)
        }),
    );
    phases.push(
        measure_tts_loaded(config, &health, sampler).await.unwrap_or_else(|err| {
            unavailable_phase(VoiceResourceBudgetPhase::TtsLoaded, err, sampler)
        }),
    );
    phases.push(
        measure_full_manager_call(config, &health, sampler).await.unwrap_or_else(|err| {
            unavailable_phase(VoiceResourceBudgetPhase::FullLocalManagerCall, err, sampler)
        }),
    );

    Ok(VoiceResourceBudgetReport {
        schema_version: BUDGET_SCHEMA_VERSION,
        measurement_mode,
        health,
        phases,
    })
}

fn asr_health(definition: &VoiceBackendDefinition, selected: bool) -> VoiceBackendHealth {
    match definition.id.as_str() {
        FIXTURE_ASR_ID => health(
            VoiceBackendHealthRole::Asr,
            definition,
            selected,
            BackendAvailability::Available,
            false,
            true,
        ),
        WHISPER_LOCAL_BACKEND_ID => {
            let availability = WhisperLocalOptions::from_backend_definition(definition)
                .and_then(|options| options.resolve_model_path().map(|_| ()))
                .map(|_| BackendAvailability::Available)
                .unwrap_or_else(|err| BackendAvailability::Unavailable {
                    reason: err.to_string(),
                });
            health(
                VoiceBackendHealthRole::Asr,
                definition,
                selected,
                availability,
                true,
                false,
            )
        }
        id if is_sherpa_onnx_streaming_asr_id(id) => {
            let backend = SherpaOnnxStreamingAsrBackend::from_backend_definition(definition);
            health(
                VoiceBackendHealthRole::Asr,
                definition,
                selected,
                backend.availability(),
                true,
                false,
            )
        }
        id if is_sherpa_onnx_offline_transducer_asr_id(id) => {
            let backend =
                SherpaOnnxOfflineTransducerAsrBackend::from_backend_definition(definition);
            health(
                VoiceBackendHealthRole::Asr,
                definition,
                selected,
                backend.availability(),
                true,
                false,
            )
        }
        _ => health(
            VoiceBackendHealthRole::Asr,
            definition,
            selected,
            BackendAvailability::Unavailable {
                reason: format!("unsupported ASR backend id '{}'", definition.id),
            },
            false,
            false,
        ),
    }
}

fn tts_health(definition: &VoiceBackendDefinition, selected: bool) -> VoiceBackendHealth {
    match definition.id.as_str() {
        FIXTURE_TTS_ID => health(
            VoiceBackendHealthRole::Tts,
            definition,
            selected,
            BackendAvailability::Available,
            false,
            true,
        ),
        SYSTEM_TTS_ID => {
            let backend = SystemTtsBackend::from_backend_definition(definition);
            health(
                VoiceBackendHealthRole::Tts,
                definition,
                selected,
                backend.availability(),
                false,
                false,
            )
        }
        PIPER_TTS_ID => {
            let backend = PiperTtsBackend::from_backend_definition(definition);
            health(
                VoiceBackendHealthRole::Tts,
                definition,
                selected,
                backend.availability(),
                true,
                true,
            )
        }
        id if is_sherpa_onnx_tts_id(id) => {
            let backend = SherpaOnnxTtsBackend::from_backend_definition(definition);
            health(
                VoiceBackendHealthRole::Tts,
                definition,
                selected,
                backend.availability(),
                true,
                false,
            )
        }
        _ => health(
            VoiceBackendHealthRole::Tts,
            definition,
            selected,
            BackendAvailability::Unavailable {
                reason: format!("unsupported TTS backend id '{}'", definition.id),
            },
            false,
            false,
        ),
    }
}

fn vad_health(definition: &VoiceBackendDefinition, selected: bool) -> VoiceBackendHealth {
    match definition.id.as_str() {
        FIXTURE_VAD_ID | THRESHOLD_VAD_ID => health(
            VoiceBackendHealthRole::Vad,
            definition,
            selected,
            BackendAvailability::Available,
            false,
            true,
        ),
        ONNX_VAD_ID => {
            let backend = OnnxVadBackend::new(definition.model.clone().map(Into::into));
            health(
                VoiceBackendHealthRole::Vad,
                definition,
                selected,
                backend.availability(),
                true,
                false,
            )
        }
        _ => health(
            VoiceBackendHealthRole::Vad,
            definition,
            selected,
            BackendAvailability::Unavailable {
                reason: format!("unsupported VAD backend id '{}'", definition.id),
            },
            false,
            false,
        ),
    }
}

fn health(
    role: VoiceBackendHealthRole,
    definition: &VoiceBackendDefinition,
    selected: bool,
    availability: BackendAvailability,
    requires_model: bool,
    deterministic: bool,
) -> VoiceBackendHealth {
    VoiceBackendHealth {
        role,
        backend_id: definition.id.clone(),
        selected,
        availability,
        requires_model,
        deterministic,
    }
}

async fn measure_asr_loaded(
    config: &VoiceConfig,
    health: &VoiceBackendHealthReport,
    sampler: &dyn BenchmarkResourceSampler,
) -> Result<VoiceResourceBudgetPhaseReport> {
    if !health.selected_available(VoiceBackendHealthRole::Asr) {
        return Err(VoiceError::Config(
            "selected ASR backend is unavailable".to_string(),
        ));
    }
    let registry = VoiceBackendRegistry::from_config(config)
        .map_err(|err| VoiceError::Config(err.to_string()))?;
    let asr = registry
        .asr(&config.pipeline.default_asr)
        .ok_or_else(|| VoiceError::Config("selected ASR backend is not registered".to_string()))?;
    let input = fixture_audio_input("create a task draft");
    let before = sampler.snapshot();
    let result = asr.transcribe(input, AsrOptions::default()).await;
    let after = sampler.snapshot();
    let resources = resource_report(before, after);
    result?;
    Ok(VoiceResourceBudgetPhaseReport {
        phase: VoiceResourceBudgetPhase::AsrLoaded,
        description: "explicit ASR-loaded diagnostic phase".to_string(),
        resources,
        availability: BackendAvailability::Available,
        budget_note: "ASR model/provider loading is allowed only in this requested phase"
            .to_string(),
    })
}

async fn measure_tts_loaded(
    config: &VoiceConfig,
    health: &VoiceBackendHealthReport,
    sampler: &dyn BenchmarkResourceSampler,
) -> Result<VoiceResourceBudgetPhaseReport> {
    if config.pipeline.default_tts.is_none() {
        return Err(VoiceError::Config("no selected TTS backend".to_string()));
    }
    if !health.selected_available(VoiceBackendHealthRole::Tts) {
        return Err(VoiceError::Config(
            "selected TTS backend is unavailable".to_string(),
        ));
    }
    let registry = VoiceBackendRegistry::tts_from_config(config)
        .map_err(|err| VoiceError::Config(err.to_string()))?;
    let tts_id = config.pipeline.default_tts.as_deref().expect("checked TTS id");
    let tts = registry
        .tts(tts_id)
        .ok_or_else(|| VoiceError::Config("selected TTS backend is not registered".to_string()))?;
    let before = sampler.snapshot();
    let result = tts
        .synthesize(
            "I have a draft. Please confirm the task.",
            TtsOptions {
                voice: None,
                sample_rate_hz: Some(FIXTURE_SAMPLE_RATE_HZ),
            },
        )
        .await;
    let after = sampler.snapshot();
    let resources = resource_report(before, after);
    result?;
    Ok(VoiceResourceBudgetPhaseReport {
        phase: VoiceResourceBudgetPhase::TtsLoaded,
        description: "explicit TTS-loaded diagnostic phase".to_string(),
        resources,
        availability: BackendAvailability::Available,
        budget_note: "TTS model/provider loading is allowed only in this requested phase"
            .to_string(),
    })
}

async fn measure_full_manager_call(
    config: &VoiceConfig,
    health: &VoiceBackendHealthReport,
    sampler: &dyn BenchmarkResourceSampler,
) -> Result<VoiceResourceBudgetPhaseReport> {
    if !health.selected_available(VoiceBackendHealthRole::Asr)
        || !health.selected_available(VoiceBackendHealthRole::Tts)
    {
        return Err(VoiceError::Config(
            "full local manager call requires available selected ASR and TTS".to_string(),
        ));
    }
    let pipeline = if is_fixture_only(config) {
        BackendVoicePipeline::new(
            "resource-budget-manager-call",
            std::sync::Arc::new(
                FixtureAsrBackend::default()
                    .with_fixture_transcript("create a task draft", "create a task draft")
                    .with_fixture_transcript("confirm the task", "confirm the task"),
            ),
            Some(std::sync::Arc::new(FixtureTtsBackend::default())),
            Some(std::sync::Arc::new(FixtureVadBackend::default())),
        )
    } else {
        BackendVoicePipeline::from_config("resource-budget-manager-call", config)
            .map_err(|err| VoiceError::Config(err.to_string()))?
    };
    let before = sampler.snapshot();
    let result = run_mock_manager_audio_call(
        &pipeline,
        fixture_audio_input("create a task draft"),
        fixture_audio_input("confirm the task"),
        ManagerAudioCallOptions {
            correction: VoiceCorrectionOptions::default(),
            script: MockManagerCallScript::default(),
            ..ManagerAudioCallOptions::default()
        },
    )
    .await;
    let after = sampler.snapshot();
    let resources = resource_report(before, after);
    result?;
    Ok(VoiceResourceBudgetPhaseReport {
        phase: VoiceResourceBudgetPhase::FullLocalManagerCall,
        description: "full local manager-call fixture turn".to_string(),
        resources,
        availability: BackendAvailability::Available,
        budget_note: "full call measures the composed ASR/TTS/pipeline path after explicit request"
            .to_string(),
    })
}

fn fixture_audio_input(text: &str) -> AudioInput {
    let samples = vec![0.2_f32; 1_600];
    AudioInput::wav(
        AudioRecorder::encode_wav(&samples, FIXTURE_SAMPLE_RATE_HZ)
            .expect("fixture WAV encoding is deterministic"),
    )
    .with_fixture_id(text)
}

fn measure_phase(
    phase: VoiceResourceBudgetPhase,
    description: &str,
    budget_note: &str,
    availability: BackendAvailability,
    sampler: &dyn BenchmarkResourceSampler,
    operation: impl FnOnce() -> Result<()>,
) -> VoiceResourceBudgetPhaseReport {
    let before = sampler.snapshot();
    let result = operation();
    let after = sampler.snapshot();
    let resources = resource_report(before, after);
    let availability = match result {
        Ok(()) => availability,
        Err(err) => BackendAvailability::Unavailable {
            reason: err.to_string(),
        },
    };
    VoiceResourceBudgetPhaseReport {
        phase,
        description: description.to_string(),
        resources,
        availability,
        budget_note: budget_note.to_string(),
    }
}

fn unavailable_phase(
    phase: VoiceResourceBudgetPhase,
    err: VoiceError,
    sampler: &dyn BenchmarkResourceSampler,
) -> VoiceResourceBudgetPhaseReport {
    let snapshot = sampler.snapshot();
    VoiceResourceBudgetPhaseReport {
        phase,
        description: "phase was not executed because a selected backend is unavailable".to_string(),
        resources: resource_report(snapshot.clone(), snapshot),
        availability: BackendAvailability::Unavailable {
            reason: err.to_string(),
        },
        budget_note: "unavailable phases are reported explicitly and do not pass silently"
            .to_string(),
    }
}

fn resolve_budget_measurement_mode(
    config: &VoiceConfig,
    requested: BenchmarkMeasurementMode,
) -> BenchmarkMeasurementMode {
    match requested {
        BenchmarkMeasurementMode::Auto if is_fixture_only(config) => {
            BenchmarkMeasurementMode::Deterministic
        }
        BenchmarkMeasurementMode::Auto => BenchmarkMeasurementMode::System,
        other => other,
    }
}

fn is_fixture_only(config: &VoiceConfig) -> bool {
    config.backends.asr.iter().all(|backend| backend.id == FIXTURE_ASR_ID)
        && config.backends.tts.iter().all(|backend| backend.id == FIXTURE_TTS_ID)
        && config.backends.vad.iter().all(|backend| backend.id == FIXTURE_VAD_ID)
}

fn resource_report(
    before: BenchmarkResourceSnapshot,
    after: BenchmarkResourceSnapshot,
) -> BenchmarkResourceReport {
    BenchmarkResourceReport {
        delta: BenchmarkResourceDelta {
            rss_bytes: signed_delta(before.rss_bytes, after.rss_bytes),
            cpu_user_ms: signed_delta(before.cpu_user_ms, after.cpu_user_ms),
            cpu_system_ms: signed_delta(before.cpu_system_ms, after.cpu_system_ms),
            threads: signed_delta(before.threads, after.threads),
            file_descriptors: signed_delta(before.file_descriptors, after.file_descriptors),
        },
        before,
        after,
    }
}

fn signed_delta(before: Option<u64>, after: Option<u64>) -> Option<i64> {
    Some(after? as i64 - before? as i64)
}

fn availability_label(availability: &BackendAvailability) -> String {
    match availability {
        BackendAvailability::Available => "available".to_string(),
        BackendAvailability::Unavailable { reason } => format!("unavailable: {reason}"),
    }
}

fn format_optional_i64(value: Option<i64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_else(|| "-".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whisper_local::provider_construction_attempts_for_cache_dir;

    #[test]
    fn health_report_does_not_construct_whisper_provider() {
        let temp_dir = tempfile::tempdir().expect("create isolated Whisper cache dir");
        let config = VoiceConfig::from_toml_str(&format!(
            r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"

[[voice.backends.asr]]
id = "whisper-local"
kind = "local"
model = "tiny"
cache_dir = "{}"
"#,
            // Escape backslashes so Windows temp paths are valid TOML basic strings.
            temp_dir.path().display().to_string().replace('\\', "\\\\"),
        ))
        .expect("parse voice config");

        let report = VoiceBackendHealthReport::from_config(&config);

        assert!(report.degraded);
        assert_eq!(
            provider_construction_attempts_for_cache_dir(temp_dir.path()),
            0,
            "health checks must not instantiate Whisper providers or load model paths"
        );

        let registry_err = match VoiceBackendRegistry::from_config(&config) {
            Ok(_) => panic!("missing model should prevent registry construction"),
            Err(err) => err,
        };
        assert!(
            registry_err.to_string().contains("Whisper model 'tiny' not found"),
            "unexpected registry error: {registry_err}"
        );
        assert_eq!(
            provider_construction_attempts_for_cache_dir(temp_dir.path()),
            1,
            "the counter must prove that the model-heavy registry path was exercised"
        );
    }
}
