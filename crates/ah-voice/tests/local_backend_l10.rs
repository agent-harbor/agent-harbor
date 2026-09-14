// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{AudioInput, VoicePipeline, VoicePipelineOptions};
use ah_voice::capture::{
    AudioCaptureBackend, AudioCaptureDevice, AudioDeviceSelection, CaptureDeviceState,
};
use ah_voice::model_manager::{self, CachedModelIntegrity, WhisperModel};
use ah_voice::pipeline::BackendVoicePipeline;
use ah_voice::{
    AudioRecorder, FakeAudioCaptureBackend, RealCorpusManifest, VoiceArtifactKind,
    VoiceArtifactLogEntry, VoiceArtifactStore, VoiceConfig, VoicePrivacyConfig,
    run_platform_audio_diagnostic,
};
use std::fs::{File, create_dir_all, read_to_string};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l10");
        create_dir_all(&dir).expect("create L10 test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let mut file = File::create(&path).expect("create L10 test log");
        writeln!(file, "test={test_name}").expect("write L10 test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write L10 test log");
    }
}

#[tokio::test]
async fn privacy_config_redacts_transcripts_and_disables_audio_retention() {
    let mut log = TestLog::new("privacy_config_redacts_transcripts_and_disables_audio_retention");
    let artifact_dir = tempfile::tempdir().expect("create artifact dir");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.privacy]
save_input_audio = false
save_tts_audio = false
save_transcripts = false
audio_retention_days = 0
transcript_retention_days = 0

[voice.pipeline]
default_asr = "fixture-asr"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
transcript = "Harbor please file the private AgentHarborFS incident"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
    )
    .expect("parse privacy config");
    assert_eq!(
        config.privacy,
        VoicePrivacyConfig {
            save_input_audio: false,
            save_tts_audio: false,
            save_transcripts: false,
            audio_retention_days: Some(0),
            transcript_retention_days: Some(0),
        }
    );

    let pipeline = BackendVoicePipeline::from_config("l10-privacy", &config).expect("pipeline");
    let output = pipeline
        .transcribe_prompt(
            speech_wav_input(),
            VoicePipelineOptions {
                artifact_dir: Some(artifact_dir.path().to_path_buf()),
                ..VoicePipelineOptions::default()
            },
        )
        .await
        .expect("transcribe with privacy");
    log.record(format!("output={output:?}"));

    assert!(output.artifacts.input_audio_id.is_none());
    let turn_id = output
        .artifacts
        .turn_metadata_id
        .expect("metadata is retained without raw transcript");
    let metadata_path = only_file_with_prefix(artifact_dir.path(), &turn_id);
    let metadata = read_to_string(&metadata_path).expect("read redacted metadata");
    log.record(&metadata);

    assert!(!metadata.contains("private AgentHarborFS incident"));
    assert!(!metadata.contains("\"transcript\""));
    assert!(metadata.contains("transcript_hash"));
    assert!(metadata.contains("input_audio_blake3"));
    assert!(
        artifact_dir.path().read_dir().expect("read artifact dir").all(|entry| !entry
            .expect("artifact entry")
            .file_name()
            .to_string_lossy()
            .starts_with("voice-input-")),
        "log={}",
        log.path.display()
    );

    let log_entry = VoiceArtifactLogEntry::skipped(
        VoiceArtifactKind::InputAudio,
        b"raw-private-audio",
        "disabled in test",
    );
    let structured = serde_json::to_string(&log_entry).expect("serialize structured log");
    assert!(!structured.contains("private AgentHarborFS incident"));
    assert!(structured.contains("blake3"));
}

#[test]
fn retention_policy_can_purge_saved_audio_and_transcript_artifacts() {
    let mut log = TestLog::new("retention_policy_can_purge_saved_audio_and_transcript_artifacts");
    let artifact_dir = tempfile::tempdir().expect("create artifact dir");
    let store = VoiceArtifactStore::new(artifact_dir.path());
    let audio = speech_wav_input();
    let audio_record = store.persist_input_audio(&audio).expect("persist audio");
    let metadata_record = store
        .persist_metadata(&serde_json::json!({"transcript": "delete me"}))
        .expect("persist metadata");
    log.record(format!(
        "audio={} metadata={}",
        audio_record.path.display(),
        metadata_record.path.display()
    ));

    let report = store
        .purge_for_privacy(
            &VoicePrivacyConfig {
                audio_retention_days: Some(0),
                transcript_retention_days: Some(0),
                ..VoicePrivacyConfig::default()
            },
            SystemTime::now(),
        )
        .expect("purge artifacts");
    log.record(serde_json::to_string_pretty(&report).expect("serialize purge report"));

    assert_eq!(report.deleted.len(), 2, "log={}", log.path.display());
    assert!(!audio_record.path.exists());
    assert!(!metadata_record.path.exists());
}

