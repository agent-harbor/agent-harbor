// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour of the spoken-text helpers and the threshold VAD that the earlier
//! tests leave open: a dense log excerpt is summarized whatever level its lines
//! carry, `TRACE` and `FATAL` included; the fixture ASR backend answers the
//! plain-text `TranscriptionProvider` compatibility call with its configured
//! transcripts; a leader-phrase word of five or more letters may differ by one
//! substituted letter but not by two edits; and the threshold VAD backend
//! reports the id it was created with, closes the segment still open when its
//! stream is finished, and reads raw 16-bit PCM as a fraction of full scale.
//! These tests were added to kill surviving cargo-mutants mutants in the
//! `content`, `fixtures`, `leader` and `vad` modules.

use ah_voice::backend::VadResult;
use ah_voice::{
    AudioFormat, AudioInput, AudioRecorder, ContentAdaptationRule, FixtureAsrBackend,
    LeaderPhraseConfig, LeaderPhraseRejectReason, LeaderPhraseResult, THRESHOLD_VAD_ID,
    ThresholdVadBackend, TranscriptionProvider, VadBackend, VadOptions, VadSegmentEndReason,
    VadStreamChunk, VoiceBackendRegistry, VoiceConfig, adapt_tts_content, strip_leader_phrase,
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
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-text-vad");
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

/// Sample rate of the VAD tests: one sample per millisecond, so the option
/// values in milliseconds read directly as sample counts.
const VAD_RATE_HZ: u32 = 1_000;

// --- TTS content adaptation: log excerpts ------------------------------------

/// A dense log excerpt is spoken as one summary sentence instead of line by
/// line (module docs of `content`: "dense log excerpts"), and a log line is a
/// line that opens with a log level. `TRACE` and `FATAL` are levels like the
/// others: three `FATAL` lines are an excerpt whose lines all count as errors,
/// three `TRACE` lines are an excerpt with no error and no warning, and a
/// `TRACE` or `FATAL` line inside a run of `ERROR` lines belongs to the same
/// excerpt instead of splitting it into runs too short to summarize.
// Kills: content.rs:218 replace || with && in is_noisy_log_line
#[test]
fn trace_and_fatal_log_lines_are_summarized_like_every_other_level() {
    let mut log = TestLog::new("trace_and_fatal_log_lines_are_summarized_like_every_other_level");
    let cases = [
        (
            concat!(
                "The worker crashed.\n",
                "FATAL out of memory in worker 3\n",
                "FATAL core dumped\n",
                "FATAL supervisor giving up\n",
                "Restart it?",
            ),
            concat!(
                "The worker crashed.\n",
                "Log excerpt with 3 lines, 3 errors, and 0 warnings.\n",
                "Restart it?",
            ),
        ),
        (
            concat!(
                "TRACE entering handler\n",
                "TRACE parsed request body\n",
                "TRACE leaving handler",
            ),
            "Log excerpt with 3 lines, 0 errors, and 0 warnings.",
        ),
        (
            concat!(
                "ERROR connection refused\n",
                "TRACE retry scheduled in 5s\n",
                "ERROR connection refused\n",
                "FATAL giving up after 2 retries",
            ),
            "Log excerpt with 4 lines, 3 errors, and 0 warnings.",
        ),
    ];

    for (input, expected) in cases {
        let adaptation = adapt_tts_content(input);
        log.record(format!("input={input:?} adaptation={adaptation:?}"));
        assert_eq!(
            adaptation.text,
            expected,
            "input={input:?}, log={}",
            log.path.display()
        );
        assert_eq!(
            adaptation.rules_applied,
            [ContentAdaptationRule::NoisyLog],
            "input={input:?}, log={}",
            log.path.display()
        );
    }
}

// --- Fixture ASR: the plain-text compatibility call --------------------------

/// `FixtureAsrBackend` is the "deterministic ASR backend that returns
/// configured transcripts", and it answers the plain-`String`
/// `TranscriptionProvider` compatibility call ("Transcribe WAV audio data to
/// text") with the same transcripts: its default text, or a configured
/// sequence in order before it falls back to the final one. The plain text is
/// the text of the structured transcript the same backend returns.
// Kills: fixtures.rs:160 FixtureAsrBackend's TranscriptionProvider::transcribe -> Ok("xyzzy")
#[test]
fn fixture_asr_plain_text_transcription_returns_the_configured_transcripts() {
    let mut log =
        TestLog::new("fixture_asr_plain_text_transcription_returns_the_configured_transcripts");
    let wav = AudioRecorder::encode_wav(&[0.0; 160], 16_000).expect("encode a silent WAV");

    let single = FixtureAsrBackend::with_default_text("fix the login test");
    let provider: &dyn TranscriptionProvider = &single;
    let text = provider.transcribe(&wav).expect("fixture ASR transcribes to plain text");
    let structured = provider
        .transcribe_structured(&wav)
        .expect("fixture ASR transcribes to a structured transcript");
    log.record(format!("text={text:?} structured={structured:?}"));
    assert_eq!(
        text,
        "fix the login test",
        "the plain text must be the configured transcript, log={}",
        log.path.display()
    );
    assert_eq!(text, structured.text, "log={}", log.path.display());

    let sequence = FixtureAsrBackend::with_transcript_sequence([
        "open the dashboard".to_string(),
        "run the login tests".to_string(),
    ]);
    let provider: &dyn TranscriptionProvider = &sequence;
    let turns = (0..3)
        .map(|_| provider.transcribe(&wav).expect("fixture ASR transcribes the next turn"))
        .collect::<Vec<_>>();
    log.record(format!("turns={turns:?}"));
    assert_eq!(
        turns,
        [
            "open the dashboard",
            "run the login tests",
            "run the login tests"
        ],
        "the sequence is returned in order, then its final transcript repeats, log={}",
        log.path.display()
    );
}

// --- Leader phrase: one edit, not two -----------------------------------------

/// `strip_leader_phrase` lets "a word of five or more letters ... differ by
/// one edit, so transcription variants ... still match". A substituted letter
/// is one edit: "Harber" or "Harbar" for "Harbor", and "pleaze" for "please",
/// still address the leader, and the whole command after the phrase is
/// returned.
// Kills: leader.rs:192 replace += with *= in edit_distance_at_most_one
#[test]
fn leader_phrase_accepts_a_word_with_one_substituted_letter() {
    let mut log = TestLog::new("leader_phrase_accepts_a_word_with_one_substituted_letter");
    let config = LeaderPhraseConfig::default();
    let cases = [
        ("Harber, please fix the login test.", "fix the login test."),
        ("Hey Harbar please run the ACP bridge", "run the ACP bridge"),
        ("Harbor, pleaze open the WebUI", "open the WebUI"),
    ];

    for (heard, command) in cases {
        let result = strip_leader_phrase(heard, &config);
        log.record(format!("heard={heard:?} result={result:?}"));
        assert_eq!(
            result,
            LeaderPhraseResult {
                command: Some(command.to_string()),
                reject_reason: None,
            },
            "{heard:?} differs from the leader phrase by one substituted letter, log={}",
            log.path.display()
        );
    }
}

/// The tolerance is one edit, not two: a word two edits away from a phrase
/// word is another word. "Arbors" is "Harbor" without its "H" and with an "s"
/// added, and "leases" is "please" without its "p" and with an "s" added, so
/// an utterance that opens with them does not address the leader, although
/// each has the length of the word it resembles.
// Kills: leader.rs:192 replace += with *= in edit_distance_at_most_one
#[test]
fn leader_phrase_rejects_a_word_two_edits_from_the_phrase() {
    let mut log = TestLog::new("leader_phrase_rejects_a_word_two_edits_from_the_phrase");
    let config = LeaderPhraseConfig::default();
    let cases = [
        (
            "Arbors, please fix the login test.",
            LeaderPhraseRejectReason::MissingLeader,
        ),
        (
            "Harbor, leases fix the login test.",
            LeaderPhraseRejectReason::MissingSuffix,
        ),
    ];

    for (heard, reason) in cases {
        let result = strip_leader_phrase(heard, &config);
        log.record(format!("heard={heard:?} result={result:?}"));
        assert_eq!(
            result,
            LeaderPhraseResult {
                command: None,
                reject_reason: Some(reason),
            },
            "{heard:?} is two edits from the leader phrase, log={}",
            log.path.display()
        );
    }
}

// --- Threshold VAD -------------------------------------------------------------

fn vad_chunk(sequence: u64, end_of_input: bool, samples: &[f32]) -> VadStreamChunk {
    VadStreamChunk {
        samples: samples.to_vec(),
        sample_rate_hz: VAD_RATE_HZ,
        sequence,
        end_of_input,
    }
}

/// `(start_ms, end_ms)` of each detected speech segment.
fn segment_spans_ms(result: &VadResult) -> Vec<(u64, u64)> {
    result
        .segments
        .iter()
        .map(|segment| (segment.start_ms, segment.end_ms))
        .collect()
}

/// `count` samples at `level`, alternating in sign like a waveform.
fn alternating(level: i16, count: usize) -> impl Iterator<Item = i16> {
    (0..count).map(move |index| if index % 2 == 0 { level } else { -level })
}

/// A mono 16-bit PCM WAV holding exactly `samples`.
fn wav_16_bit(samples: &[i16], sample_rate_hz: u32) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sample_rate_hz,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(&mut cursor, spec).expect("start a 16-bit WAV");
        for &sample in samples {
            writer.write_sample(sample).expect("write a WAV sample");
        }
        writer.finalize().expect("finalize the 16-bit WAV");
    }
    cursor.into_inner()
}

