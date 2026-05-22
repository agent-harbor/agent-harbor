// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::{
    BackendAvailability, BenchmarkMeasurementMode, BenchmarkResourceSampler,
    BenchmarkResourceSnapshot, VoiceBackendHealthReport, VoiceBackendHealthRole, VoiceConfig,
    VoiceResourceBudgetOptions, VoiceResourceBudgetPhase, run_voice_resource_budget_with_sampler,
};
use std::cell::Cell;
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l9");
        create_dir_all(&dir).expect("create L9 test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let mut file = File::create(&path).expect("create L9 test log");
        writeln!(file, "test={test_name}").expect("write L9 test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write L9 test log");
    }
}

#[derive(Debug)]
struct SequenceSampler {
    next: Cell<u64>,
}

impl SequenceSampler {
    fn new() -> Self {
        Self { next: Cell::new(0) }
    }
}

impl BenchmarkResourceSampler for SequenceSampler {
    fn snapshot(&self) -> BenchmarkResourceSnapshot {
        let index = self.next.get();
        self.next.set(index + 1);
        BenchmarkResourceSnapshot {
            rss_bytes: Some(1_000_000 + index * 4_096),
            cpu_user_ms: Some(20 + index),
            cpu_system_ms: Some(5 + index),
            threads: Some(3 + (index % 2)),
            file_descriptors: Some(7 + index),
        }
    }
}

#[test]
fn backend_health_checks_do_not_instantiate_model_heavy_providers() {
    let mut log = TestLog::new("backend_health_checks_do_not_instantiate_model_heavy_providers");
    let temp_dir = tempfile::tempdir().expect("create model temp dir");
    let piper_model = temp_dir.path().join("missing-piper.onnx");
    let config = VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"
default_tts = "piper"
default_vad = "onnx-vad"

[[voice.backends.asr]]
id = "whisper-local"
kind = "local"
model = "tiny"
cache_dir = "{}"

[[voice.backends.tts]]
id = "piper"
kind = "local"
model = "{}"
runtime = "{}"

[[voice.backends.vad]]
id = "onnx-vad"
kind = "local"
model = "{}"
"#,
        // Escape backslashes so Windows temp paths are valid TOML basic strings.
        temp_dir.path().display().to_string().replace('\\', "\\\\"),
        piper_model.display().to_string().replace('\\', "\\\\"),
        temp_dir
            .path()
            .join("missing-piper-bin")
            .display()
            .to_string()
            .replace('\\', "\\\\"),
        temp_dir
            .path()
            .join("missing-vad.onnx")
            .display()
            .to_string()
            .replace('\\', "\\\\"),
    ))
    .expect("parse voice config");

    let report = VoiceBackendHealthReport::from_config(&config);
    log.record(serde_json::to_string_pretty(&report).expect("serialize health report"));

    assert!(report.degraded, "log={}", log.path.display());
    assert!(report.backends.iter().any(|backend| {
        backend.role == VoiceBackendHealthRole::Asr
            && backend.backend_id == "whisper-local"
            && backend.selected
            && matches!(
                backend.availability,
                BackendAvailability::Unavailable { .. }
            )
            && backend.requires_model
    }));
    assert!(
        ah_voice::VoiceBackendRegistry::from_config(&config).is_err(),
        "registry construction would instantiate model-heavy providers in this CI build; health must not use it, log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn diagnostic_budget_records_resource_deltas_for_all_l9_phases() {
    let mut log = TestLog::new("diagnostic_budget_records_resource_deltas_for_all_l9_phases");
    let config = VoiceConfig::fixture_defaults();
    let sampler = SequenceSampler::new();
    let report = run_voice_resource_budget_with_sampler(
        &config,
        VoiceResourceBudgetOptions {
            measurement_mode: BenchmarkMeasurementMode::Deterministic,
        },
        &sampler,
    )
    .await
    .expect("run resource budget diagnostic");
    log.record(report.to_json_pretty().expect("serialize budget JSON"));
    log.record(report.to_markdown());

    assert_eq!(
        report.phases.iter().map(|phase| phase.phase).collect::<Vec<_>>(),
        vec![
            VoiceResourceBudgetPhase::Tier1BaselineHidden,
            VoiceResourceBudgetPhase::HoldToTalkIdle,
            VoiceResourceBudgetPhase::ActiveCapture,
            VoiceResourceBudgetPhase::AlwaysOn,
            VoiceResourceBudgetPhase::AsrLoaded,
            VoiceResourceBudgetPhase::TtsLoaded,
            VoiceResourceBudgetPhase::FullLocalManagerCall,
        ],
        "log={}",
        log.path.display()
    );
    for phase in &report.phases {
        assert!(
            phase.availability.is_available(),
            "fixture phase should be available: {phase:?}, log={}",
            log.path.display()
        );
        assert_eq!(phase.resources.delta.rss_bytes, Some(4_096));
        assert_eq!(phase.resources.delta.cpu_user_ms, Some(1));
        assert_eq!(phase.resources.delta.cpu_system_ms, Some(1));
        assert_eq!(phase.resources.delta.threads, Some(1));
        assert_eq!(phase.resources.delta.file_descriptors, Some(1));
    }
}
