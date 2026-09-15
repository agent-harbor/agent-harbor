// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::{
    BackendAvailability, BenchmarkMeasurementMode, BenchmarkResourceDelta, BenchmarkResourceReport,
    BenchmarkResourceSnapshot, DomainTermRecoveryEntry, DomainTermRecoveryMetrics,
    ErrorRateMetrics, FixedBenchmarkResourceSampler, LatencyMetrics, VoiceBenchmarkCase,
    VoiceBenchmarkConfig, VoiceBenchmarkOptions, VoiceBenchmarkReport, VoiceBenchmarkRunReport,
    VoiceBenchmarkSuite, VoiceConfig, run_voice_benchmark_with_sampler,
};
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
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l8");
        create_dir_all(&dir).expect("create L8 test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let mut file = File::create(&path).expect("create L8 test log");
        writeln!(file, "test={test_name}").expect("write L8 test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write L8 test log");
    }
}

#[test]
fn benchmark_config_parser_accepts_suites_cases_and_domain_terms() {
    let log = TestLog::new("benchmark_config_parser_accepts_suites_cases_and_domain_terms");
    let config = VoiceBenchmarkConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.bench]
config_id = "parser-fixture"
sample_rate_hz = 8000
suites = ["asr", "tts", "vad", "pipeline"]
domain_terms = ["AgentHarborFS", "WebUI"]

[[voice.bench.cases]]
id = "agentharborfs-webui"
text = "AgentHarborFS checks WebUI"
"#,
    )
    .expect("parse benchmark config");

    assert_eq!(config.config_id, "parser-fixture");
    assert_eq!(config.sample_rate_hz, 8000);
    assert_eq!(
        config.suites,
        [
            VoiceBenchmarkSuite::Asr,
            VoiceBenchmarkSuite::Tts,
            VoiceBenchmarkSuite::Vad,
            VoiceBenchmarkSuite::Pipeline,
        ],
        "log={}",
        log.path.display()
    );
    assert_eq!(config.domain_terms, ["AgentHarborFS", "WebUI"]);
    assert_eq!(config.cases[0].id, "agentharborfs-webui");
}