/// `VadBackend::id` is the "stable backend id". The threshold backend reports
/// `threshold-vad` (`THRESHOLD_VAD_ID`), or the id it was created with
/// (`ThresholdVadBackend::with_id`, "a threshold backend with a custom id"),
/// the same id its capabilities advertise; and a config entry
/// `id = "threshold-vad"` is found in the registry under that id.
// Kills: vad.rs:46 <impl VadBackend for ThresholdVadBackend>::id -> "xyzzy"
#[test]
fn threshold_vad_backend_reports_and_registers_under_its_id() {
    let mut log = TestLog::new("threshold_vad_backend_reports_and_registers_under_its_id");
    let default_backend = ThresholdVadBackend::default();
    let desk_backend = ThresholdVadBackend::with_id("desk-vad");
    let config = VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_vad = "threshold-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.vad]]
id = "threshold-vad"
"#,
    )
    .expect("threshold VAD config parses");
    let registry = VoiceBackendRegistry::from_config(&config).expect("registry initializes");
    let registered = registry.vad(THRESHOLD_VAD_ID);
    log.record(format!(
        "default id={} desk id={} desk capabilities={:?} registered={}",
        default_backend.id(),
        desk_backend.id(),
        desk_backend.capabilities(),
        registered.as_ref().map_or("none", |backend| backend.id())
    ));

    assert_eq!(
        default_backend.id(),
        THRESHOLD_VAD_ID,
        "log={}",
        log.path.display()
    );
    assert_eq!(desk_backend.id(), "desk-vad", "log={}", log.path.display());
    assert_eq!(
        desk_backend.capabilities().backend_id,
        desk_backend.id(),
        "log={}",
        log.path.display()
    );
    let registered = registered.unwrap_or_else(|| {
        panic!(
            "the configured threshold VAD must be registered under {THRESHOLD_VAD_ID}, log={}",
            log.path.display()
        )
    });
    assert_eq!(
        registered.id(),
        THRESHOLD_VAD_ID,
        "log={}",
        log.path.display()
    );
}