#[test]
fn real_spoken_corpus_seed_reports_integrity_without_claiming_human_audio() {
    let mut log =
        TestLog::new("real_spoken_corpus_seed_reports_integrity_without_claiming_human_audio");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/voice/real")
        .canonicalize()
        .expect("real corpus fixture root");
    let manifest =
        RealCorpusManifest::from_json_file(&root.join("manifest.json")).expect("load manifest");
    let report = manifest.report(&root).expect("real corpus report");
    log.record(serde_json::to_string_pretty(&report).expect("serialize report"));

    assert_eq!(report.integrity.missing_phenomena, Vec::<String>::new());
    assert_eq!(report.integrity.human_spoken_cases, 0);
    assert_eq!(report.integrity.placeholder_or_pending_cases, 3);
    assert_eq!(report.benchmark_rows.len(), 3);
    assert!(report.benchmark_rows.iter().all(|row| !row.audio_available));
    assert!(
        report.benchmark_rows.iter().all(|row| row
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not been checked in"))),
        "log={}",
        log.path.display()
    );
}

#[test]
fn real_spoken_corpus_validates_human_audio_checksums() {
    let mut log = TestLog::new("real_spoken_corpus_validates_human_audio_checksums");
    let root = tempfile::tempdir().expect("create real corpus temp root");
    let audio = speech_wav_input().data;
    let audio_path = root.path().join("recording.wav");
    std::fs::write(&audio_path, &audio).expect("write human recording fixture");
    let sha256 = sha256_hex(&audio);
    let manifest = human_spoken_manifest(&sha256);

    let report = manifest
        .integrity_report(root.path())
        .expect("human recording integrity report");
    log.record(serde_json::to_string_pretty(&report).expect("serialize integrity report"));

    assert_eq!(report.human_spoken_cases, 1);
    assert_eq!(report.unavailable_cases, Vec::<String>::new());

    let bad_manifest =
        human_spoken_manifest("0000000000000000000000000000000000000000000000000000000000000000");
    let err = bad_manifest
        .integrity_report(root.path())
        .expect_err("checksum mismatch should fail integrity");
    assert!(
        err.to_string().contains("checksum mismatch"),
        "log={}",
        log.path.display()
    );
}

#[test]
fn whisper_model_checksum_validation_rejects_corrupt_cache() {
    let mut log = TestLog::new("whisper_model_checksum_validation_rejects_corrupt_cache");
    let cache = tempfile::tempdir().expect("create cache dir");
    let corrupt_path = model_manager::model_path_in(WhisperModel::Tiny, cache.path());
    std::fs::write(&corrupt_path, b"not a real whisper model").expect("write corrupt model");

    let integrity = model_manager::validate_cached_model_in(WhisperModel::Tiny, cache.path())
        .expect("validate corrupt model");
    log.record(format!("integrity={integrity:?}"));
    let CachedModelIntegrity::Corrupt {
        expected_sha256,
        actual_sha256,
        bytes,
        ..
    } = integrity
    else {
        panic!("expected corrupt cache, log={}", log.path.display());
    };
    assert_eq!(expected_sha256, WhisperModel::Tiny.metadata().sha256);
    assert_ne!(actual_sha256, expected_sha256);
    assert_eq!(bytes, 24);

    let err = model_manager::ensure_model_in(WhisperModel::Tiny, cache.path())
        .expect_err("corrupt cache should be rejected");
    let message = err.to_string();
    assert!(message.contains("cache is corrupt"));
    assert!(message.contains("curl -L -o"));
    assert!(message.contains(WhisperModel::Tiny.download_url()));
}

#[test]
fn fake_capture_backend_reports_no_permission_unavailable_and_hotplug() {
    let mut log =
        TestLog::new("fake_capture_backend_reports_no_permission_unavailable_and_hotplug");
    let backend = FakeAudioCaptureBackend::new(
        vec![
            AudioCaptureDevice {
                id: "denied".to_string(),
                name: "Denied microphone".to_string(),
                is_default: true,
                state: CaptureDeviceState::PermissionDenied,
            },
            AudioCaptureDevice {
                id: "gone".to_string(),
                name: "Hotplug microphone".to_string(),
                is_default: false,
                state: CaptureDeviceState::Available,
            },
        ],
        speech_wav_input().data,
    );
    log.record(format!(
        "devices={:?}",
        backend.list_input_devices().expect("list fake devices")
    ));

    let denied = backend
        .capture_wav(&AudioDeviceSelection::Default, Duration::from_millis(100))
        .expect_err("permission denied device should fail");
    assert!(denied.to_string().contains("permission denied"));

    backend.set_devices(vec![AudioCaptureDevice {
        id: "unavailable".to_string(),
        name: "Unavailable microphone".to_string(),
        is_default: true,
        state: CaptureDeviceState::Unavailable,
    }]);
    let unavailable = backend
        .capture_wav(&AudioDeviceSelection::Default, Duration::from_millis(100))
        .expect_err("unavailable device should fail");
    assert!(unavailable.to_string().contains("unavailable"));

    backend.set_devices(Vec::new());
    let hotplug = backend
        .capture_wav(
            &AudioDeviceSelection::Id("gone".to_string()),
            Duration::from_millis(100),
        )
        .expect_err("removed hotplug device should fail");
    assert!(
        hotplug.to_string().contains("no longer available"),
        "log={}",
        log.path.display()
    );
}

#[test]
fn platform_audio_diagnostic_runs_without_env_gate_and_reports_structured_status() {
    let mut log = TestLog::new(
        "platform_audio_diagnostic_runs_without_env_gate_and_reports_structured_status",
    );
    let started = Instant::now();
    let report = run_platform_audio_diagnostic();
    let elapsed = started.elapsed();
    log.record(serde_json::to_string_pretty(&report).expect("serialize platform diagnostic"));
    log.record(format!("elapsed_ms={}", elapsed.as_millis()));

    assert!(report.opt_in);
    assert!(!report.platform.is_empty());
    assert!(
        elapsed < Duration::from_secs(10),
        "platform audio diagnostic should enumerate devices without blocking on capture config probes, elapsed={elapsed:?}, log={}",
        log.path.display()
    );
    if report.available {
        assert!(!report.devices.is_empty(), "log={}", log.path.display());
    } else {
        assert!(
            report.reason.is_some()
                || report
                    .devices
                    .iter()
                    .all(|device| device.state != ah_voice::CaptureDeviceState::Available),
            "unavailable diagnostic should include an error or no available devices, log={}",
            log.path.display()
        );
    }
}

fn speech_wav_input() -> AudioInput {
    let samples = vec![0.2; 1_600];
    AudioInput::wav(AudioRecorder::encode_wav(&samples, 16_000).expect("speech WAV"))
}

fn only_file_with_prefix(root: &Path, prefix: &str) -> PathBuf {
    root.read_dir()
        .expect("read artifact dir")
        .map(|entry| entry.expect("artifact entry").path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .expect("artifact file with prefix")
}

fn human_spoken_manifest(sha256: &str) -> RealCorpusManifest {
    RealCorpusManifest {
        schema_version: 1,
        corpus_id: "checksum-test".to_string(),
        cases: vec![ah_voice::RealCorpusCase {
            id: "human-recording".to_string(),
            reference: "Harbor check the checksum".to_string(),
            phenomena: vec![
                "microphone_noise".to_string(),
                "accent".to_string(),
                "pause".to_string(),
                "clipping".to_string(),
                "room_echo".to_string(),
                "project_term_pronunciation".to_string(),
            ],
            recording_status: ah_voice::RealCorpusRecordingStatus::HumanSpoken,
            audio_file: Some(PathBuf::from("recording.wav")),
            sha256: Some(sha256.to_string()),
            notes: None,
        }],
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}