#[test]
fn benchmark_config_parser_rejects_invalid_case_ids() {
    let log = TestLog::new("benchmark_config_parser_rejects_invalid_case_ids");
    let err = VoiceBenchmarkConfig::from_toml_str(
        r#"
[voice.bench]
config_id = "bad"
suites = ["asr"]

[[voice.bench.cases]]
id = "../escape"
text = "unsafe id"
"#,
    )
    .expect_err("invalid case id should be rejected");

    assert!(
        err.to_string().contains("must contain only ASCII"),
        "unexpected error {err}, log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn fixture_backend_benchmark_golden_json_is_stable() {
    let mut log = TestLog::new("fixture_backend_benchmark_golden_json_is_stable");
    let voice_config = fixture_voice_config();
    let bench_config = fixture_benchmark_config();
    let report = run_voice_benchmark_with_sampler(
        &voice_config,
        &bench_config,
        VoiceBenchmarkOptions {
            measurement_mode: BenchmarkMeasurementMode::Deterministic,
        },
        &fixed_sampler(),
    )
    .await
    .expect("run fixture benchmark");
    let json = report.to_json_pretty().expect("serialize benchmark JSON");
    log.record(&json);

    assert_eq!(json, expected_fixture_json(), "log={}", log.path.display());
}

#[tokio::test]
async fn markdown_summary_snapshot_is_stable() {
    let mut log = TestLog::new("markdown_summary_snapshot_is_stable");
    let report = run_voice_benchmark_with_sampler(
        &fixture_voice_config(),
        &fixture_benchmark_config(),
        VoiceBenchmarkOptions {
            measurement_mode: BenchmarkMeasurementMode::Deterministic,
        },
        &fixed_sampler(),
    )
    .await
    .expect("run fixture benchmark");
    let markdown = report.to_markdown();
    log.record(&markdown);

    assert_eq!(
        markdown,
        expected_fixture_markdown(),
        "log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn unavailable_model_is_reported_not_silently_passed() {
    let mut log = TestLog::new("unavailable_model_is_reported_not_silently_passed");
    let temp_dir = tempfile::tempdir().expect("create unavailable model temp dir");
    let config_text = format!(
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

[voice.bench]
config_id = "missing-whisper"
suites = ["asr"]

[[voice.bench.cases]]
id = "missing-model"
text = "AgentHarborFS checks WebUI"
"#,
        // Escape backslashes so Windows temp paths are valid TOML basic strings.
        temp_dir.path().display().to_string().replace('\\', "\\\\")
    );
    let voice_config = VoiceConfig::from_toml_str(&config_text).expect("parse voice config");
    let bench_config =
        VoiceBenchmarkConfig::from_toml_str(&config_text).expect("parse benchmark config");
    let report = run_voice_benchmark_with_sampler(
        &voice_config,
        &bench_config,
        VoiceBenchmarkOptions {
            measurement_mode: BenchmarkMeasurementMode::Deterministic,
        },
        &fixed_sampler(),
    )
    .await
    .expect("benchmark reports unavailable model");
    log.record(report.to_json_pretty().expect("serialize unavailable report"));

    assert_eq!(report.runs.len(), 1, "log={}", log.path.display());
    let run = &report.runs[0];
    assert!(!run.availability.is_available());
    let ah_voice::BackendAvailability::Unavailable { reason } = &run.availability else {
        panic!("expected unavailable run, log={}", log.path.display());
    };
    assert!(reason.contains("Whisper model 'tiny' not found"));
    assert!(reason.contains("ggml-tiny.bin"));
    assert!(run.error.is_none(), "unavailability is not a run error");
}

fn fixture_voice_config() -> VoiceConfig {
    VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
transcript = "AgentHarborFS checks WebUI"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"
voice = "fixture-voice"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
    )
    .expect("parse fixture voice config")
}

fn fixture_benchmark_config() -> VoiceBenchmarkConfig {
    VoiceBenchmarkConfig::from_toml_str(
        r#"
[voice.bench]
config_id = "l8-fixture-golden"
sample_rate_hz = 16000
suites = ["asr", "tts", "vad", "pipeline"]
domain_terms = ["AgentHarborFS", "WebUI"]

[[voice.bench.cases]]
id = "agentharborfs-webui"
text = "AgentHarborFS checks WebUI"
"#,
    )
    .expect("parse fixture benchmark config")
}

fn fixed_sampler() -> FixedBenchmarkResourceSampler {
    FixedBenchmarkResourceSampler::deterministic()
}

/// The golden L8 benchmark report for [`fixture_benchmark_config`].
///
/// Several fields below are *derived from the length of the fixture case text*,
/// so they must be recomputed whenever `FIXTURE_CASE_TEXT` changes. Renaming a
/// domain term inside the text silently invalidates them, which is exactly what
/// happened when `AgentFS` became `AgentHarborFS` (20 -> 26 characters):
///
/// - `wer.reference_units` / `hypothesis_units`: whitespace-separated word count
///   of the case text (3 words).
/// - `cer.reference_units` / `hypothesis_units`: `char` count of the case text,
///   spaces included (26 for `"AgentHarborFS checks WebUI"`).
/// - The TTS run's `audio_duration_ms`: the fixture TTS backend synthesizes
///   `sample_rate_hz / 50` samples per character (see
///   `crates/ah-voice/src/fixtures.rs::fixture_samples_for_text`), i.e. exactly
///   20 ms of audio per character at the fixture's 16 kHz rate — 26 * 20 = 520 ms.
/// - The TTS run's `processing_duration_ms` and `realtime_margin_ms`: the
///   deterministic TTS real-time factor is 0.1, so processing is
///   `audio_duration_ms / 10` (52 ms) and the margin is the remainder (468 ms).
fn expected_fixture_json() -> String {
    // Kept in one place so the derived constants below can cite it.
    const FIXTURE_CASE_TEXT: &str = "AgentHarborFS checks WebUI";
    // Sanity-check the derivations documented above against the text they are
    // derived from. This is not the assertion under test: it only stops the
    // golden from silently going stale again after a rename, by failing loudly
    // in the helper instead of producing a mismatch nobody can interpret.
    assert_eq!(
        FIXTURE_CASE_TEXT.chars().count(),
        26,
        "golden CER unit counts and the TTS duration below are derived from a \
         26-character case text; recompute them for the new text"
    );
    let case = VoiceBenchmarkCase {
        id: "agentharborfs-webui".to_string(),
        text: FIXTURE_CASE_TEXT.to_string(),
    };
    VoiceBenchmarkReport {
        schema_version: 1,
        config_id: "l8-fixture-golden".to_string(),
        measurement_mode: BenchmarkMeasurementMode::Deterministic,
        sample_rate_hz: 16_000,
        suites: vec![
            VoiceBenchmarkSuite::Asr,
            VoiceBenchmarkSuite::Tts,
            VoiceBenchmarkSuite::Vad,
            VoiceBenchmarkSuite::Pipeline,
        ],
        cases: vec![case.clone()],
        domain_terms: vec!["AgentHarborFS".to_string(), "WebUI".to_string()],
        runs: vec![
            VoiceBenchmarkRunReport {
                suite: VoiceBenchmarkSuite::Asr,
                backend_id: "fixture-asr".to_string(),
                case_id: case.id.clone(),
                availability: BackendAvailability::Available,
                resources: expected_resources_report(),
                latency: Some(LatencyMetrics {
                    audio_duration_ms: 1_000,
                    processing_duration_ms: 10,
                    real_time_factor: Some(0.01),
                    realtime_margin_ms: 990,
                    faster_than_realtime: Some(true),
                }),
                wer: Some(ErrorRateMetrics {
                    distance: 0,
                    reference_units: 3,
                    hypothesis_units: 3,
                    rate: 0.0,
                }),
                cer: Some(ErrorRateMetrics {
                    distance: 0,
                    // `"AgentHarborFS checks WebUI"` is 26 characters.
                    reference_units: 26,
                    hypothesis_units: 26,
                    rate: 0.0,
                }),
                domain_recovery: Some(expected_domain_recovery()),
                tts_rtf: None,
                vad_speech_detected: None,
                error: None,
            },
            VoiceBenchmarkRunReport {
                suite: VoiceBenchmarkSuite::Tts,
                backend_id: "fixture-tts".to_string(),
                case_id: case.id.clone(),
                availability: BackendAvailability::Available,
                resources: expected_resources_report(),
                latency: Some(LatencyMetrics {
                    // 26 characters * 20 ms of synthesized audio per character.
                    audio_duration_ms: 520,
                    // Deterministic TTS real-time factor is 0.1 of the audio.
                    processing_duration_ms: 52,
                    real_time_factor: Some(0.1),
                    realtime_margin_ms: 468,
                    faster_than_realtime: Some(true),
                }),
                wer: None,
                cer: None,
                domain_recovery: None,
                tts_rtf: Some(0.1),
                vad_speech_detected: None,
                error: None,
            },
            VoiceBenchmarkRunReport {
                suite: VoiceBenchmarkSuite::Vad,
                backend_id: "fixture-vad".to_string(),
                case_id: case.id.clone(),
                availability: BackendAvailability::Available,
                resources: expected_resources_report(),
                latency: Some(LatencyMetrics {
                    audio_duration_ms: 250,
                    processing_duration_ms: 1,
                    real_time_factor: Some(0.004),
                    realtime_margin_ms: 249,
                    faster_than_realtime: Some(true),
                }),
                wer: None,
                cer: None,
                domain_recovery: None,
                tts_rtf: None,
                vad_speech_detected: Some(true),
                error: None,
            },
            VoiceBenchmarkRunReport {
                suite: VoiceBenchmarkSuite::Pipeline,
                backend_id: "pipeline:fixture-asr+fixture-tts+fixture-vad".to_string(),
                case_id: case.id,
                availability: BackendAvailability::Available,
                resources: expected_resources_report(),
                latency: Some(LatencyMetrics {
                    audio_duration_ms: 1_000,
                    processing_duration_ms: 12,
                    real_time_factor: Some(0.012),
                    realtime_margin_ms: 988,
                    faster_than_realtime: Some(true),
                }),
                wer: Some(ErrorRateMetrics {
                    distance: 0,
                    reference_units: 3,
                    hypothesis_units: 3,
                    rate: 0.0,
                }),
                cer: Some(ErrorRateMetrics {
                    distance: 0,
                    // `"AgentHarborFS checks WebUI"` is 26 characters.
                    reference_units: 26,
                    hypothesis_units: 26,
                    rate: 0.0,
                }),
                domain_recovery: Some(expected_domain_recovery()),
                tts_rtf: None,
                vad_speech_detected: Some(true),
                error: None,
            },
        ],
    }
    .to_json_pretty()
    .expect("serialize expected fixture benchmark JSON")
}

fn expected_resources_report() -> BenchmarkResourceReport {
    BenchmarkResourceReport {
        before: BenchmarkResourceSnapshot {
            rss_bytes: Some(1_000_000),
            cpu_user_ms: Some(20),
            cpu_system_ms: Some(5),
            threads: Some(3),
            file_descriptors: Some(7),
        },
        after: BenchmarkResourceSnapshot {
            rss_bytes: Some(1_000_000),
            cpu_user_ms: Some(20),
            cpu_system_ms: Some(5),
            threads: Some(3),
            file_descriptors: Some(7),
        },
        delta: BenchmarkResourceDelta {
            rss_bytes: Some(0),
            cpu_user_ms: Some(0),
            cpu_system_ms: Some(0),
            threads: Some(0),
            file_descriptors: Some(0),
        },
    }
}

fn expected_domain_recovery() -> DomainTermRecoveryMetrics {
    DomainTermRecoveryMetrics {
        terms: vec![
            DomainTermRecoveryEntry {
                term: "AgentHarborFS".to_string(),
                in_reference: true,
                raw_recovered: true,
                corrected_recovered: true,
            },
            DomainTermRecoveryEntry {
                term: "WebUI".to_string(),
                in_reference: true,
                raw_recovered: true,
                corrected_recovered: true,
            },
        ],
        reference_term_count: 2,
        raw_recovered_count: 2,
        corrected_recovered_count: 2,
        raw_recall: 1.0,
        corrected_recall: 1.0,
        recall_delta: 0.0,
    }
}

fn expected_fixture_markdown() -> &'static str {
    "# Voice Benchmark Report\n\n- Config: `l8-fixture-golden`\n- Measurement mode: `Deterministic`\n- Sample rate: `16000` Hz\n- Runs: `4`\n\n| Suite | Backend | Case | Availability | Latency RTF | WER | CER | Domain Recall | TTS RTF | VAD Speech | RSS Δ | CPU Δ ms | Threads Δ | FD Δ |\n| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |\n| asr | `fixture-asr` | `agentharborfs-webui` | available | 0.010 | 0.000 | 0.000 | 1.000 | - | - | 0 | 0 | 0 | 0 |\n| tts | `fixture-tts` | `agentharborfs-webui` | available | 0.100 | - | - | - | 0.100 | - | 0 | 0 | 0 | 0 |\n| vad | `fixture-vad` | `agentharborfs-webui` | available | 0.004 | - | - | - | - | true | 0 | 0 | 0 | 0 |\n| pipeline | `pipeline:fixture-asr+fixture-tts+fixture-vad` | `agentharborfs-webui` | available | 0.012 | 0.000 | 0.000 | 1.000 | - | true | 0 | 0 | 0 | 0 |\n"
}