/// `VadStream::finish` must "finish the stream and close any open segment".
/// Speech still going on when the caller stops pushing audio is closed at the
/// end of input and reported by `finish`, with the samples it covered and the
/// stream's backend id, and the stream has no open segment afterwards.
/// Finishing it again reports nothing new.
// Kills: vad.rs:433 <impl VadStream for ThresholdVadStream>::finish -> Ok(Default::default())
#[test]
fn finishing_a_threshold_vad_stream_closes_the_open_segment() {
    let mut log = TestLog::new("finishing_a_threshold_vad_stream_closes_the_open_segment");
    let options = VadOptions {
        threshold: 0.1,
        min_speech_ms: 2,
        pre_roll_ms: 0,
        post_roll_ms: 0,
        silence_timeout_ms: 50,
        max_segment_ms: 1_000,
    };
    let mut stream = ThresholdVadBackend::with_id("desk-vad")
        .start_stream(VAD_RATE_HZ, options)
        .expect("start threshold VAD stream");
    // Samples 0-1 are quiet; 2-4 are speech that is still going on when the
    // caller stops pushing audio.
    let input = [0.0, 0.01, 0.5, -0.6, 0.4];

    let pushed = stream.push_chunk(vad_chunk(0, false, &input)).expect("push speech");
    let finished = stream.finish().expect("finish the stream");
    let finished_again = stream.finish().expect("finish the stream again");
    log.record(format!("pushed={pushed:?}"));
    log.record(format!("finished={finished:?}"));
    log.record(format!("finished_again={finished_again:?}"));

    assert!(
        pushed.open_segment && pushed.closed_segments.is_empty(),
        "the speech is still open before finish, log={}",
        log.path.display()
    );
    let [segment] = finished.closed_segments.as_slice() else {
        panic!(
            "finish must close the open segment, got {:?}, log={}",
            finished.closed_segments,
            log.path.display()
        );
    };
    assert_eq!(
        segment.reason,
        VadSegmentEndReason::EndOfInput,
        "log={}",
        log.path.display()
    );
    assert_eq!(
        (segment.speech_start_sample, segment.speech_end_sample),
        (2, 5),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        (segment.segment.start_ms, segment.segment.end_ms),
        (2, 5),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        segment.samples,
        input[2..].to_vec(),
        "the closed segment holds the speech samples, log={}",
        log.path.display()
    );
    assert_eq!(
        finished.backend_id,
        "desk-vad",
        "log={}",
        log.path.display()
    );
    assert!(
        !finished.open_segment && finished.discarded_segments.is_empty(),
        "log={}",
        log.path.display()
    );
    assert!(
        finished_again.closed_segments.is_empty()
            && finished_again.discarded_segments.is_empty()
            && !finished_again.open_segment,
        "a finished stream has nothing left to close, log={}",
        log.path.display()
    );
}

