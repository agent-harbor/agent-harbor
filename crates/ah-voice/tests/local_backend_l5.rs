// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_voice::backend::{VadBackend, VadOptions, VadSegmentEndReason, VadStreamChunk};
use ah_voice::{
    ONNX_VAD_ID, THRESHOLD_VAD_ID, ThresholdVadBackend, VoiceBackendRegistry, VoiceConfig,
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
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-l5");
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

#[test]
fn threshold_vad_stream_closes_chunked_speech_with_pre_and_post_roll() {
    let mut log = TestLog::new("threshold_vad_stream_closes_chunked_speech_with_pre_and_post_roll");
    let backend = ThresholdVadBackend::default();
    let mut stream = backend
        .start_stream(
            1_000,
            VadOptions {
                threshold: 0.10,
                min_speech_ms: 1,
                pre_roll_ms: 2,
                post_roll_ms: 2,
                silence_timeout_ms: 3,
                max_segment_ms: 1_000,
            },
        )
        .expect("start VAD stream");

    let first = stream
        .push_chunk(chunk(0, false, &[0.0, 0.0, 0.0, 0.0, 0.0]))
        .expect("push initial silence");
    let second = stream
        .push_chunk(chunk(
            1,
            false,
            &[0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2, 0.2],
        ))
        .expect("push speech");
    let third = stream
        .push_chunk(chunk(2, false, &[0.0, 0.0, 0.0]))
        .expect("push closing silence");

    log.record(format!("first={first:?} second={second:?} third={third:?}"));
    assert!(first.closed_segments.is_empty());
    assert!(second.closed_segments.is_empty());
    assert_eq!(third.closed_segments.len(), 1, "log={}", log.path.display());
    let segment = &third.closed_segments[0];
    assert_eq!(segment.reason, VadSegmentEndReason::SilenceTimeout);
    assert_eq!(segment.speech_start_sample, 5);
    assert_eq!(segment.speech_end_sample, 15);
    assert_eq!(segment.audio_start_sample, 3);
    assert_eq!(segment.audio_end_sample, 17);
    assert_eq!(segment.samples.len(), 14);
    assert_eq!(segment.evidence.pre_roll_samples, 2);
    assert_eq!(segment.evidence.post_roll_samples, 2);
    assert!(!third.open_segment);
}

#[test]
fn threshold_vad_rejects_false_start_and_ignores_long_silence() {
    let mut log = TestLog::new("threshold_vad_rejects_false_start_and_ignores_long_silence");
    let backend = ThresholdVadBackend::default();
    let mut stream = backend
        .start_stream(
            1_000,
            VadOptions {
                threshold: 0.10,
                min_speech_ms: 5,
                pre_roll_ms: 2,
                post_roll_ms: 0,
                silence_timeout_ms: 2,
                max_segment_ms: 1_000,
            },
        )
        .expect("start VAD stream");

    let output = stream
        .push_chunk(chunk(0, false, &[0.0, 0.2, 0.2, 0.0, 0.0]))
        .expect("push false start");
    let silence = stream.push_chunk(chunk(1, true, &[0.0; 32])).expect("push long silence");

    log.record(format!("output={output:?} silence={silence:?}"));
    assert!(output.closed_segments.is_empty());
    assert_eq!(
        output.discarded_segments.len(),
        1,
        "log={}",
        log.path.display()
    );
    assert_eq!(output.discarded_segments[0].speech_samples, 2);
    assert!(silence.closed_segments.is_empty());
    assert!(silence.discarded_segments.is_empty());
    assert!(!silence.open_segment);
}

#[test]
fn threshold_vad_closes_oversized_segment_at_max_duration() {
    let mut log = TestLog::new("threshold_vad_closes_oversized_segment_at_max_duration");
    let backend = ThresholdVadBackend::default();
    let mut stream = backend
        .start_stream(
            1_000,
            VadOptions {
                threshold: 0.10,
                min_speech_ms: 1,
                pre_roll_ms: 0,
                post_roll_ms: 0,
                silence_timeout_ms: 10,
                max_segment_ms: 5,
            },
        )
        .expect("start VAD stream");

    let output = stream
        .push_chunk(chunk(0, false, &[0.2, 0.2, 0.2, 0.2, 0.2, 0.2]))
        .expect("push oversized speech");

    log.record(format!("output={output:?}"));
    assert_eq!(
        output.closed_segments.len(),
        1,
        "log={}",
        log.path.display()
    );
    let segment = &output.closed_segments[0];
    assert_eq!(segment.reason, VadSegmentEndReason::MaxDuration);
    assert_eq!(segment.speech_start_sample, 0);
    assert_eq!(segment.speech_end_sample, 5);
    assert_eq!(segment.samples.len(), 5);
    assert!(output.open_segment);
}

#[test]
fn onnx_vad_candidate_parses_and_reports_unavailable_without_model_load() {
    let log = TestLog::new("onnx_vad_candidate_parses_and_reports_unavailable_without_model_load");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_vad = "onnx-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.vad]]
id = "onnx-vad"
kind = "onnx"
model = "/definitely/missing/silero-vad.onnx"
"#,
    )
    .expect("ONNX VAD config parses");
    let registry = VoiceBackendRegistry::from_config(&config)
        .expect("missing ONNX model is reported at use time, not config parse time");
    let vad = registry.vad(ONNX_VAD_ID).expect("ONNX VAD registered");
    let err = match vad.start_stream(16_000, VadOptions::default()) {
        Ok(_) => panic!(
            "missing ONNX model should be unavailable, log={}",
            log.path.display()
        ),
        Err(err) => err,
    };

    assert_eq!(vad.id(), ONNX_VAD_ID);
    assert_eq!(THRESHOLD_VAD_ID, "threshold-vad");
    assert!(
        err.to_string().contains("ONNX VAD model not found"),
        "unexpected error: {err}; log={}",
        log.path.display()
    );
}

fn chunk(sequence: u64, end_of_input: bool, samples: &[f32]) -> VadStreamChunk {
    VadStreamChunk {
        samples: samples.to_vec(),
        sample_rate_hz: 1_000,
        sequence,
        end_of_input,
    }
}
