// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_voice::backend::{BackendAvailability, TtsBackend, TtsOptions};
use ah_voice::fixtures::{FIXTURE_ASR_ID, FIXTURE_TTS_ID};
use ah_voice::{
    AudioRecorder, ContentAdaptationRule, FixtureTtsBackend, KITTEN_TTS_ID, KOKORO_TTS_ID,
    PIPER_TTS_ID, PiperTtsBackend, SHERPA_ONNX_TTS_ID, SYSTEM_TTS_ID, SystemTtsBackend,
    VoiceBackendRegistry, VoiceConfig, adapt_tts_content, default_synthesis_artifact_path,
    persist_synthesis_artifact,
};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l4");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

#[tokio::test]
async fn fixture_tts_contract_persists_valid_wav_artifact() {
    let mut log = TestLog::new("fixture_tts_contract_persists_valid_wav_artifact");
    let backend = FixtureTtsBackend::default();
    let audio = backend
        .synthesize("Create an AgentHarborFS task", TtsOptions::default())
        .await
        .expect("fixture TTS synthesizes deterministic WAV");
    let output_dir = tempfile::tempdir().expect("create synthesis artifact dir");
    let output_path = default_synthesis_artifact_path(
        output_dir.path(),
        backend.id(),
        "Create an AgentHarborFS task",
    );
    let artifact = persist_synthesis_artifact(
        &audio,
        &output_path,
        "Create an AgentHarborFS task",
        "Create an AgentHarborFS task",
        Some("fixture-voice".to_string()),
    )
    .expect("persist fixture TTS artifact");
    let written = std::fs::read(&output_path).expect("read persisted WAV");
    let (samples, sample_rate_hz) =
        AudioRecorder::decode_wav(&written).expect("persisted artifact is valid WAV");

    log.record(format!(
        "artifact={artifact:?} samples={} sample_rate={sample_rate_hz}",
        samples.len()
    ));
    assert_eq!(artifact.backend_id, FIXTURE_TTS_ID);
    assert_eq!(artifact.bytes, written.len());
    assert_eq!(artifact.sample_rate_hz, sample_rate_hz);
    assert!(!samples.is_empty(), "log={}", log.path.display());
}

#[test]
fn voices_reports_configured_fixture_and_unavailable_piper_without_audio_hardware() {
    let mut log = TestLog::new(
        "voices_reports_configured_fixture_and_unavailable_piper_without_audio_hardware",
    );
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"
voice = "fixture-voice"

[[voice.backends.tts]]
id = "piper"
kind = "local"
runtime = "/definitely/missing/piper"
model = "/definitely/missing/piper-model.onnx"
voice = "missing-piper-model"
"#,
    )
    .expect("L4 TTS config parses");
    let registry = VoiceBackendRegistry::from_config(&config).expect("registry initializes");
    let voices = registry.tts_voices();
    log.record(format!("voices={voices:?}"));

    assert!(
        voices
            .iter()
            .any(|voice| voice.backend_id == FIXTURE_TTS_ID && voice.availability.is_available()),
        "fixture voice should be available, log={}",
        log.path.display()
    );
    assert!(
        voices
            .iter()
            .any(|voice| voice.backend_id == PIPER_TTS_ID && !voice.availability.is_available()),
        "piper voice should be reported as structured unavailable, log={}",
        log.path.display()
    );
}

#[test]
fn piper_and_system_contracts_report_structured_unavailable_when_not_configured() {
    let mut log = TestLog::new(
        "piper_and_system_contracts_report_structured_unavailable_when_not_configured",
    );
    let piper = PiperTtsBackend::from_paths(
        Some(PathBuf::from("/definitely/missing/piper")),
        Some(PathBuf::from("/definitely/missing/model.onnx")),
        Some("missing-piper".to_string()),
    );
    let system = SystemTtsBackend::with_command(
        PathBuf::from("/definitely/missing/system-tts"),
        Some("missing-system".to_string()),
    );
    let piper_voice = piper.voices().into_iter().next().expect("piper reports configured voice");
    let system_voice =
        system.voices().into_iter().next().expect("system TTS reports configured voice");
    let structured_report = serde_json::json!({
        "backends": [
            piper_voice,
            system_voice,
        ]
    });
    let report_text = serde_json::to_string_pretty(&structured_report)
        .expect("serialize structured unavailable report");
    log.record(&report_text);

    assert!(report_text.contains("\"status\": \"unavailable\""));
    assert!(report_text.contains(PIPER_TTS_ID));
    assert!(report_text.contains(SYSTEM_TTS_ID));
    assert!(matches!(
        piper.availability(),
        BackendAvailability::Unavailable { .. }
    ));
    assert!(matches!(
        system.availability(),
        BackendAvailability::Unavailable { .. }
    ));
}

