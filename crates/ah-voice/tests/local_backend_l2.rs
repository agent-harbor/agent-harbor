// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{AsrOptions, AudioInput};
use ah_voice::fixtures::{FIXTURE_ASR_ID, FIXTURE_TTS_ID};
use ah_voice::{
    DomainErrorCorrector, FixtureAsrBackend, FixtureRunEvidence, FixtureTtsBackend, LatencyMetrics,
    LeaderPhraseConfig, LeaderPhraseRejectReason, SyntheticVoiceManifest,
    SyntheticVoicePhraseCategory, TranscriptTiming, VoiceBackendRegistry, character_error_rate,
    domain_term_recovery, generate_synthetic_voice_fixtures, inspect_wav_bytes, latency_metrics,
    strip_leader_phrase, word_error_rate,
};
use std::collections::{BTreeSet, HashMap};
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
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l2");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

#[tokio::test]
async fn synthetic_fixture_generation_produces_stable_hashes() {
    let mut log = TestLog::new("synthetic_fixture_generation_produces_stable_hashes");
    let manifest = SyntheticVoiceManifest::l2_default();
    let tts = FixtureTtsBackend::default();
    let first_dir = tempfile::tempdir().expect("create first fixture output dir");
    let second_dir = tempfile::tempdir().expect("create second fixture output dir");

    let first = generate_synthetic_voice_fixtures(&manifest, &tts, first_dir.path())
        .await
        .expect("generate first fixture set");
    let second = generate_synthetic_voice_fixtures(&manifest, &tts, second_dir.path())
        .await
        .expect("generate second fixture set");

    log.record(format!(
        "aggregate_hash={} artifact_count={}",
        first.aggregate_hash,
        first.artifacts.len()
    ));
    assert_eq!(first.tts_backend_id, FIXTURE_TTS_ID);
    assert_eq!(first.aggregate_hash, second.aggregate_hash);
    assert_eq!(artifact_hashes(&first), artifact_hashes(&second));
    assert!(
        first.artifacts.iter().all(|artifact| artifact.audio_hash.len() == 64),
        "artifact hashes should be BLAKE3 hex strings, log={}",
        log.path.display()
    );

    let categories: BTreeSet<_> = manifest.phrases.iter().map(|phrase| phrase.category).collect();
    assert!(categories.contains(&SyntheticVoicePhraseCategory::LeaderStripping));
    assert!(categories.contains(&SyntheticVoicePhraseCategory::ProjectTerm));
    assert!(categories.contains(&SyntheticVoicePhraseCategory::FeedbackResponse));
    assert!(categories.contains(&SyntheticVoicePhraseCategory::ManagerTaskKickoff));
    for term in ["AgentHarborFS", "ACP", "MCP", "Slint", "ZFS", "WebUI"] {
        assert!(
            manifest.phrases.iter().any(|phrase| phrase.text.contains(term)),
            "default L2 fixture manifest should include project term {term}, log={}",
            log.path.display()
        );
    }

    let evidence_path = first_dir.path().join("evidence.json");
    first.write_json(&evidence_path).expect("write fixture evidence JSON");
    let evidence_json = std::fs::read_to_string(&evidence_path).expect("read fixture evidence");
    let parsed: FixtureRunEvidence =
        serde_json::from_str(&evidence_json).expect("parse fixture evidence JSON");
    assert_eq!(parsed, first);
}

#[tokio::test]
async fn fixture_integrity_matches_hash_manifest() {
    let mut log = TestLog::new("fixture_integrity_matches_hash_manifest");
    let manifest = SyntheticVoiceManifest::l2_default();
    let tts = FixtureTtsBackend::default();
    let output_dir = tempfile::tempdir().expect("create fixture output dir");
    let evidence = generate_synthetic_voice_fixtures(&manifest, &tts, output_dir.path())
        .await
        .expect("generate fixture set");

    for artifact in &evidence.artifacts {
        let path = output_dir.path().join(&artifact.relative_path);
        let bytes = std::fs::read(&path).expect("read generated WAV");
        let actual_hash = blake3::hash(&bytes).to_hex().to_string();
        let integrity = inspect_wav_bytes(&bytes).expect("inspect generated WAV");

        log.record(format!(
            "{} hash={} duration_ms={}",
            artifact.fixture_id, actual_hash, integrity.duration_ms
        ));
        assert_eq!(actual_hash, artifact.audio_hash);
        assert_eq!(integrity, artifact.wav);
        assert_eq!(integrity.sample_rate_hz, manifest.sample_rate_hz);
        assert_eq!(integrity.channels, 1);
        assert!(
            integrity.duration_ms > 0,
            "generated fixtures should have positive duration, log={}",
            log.path.display()
        );
    }
}