/// Raw 16-bit PCM (`AudioFormat::PcmI16`, "raw signed 16-bit integer PCM
/// samples") is the same audio as a 16-bit WAV of the same samples. The
/// threshold backend detects speech by "absolute sample amplitude" against a
/// threshold of at most 1.0, a fraction of full scale, so a 16-bit sample
/// counts by its fraction of `i16::MAX`: samples at +-1,000 (3% of full scale)
/// stay below a 0.1 threshold and samples at +-16,384 (half of full scale) are
/// speech. Only the loud stretch in the middle is a segment.
// Kills: vad.rs:503 replace / with % in decode_audio_input
#[tokio::test]
async fn raw_16_bit_pcm_is_detected_like_a_16_bit_wav_of_the_same_samples() {
    let mut log = TestLog::new("raw_16_bit_pcm_is_detected_like_a_16_bit_wav_of_the_same_samples");
    // 40 ms: 10 quiet samples, 20 loud ones, 10 quiet ones.
    let samples: Vec<i16> = alternating(1_000, 10)
        .chain(alternating(16_384, 20))
        .chain(alternating(1_000, 10))
        .collect();
    let pcm = AudioInput {
        data: samples.iter().flat_map(|sample| sample.to_le_bytes()).collect(),
        format: AudioFormat::PcmI16,
        sample_rate_hz: Some(VAD_RATE_HZ),
        channels: Some(1),
        fixture_id: None,
    };
    let wav = AudioInput::wav(wav_16_bit(&samples, VAD_RATE_HZ));
    // A segment ends after 5 ms of silence; no pre- or post-roll widens it.
    let options = VadOptions {
        threshold: 0.1,
        min_speech_ms: 0,
        pre_roll_ms: 0,
        post_roll_ms: 0,
        silence_timeout_ms: 5,
        max_segment_ms: 60_000,
    };
    let backend = ThresholdVadBackend::default();

    let from_pcm = backend
        .detect(pcm, options.clone())
        .await
        .expect("detect speech in raw 16-bit PCM");
    let from_wav = backend.detect(wav, options).await.expect("detect speech in a 16-bit WAV");
    log.record(format!("from_pcm={from_pcm:?}"));
    log.record(format!("from_wav={from_wav:?}"));

    assert_eq!(
        segment_spans_ms(&from_pcm),
        [(10, 30)],
        "only the loud stretch is speech, log={}",
        log.path.display()
    );
    assert!(from_pcm.speech_detected, "log={}", log.path.display());
    assert_eq!(from_pcm.audio_duration_ms, 40, "log={}", log.path.display());
    assert_eq!(
        from_pcm,
        from_wav,
        "raw 16-bit PCM and a 16-bit WAV of the same samples are the same audio, log={}",
        log.path.display()
    );
}