#[cfg(unix)]
#[test]
fn command_backends_report_unavailable_for_non_executable_runtime() {
    let mut log = TestLog::new("command_backends_report_unavailable_for_non_executable_runtime");
    let temp_dir = tempfile::tempdir().expect("create non-executable runtime temp dir");
    let piper_path = temp_dir.path().join("piper");
    let system_path = temp_dir.path().join("espeak");
    let model_path = temp_dir.path().join("model.onnx");
    std::fs::write(&piper_path, b"not executable").expect("write non-executable piper");
    std::fs::write(&system_path, b"not executable").expect("write non-executable system TTS");
    std::fs::write(&model_path, b"fixture model").expect("write piper model");

    let piper = PiperTtsBackend::from_paths(Some(piper_path), Some(model_path), None);
    let system = SystemTtsBackend::with_command(system_path, None);
    log.record(format!(
        "piper={:?} system={:?}",
        piper.availability(),
        system.availability()
    ));

    assert!(
        matches!(
            piper.availability(),
            BackendAvailability::Unavailable { .. }
        ),
        "piper runtime should require an executable file, log={}",
        log.path.display()
    );
    assert!(
        matches!(
            system.availability(),
            BackendAvailability::Unavailable { .. }
        ),
        "system TTS runtime should require an executable file, log={}",
        log.path.display()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn configured_piper_command_fixture_synthesizes_valid_wav() {
    let mut log = TestLog::new("configured_piper_command_fixture_synthesizes_valid_wav");
    let temp_dir = tempfile::tempdir().expect("create piper fixture temp dir");
    let source_wav = write_source_wav(temp_dir.path().join("source.wav"));
    let model_path = temp_dir.path().join("fixture-model.onnx");
    std::fs::write(&model_path, b"fixture model").expect("write piper fixture model");
    let script_path = temp_dir.path().join("piper");
    write_executable_script(
        &script_path,
        &format!(
            r#"#!/bin/sh
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--output_file" ]; then
    shift
    out="$1"
  fi
  shift
done
cat >/dev/null
cp {} "$out"
"#,
            shell_single_quote(&source_wav.display().to_string())
        ),
    );

    let backend = PiperTtsBackend::from_paths(
        Some(script_path),
        Some(model_path),
        Some("fixture-piper".to_string()),
    );
    let audio = backend
        .synthesize("Configured piper fixture", TtsOptions::default())
        .await
        .expect("configured piper command fixture synthesizes WAV");
    let (samples, sample_rate_hz) =
        AudioRecorder::decode_wav(&audio.data).expect("decode piper fixture WAV");

    log.record(format!(
        "audio_bytes={} samples={} sample_rate={sample_rate_hz}",
        audio.data.len(),
        samples.len()
    ));
    assert_eq!(audio.backend_id, PIPER_TTS_ID);
    assert_eq!(sample_rate_hz, 16_000);
    assert!(!samples.is_empty(), "log={}", log.path.display());
}

#[cfg(unix)]
#[tokio::test]
async fn configured_system_tts_command_fixture_synthesizes_valid_wav() {
    let mut log = TestLog::new("configured_system_tts_command_fixture_synthesizes_valid_wav");
    let temp_dir = tempfile::tempdir().expect("create system TTS fixture temp dir");
    let source_wav = write_source_wav(temp_dir.path().join("source.wav"));
    let script_path = temp_dir.path().join("espeak");
    write_executable_script(
        &script_path,
        &format!(
            r#"#!/bin/sh
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-w" ]; then
    shift
    out="$1"
  fi
  shift
done
cp {} "$out"
"#,
            shell_single_quote(&source_wav.display().to_string())
        ),
    );

    let backend = SystemTtsBackend::with_command(script_path, Some("fixture-system".to_string()));
    let audio = backend
        .synthesize("Configured system TTS fixture", TtsOptions::default())
        .await
        .expect("configured system command fixture synthesizes WAV");
    let (samples, sample_rate_hz) =
        AudioRecorder::decode_wav(&audio.data).expect("decode system TTS fixture WAV");

    log.record(format!(
        "audio_bytes={} samples={} sample_rate={sample_rate_hz}",
        audio.data.len(),
        samples.len()
    ));
    assert_eq!(audio.backend_id, SYSTEM_TTS_ID);
    assert_eq!(sample_rate_hz, 16_000);
    assert!(!samples.is_empty(), "log={}", log.path.display());
}

#[test]
fn content_adaptation_golden_code_block() {
    assert_adaptation_golden(
        "content_adaptation_golden_code_block",
        "Before\n```rust\nfn main() {}\nprintln!(\"hi\");\n```\nAfter",
        "Before\nCode block in rust, 2 lines.\nAfter",
        &[ContentAdaptationRule::CodeBlock],
    );
}

#[test]
fn content_adaptation_golden_long_url() {
    assert_adaptation_golden(
        "content_adaptation_golden_long_url",
        "Open https://example.com/really/long/path/with/query?alpha=one&beta=two&gamma=three now",
        "Open link to example.com, path omitted now",
        &[ContentAdaptationRule::LongUrl],
    );
}

#[test]
fn content_adaptation_golden_markdown_table() {
    assert_adaptation_golden(
        "content_adaptation_golden_markdown_table",
        "Summary\n| Backend | Status |\n| --- | --- |\n| piper | unavailable |\n| fixture | available |",
        "Summary\nTable with 2 columns and 2 data rows.",
        &[ContentAdaptationRule::MarkdownTable],
    );
}

#[test]
fn content_adaptation_golden_noisy_logs() {
    assert_adaptation_golden(
        "content_adaptation_golden_noisy_logs",
        "2026-05-18T10:00:00Z INFO starting\n2026-05-18T10:00:01Z WARN retrying\n2026-05-18T10:00:02Z ERROR failed\nat crate::module::call\nDone",
        "Log excerpt with 4 lines, 1 errors, and 1 warnings.\nDone",
        &[ContentAdaptationRule::NoisyLog],
    );
}

#[test]
fn config_accepts_l4_tts_backend_ids_without_requiring_models() {
    let log = TestLog::new("config_accepts_l4_tts_backend_ids_without_requiring_models");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "piper"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "system-tts"
kind = "system"
runtime = "/definitely/missing/say"

[[voice.backends.tts]]
id = "piper"
kind = "local"
model = "/definitely/missing/model.onnx"
"#,
    )
    .expect("L4 TTS config parses without model availability checks");

    assert_eq!(config.pipeline.default_asr, FIXTURE_ASR_ID);
    assert_eq!(config.pipeline.default_tts.as_deref(), Some(PIPER_TTS_ID));
    assert!(
        VoiceBackendRegistry::from_config(&config).is_ok(),
        "registry should report unavailable TTS at runtime instead of failing config, log={}",
        log.path.display()
    );
}

#[test]
fn competing_sherpa_tts_profiles_register_without_model_downloads() {
    let mut log = TestLog::new("competing_sherpa_tts_profiles_register_without_model_downloads");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "kokoro"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "sherpa-onnx-tts"
kind = "sherpa-onnx-tts"
model_family = "kokoro"
model = "/definitely/missing/tts/kokoro-int8-multi-lang-v1_1"
voice = "af_maple"
speaker_id = 0
language = "en"

[[voice.backends.tts]]
id = "kokoro"
kind = "sherpa-onnx-tts"
model_family = "kokoro"
model = "/definitely/missing/tts/kokoro-int8-multi-lang-v1_1"
voice = "af_maple"
speaker_id = 0
language = "en"

[[voice.backends.tts]]
id = "kitten"
kind = "sherpa-onnx-tts"
model_family = "kitten"
model = "/definitely/missing/tts/kitten-nano-en-v0_8-int8"
voice = "expr-voice-2-f"
speaker_id = 0
language = "en"
"#,
    )
    .expect("Sherpa ONNX TTS config parses");
    let registry = VoiceBackendRegistry::from_config(&config).expect("registry initializes");
    let generic = registry.tts(SHERPA_ONNX_TTS_ID).expect("generic Sherpa TTS registered");
    let kokoro = registry.tts(KOKORO_TTS_ID).expect("Kokoro TTS registered");
    let kitten = registry.tts(KITTEN_TTS_ID).expect("Kitten TTS registered");
    log.record(format!(
        "generic={:?} kokoro={:?} kitten={:?}",
        generic.voices(),
        kokoro.voices(),
        kitten.voices()
    ));

    assert_eq!(generic.id(), SHERPA_ONNX_TTS_ID);
    assert_eq!(kokoro.id(), KOKORO_TTS_ID);
    assert_eq!(kitten.id(), KITTEN_TTS_ID);
    // The v1.1 model's speaker table (kokoro_speakers.rs): af_maple is 0.
    assert_eq!(kokoro.capabilities().voices, vec!["af_maple"]);
    assert_eq!(kitten.capabilities().voices, vec!["expr-voice-2-f"]);
    assert!(matches!(
        kokoro.availability(),
        BackendAvailability::Unavailable { .. }
    ));
    assert!(matches!(
        kitten.availability(),
        BackendAvailability::Unavailable { .. }
    ));
}

fn assert_adaptation_golden(
    test_name: &str,
    input: &str,
    expected: &str,
    expected_rules: &[ContentAdaptationRule],
) {
    let mut log = TestLog::new(test_name);
    let adaptation = adapt_tts_content(input);
    log.record(format!("adaptation={adaptation:?}"));

    assert_eq!(adaptation.text, expected, "log={}", log.path.display());
    assert_eq!(
        adaptation.rules_applied,
        expected_rules,
        "log={}",
        log.path.display()
    );
}

#[cfg(unix)]
fn write_source_wav(path: PathBuf) -> PathBuf {
    let samples = vec![0.12; 1_600];
    let wav = AudioRecorder::encode_wav(&samples, 16_000).expect("encode source WAV");
    std::fs::write(&path, wav).expect("write source WAV");
    path
}

#[cfg(unix)]
fn write_executable_script(path: &std::path::Path, script: &str) {
    std::fs::write(path, script).expect("write command fixture script");
    let mut permissions =
        std::fs::metadata(path).expect("read command fixture metadata").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).expect("mark command fixture executable");
}

#[cfg(unix)]
fn shell_single_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\"'\"'"))
}