#[tokio::test]
async fn clean_generated_audio_transcribes_with_fixture_asr() {
    let mut log = TestLog::new("clean_generated_audio_transcribes_with_fixture_asr");
    let manifest = SyntheticVoiceManifest::l2_default();
    let tts = FixtureTtsBackend::default();
    let output_dir = tempfile::tempdir().expect("create fixture output dir");
    let evidence = generate_synthetic_voice_fixtures(&manifest, &tts, output_dir.path())
        .await
        .expect("generate fixture set");

    let mut asr = FixtureAsrBackend::with_default_text("unexpected fixture transcript");
    for phrase in &manifest.phrases {
        asr = asr.with_fixture_transcript(&phrase.id, &phrase.text);
    }
    let mut registry = VoiceBackendRegistry::new();
    registry.register_asr(asr);
    let asr = registry.asr(FIXTURE_ASR_ID).expect("fixture ASR registered");

    for artifact in &evidence.artifacts {
        let wav = std::fs::read(output_dir.path().join(&artifact.relative_path))
            .expect("read generated fixture audio");
        let transcript = asr
            .transcribe(
                AudioInput::wav(wav).with_fixture_id(&artifact.fixture_id),
                AsrOptions::default(),
            )
            .await
            .expect("fixture ASR transcribes generated fixture");
        let wer = word_error_rate(&artifact.text, &transcript.text);

        log.record(format!(
            "{} transcript={} wer={}",
            artifact.fixture_id, transcript.text, wer.rate
        ));
        assert_eq!(transcript.text, artifact.text);
        assert_eq!(wer.distance, 0);
        assert_eq!(wer.rate, 0.0);
    }
}

#[test]
fn metrics_known_transcript_pairs() {
    let log = TestLog::new("metrics_known_transcript_pairs");

    let wer = word_error_rate("Run AgentHarborFS tests", "run agent office tests");
    assert_eq!(
        wer.distance,
        2,
        "unexpected WER edit distance, log={}",
        log.path.display()
    );
    assert_eq!(wer.reference_units, 3);
    assert_close(wer.rate, 2.0 / 3.0, "wer rate", &log);

    let cer = character_error_rate("abc", "axc");
    assert_eq!(
        cer.distance,
        1,
        "unexpected CER edit distance, log={}",
        log.path.display()
    );
    assert_eq!(cer.reference_units, 3);
    assert_close(cer.rate, 1.0 / 3.0, "cer rate", &log);

    let latency = latency_metrics(2_000, 500);
    assert_eq!(latency.audio_duration_ms, 2_000);
    assert_eq!(latency.processing_duration_ms, 500);
    assert_eq!(latency.realtime_margin_ms, 1_500);
    assert_eq!(latency.faster_than_realtime, Some(true));
    assert_close(
        latency.real_time_factor.expect("non-zero audio duration"),
        0.25,
        "real time factor",
        &log,
    );

    let timing = TranscriptTiming {
        audio_duration_ms: Some(1_000),
        processing_duration_ms: Some(250),
    };
    assert_eq!(
        LatencyMetrics::from_timing(&timing).expect("timing is complete"),
        latency_metrics(1_000, 250)
    );
}

#[test]
fn domain_correction_improves_project_term_recovery() {
    let mut log = TestLog::new("domain_correction_improves_project_term_recovery");
    let terms = ["AgentHarborFS", "ACP", "MCP", "Slint", "ZFS", "WebUI"];
    let mut corrections = HashMap::new();
    corrections.insert("agent office".to_string(), "AgentHarborFS".to_string());
    corrections.insert("a seep".to_string(), "ACP".to_string());
    corrections.insert("em see pee".to_string(), "MCP".to_string());
    corrections.insert("slant".to_string(), "Slint".to_string());
    corrections.insert("zed eff ess".to_string(), "ZFS".to_string());
    corrections.insert("web you eye".to_string(), "WebUI".to_string());
    let corrector = DomainErrorCorrector::new(terms.iter().map(|term| term.to_string()).collect())
        .with_known_corrections(corrections);

    let reference = "AgentHarborFS routes through ACP and MCP while Slint checks ZFS for WebUI";
    let raw = "agent office routes through a seep and em see pee while slant checks zed eff ess for web you eye";
    let corrected = corrector.correct(raw);
    let recovery = domain_term_recovery(reference, raw, &corrected, &terms);
    let raw_wer = word_error_rate(reference, raw);
    let corrected_wer = word_error_rate(reference, &corrected);

    log.record(format!(
        "corrected={corrected} raw_recall={} corrected_recall={} raw_wer={} corrected_wer={}",
        recovery.raw_recall, recovery.corrected_recall, raw_wer.rate, corrected_wer.rate
    ));
    assert_eq!(corrected, reference);
    assert_eq!(recovery.reference_term_count, terms.len());
    assert_eq!(recovery.raw_recovered_count, 0);
    assert_eq!(recovery.corrected_recovered_count, terms.len());
    assert!(recovery.recall_delta > 0.0);
    assert!(corrected_wer.rate < raw_wer.rate);
}

#[test]
fn leader_phrase_accepts_and_strips_default_prefix() {
    let mut log = TestLog::new("leader_phrase_accepts_and_strips_default_prefix");
    let config = LeaderPhraseConfig::default();
    let result = strip_leader_phrase("Harbor, please run AgentHarborFS tests.", &config);

    log.record(format!("leader result={result:?}"));
    assert!(result.accepted());
    assert_eq!(result.command.as_deref(), Some("run AgentHarborFS tests."));
}

#[test]
fn leader_phrase_handles_punctuation_and_whitespace() {
    let mut log = TestLog::new("leader_phrase_handles_punctuation_and_whitespace");
    let config = LeaderPhraseConfig::default();
    let cases = [
        (
            "  harbor: please,   check WebUI status",
            "check WebUI status",
        ),
        ("HARBOR - PLEASE - start ACP bridge", "start ACP bridge"),
        (
            "Harbor please\tkick off the MCP task",
            "kick off the MCP task",
        ),
    ];

    for (input, expected) in cases {
        let result = strip_leader_phrase(input, &config);
        log.record(format!("input={input:?} result={result:?}"));
        assert!(
            result.accepted(),
            "leader phrase should accept punctuation/whitespace variant, log={}",
            log.path.display()
        );
        assert_eq!(result.command.as_deref(), Some(expected));
    }
}

#[test]
fn leader_phrase_rejects_missing_suffix_and_empty_command() {
    let mut log = TestLog::new("leader_phrase_rejects_missing_suffix_and_empty_command");
    let config = LeaderPhraseConfig::default();
    let cases = [
        (
            "Please run AgentHarborFS tests",
            LeaderPhraseRejectReason::MissingLeader,
        ),
        (
            "Harbor run AgentHarborFS tests",
            LeaderPhraseRejectReason::MissingSuffix,
        ),
        ("Harbor, please", LeaderPhraseRejectReason::EmptyCommand),
        (
            "Harborplease run tests",
            LeaderPhraseRejectReason::MissingLeader,
        ),
    ];

    for (input, expected_reason) in cases {
        let result = strip_leader_phrase(input, &config);
        log.record(format!("input={input:?} result={result:?}"));
        assert!(!result.accepted());
        assert_eq!(result.reject_reason, Some(expected_reason));
    }
}

fn artifact_hashes(evidence: &FixtureRunEvidence) -> Vec<(&str, &str)> {
    evidence
        .artifacts
        .iter()
        .map(|artifact| (artifact.fixture_id.as_str(), artifact.audio_hash.as_str()))
        .collect()
}

fn assert_close(actual: f64, expected: f64, label: &str, log: &TestLog) {
    assert!(
        (actual - expected).abs() < f64::EPSILON,
        "{label}: expected {expected}, got {actual}, log={}",
        log.path.display()
    );
}
