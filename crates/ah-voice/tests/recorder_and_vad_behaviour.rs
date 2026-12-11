// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour tests for the microphone recorder (`recorder.rs`) and the
//! streaming threshold VAD (`vad.rs`): a recording entry point that cannot
//! reach a capture device reports a `VoiceError::Recording` instead of
//! returning audio, a zero-length capture is an empty 16 kHz mono WAV, a
//! multi-channel capture is downmixed by averaging its channels, and the audio
//! after a closed or rejected VAD segment is kept as the next segment's
//! pre-roll. They were added to kill surviving cargo-mutants mutants in the
//! `recorder` and `vad` modules.
//!
//! On Linux, CPAL captures through ALSA, and libasound reads its whole
//! configuration from the files that `ALSA_CONFIG_PATH` names. The device
//! tests point it at a configuration the test writes: an empty one, in which
//! no PCM exists, or one whose `default` PCM is a virtual stereo microphone
//! that plays a raw file. Neither can reach a real microphone, and both behave
//! the same on every Linux host. The variable is process-wide and libasound
//! reads it with C `getenv`, outside Rust's environment lock, so every test
//! that calls into CPAL is `#[serial_test::serial]`.

use ah_voice::{
    AudioCaptureBackend, AudioDeviceSelection, AudioFormat, AudioRecorder, ThresholdVadBackend,
    VadBackend, VadOptions, VadSegmentEndReason, VadStreamChunk, VoiceError,
};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-recorder-vad");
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

/// The recorder's documented output: 16 kHz, mono, 16-bit PCM WAV.
const RECORDER_WAV_SPEC: (u16, u32, u16) = (1, 16_000, 16);

/// A device id that no input device of any host has.
const UNKNOWN_DEVICE_ID: &str = "ah-voice-test:no-such-capture-device";

/// Sample rate of the VAD tests: one sample per millisecond, so the option
/// values in milliseconds read directly as sample counts.
const VAD_RATE_HZ: u32 = 1_000;

/// Returns `(channels, sample_rate, bits_per_sample)` of a WAV the recorder
/// produced, failing the test when the bytes are not a WAV at all.
fn wav_spec(wav: &[u8], log: &TestLog) -> (u16, u32, u16) {
    let reader = hound::WavReader::new(std::io::Cursor::new(wav)).unwrap_or_else(|err| {
        panic!(
            "recorder output must be WAV data, got {} bytes ({err}), log={}",
            wav.len(),
            log.path.display()
        )
    });
    let spec = reader.spec();
    (spec.channels, spec.sample_rate, spec.bits_per_sample)
}

fn vad_chunk(sequence: u64, end_of_input: bool, samples: &[f32]) -> VadStreamChunk {
    VadStreamChunk {
        samples: samples.to_vec(),
        sample_rate_hz: VAD_RATE_HZ,
        sequence,
        end_of_input,
    }
}

/// 3 ms of pre-roll, 1 ms of post-roll and a 4 ms silence timeout: after a
/// segment closes, 3 quiet samples lie beyond its post-roll, exactly one
/// pre-roll's worth.
fn pre_roll_vad_options(min_speech_ms: u64) -> VadOptions {
    VadOptions {
        threshold: 0.1,
        min_speech_ms,
        pre_roll_ms: 3,
        post_roll_ms: 1,
        silence_timeout_ms: 4,
        max_segment_ms: 1_000,
    }
}

/// `pre_roll_ms` is the audio kept before a speech onset (`ah voice vad
/// --pre-roll-ms`: "Audio retained before speech onset"). When a segment
/// closes on silence, the quiet audio beyond its post-roll is the audio before
/// the next onset, so a segment that starts right after it, in the next chunk,
/// carries it as pre-roll: together the two segments cover the input with no
/// sample lost.
// Kills: vad.rs:349 replace ThresholdVadStream::replace_pre_roll_with_tail with ()
#[test]
fn threshold_vad_keeps_the_silence_after_a_closed_segment_as_the_next_pre_roll() {
    let mut log =
        TestLog::new("threshold_vad_keeps_the_silence_after_a_closed_segment_as_the_next_pre_roll");
    // Samples 0-1 are speech, 2-5 are quiet (below the 0.1 threshold, each
    // with its own value so it can be traced), 6-7 are speech again.
    let input = [0.5, 0.5, 0.01, 0.02, 0.03, 0.04, 0.6, 0.6];
    let mut stream = ThresholdVadBackend::default()
        .start_stream(VAD_RATE_HZ, pre_roll_vad_options(1))
        .expect("start threshold VAD stream");

    // Sample 5 is the fourth quiet sample: the silence timeout closes the
    // first segment there.
    let first = stream
        .push_chunk(vad_chunk(0, false, &input[..6]))
        .expect("push first utterance");
    let second = stream
        .push_chunk(vad_chunk(1, true, &input[6..]))
        .expect("push second utterance");
    log.record(format!("first={first:?}"));
    log.record(format!("second={second:?}"));

    assert_eq!(
        first.closed_segments.len(),
        1,
        "the first utterance closes on silence, log={}",
        log.path.display()
    );
    let first_segment = &first.closed_segments[0];
    assert_eq!(first_segment.reason, VadSegmentEndReason::SilenceTimeout);
    // Its speech (0-1) and its 1 ms post-roll (2).
    assert_eq!(
        (
            first_segment.audio_start_sample,
            first_segment.audio_end_sample
        ),
        (0, 3),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        first_segment.samples,
        input[..3].to_vec(),
        "log={}",
        log.path.display()
    );

    assert_eq!(
        second.closed_segments.len(),
        1,
        "the second utterance closes at the end of input, log={}",
        log.path.display()
    );
    let second_segment = &second.closed_segments[0];
    assert_eq!(second_segment.reason, VadSegmentEndReason::EndOfInput);
    assert_eq!(second_segment.speech_start_sample, 6);
    // The 3 ms before the onset at sample 6 are samples 3-5, the quiet audio
    // the first segment's post-roll did not keep.
    assert_eq!(
        second_segment.audio_start_sample,
        3,
        "the second segment must start one pre-roll before its onset, log={}",
        log.path.display()
    );
    assert_eq!(
        second_segment.evidence.pre_roll_samples,
        3,
        "log={}",
        log.path.display()
    );
    assert_eq!(
        second_segment.samples,
        input[3..].to_vec(),
        "the second segment's leading audio must be the input before its onset, log={}",
        log.path.display()
    );
    assert_eq!(
        first_segment.audio_end_sample,
        second_segment.audio_start_sample,
        "consecutive segments must not drop the audio between them, log={}",
        log.path.display()
    );
}

/// A false start shorter than `min_speech_ms` is discarded, but the quiet
/// audio beyond its post-roll is still the audio before the next onset: the
/// real utterance that follows keeps exactly one pre-roll of it.
// Kills: vad.rs:349 replace ThresholdVadStream::replace_pre_roll_with_tail with ()
#[test]
fn threshold_vad_keeps_the_silence_after_a_discarded_false_start_as_the_next_pre_roll() {
    let mut log = TestLog::new(
        "threshold_vad_keeps_the_silence_after_a_discarded_false_start_as_the_next_pre_roll",
    );
    // Sample 0 is a 1 ms false start, 1-4 are quiet, 5-7 are a 3 ms utterance.
    let input = [0.5, 0.01, 0.02, 0.03, 0.04, 0.6, 0.6, 0.6];
    let mut stream = ThresholdVadBackend::default()
        .start_stream(VAD_RATE_HZ, pre_roll_vad_options(3))
        .expect("start threshold VAD stream");

    let false_start =
        stream.push_chunk(vad_chunk(0, false, &input[..5])).expect("push false start");
    let utterance = stream.push_chunk(vad_chunk(1, true, &input[5..])).expect("push utterance");
    log.record(format!("false_start={false_start:?}"));
    log.record(format!("utterance={utterance:?}"));

    assert!(
        false_start.closed_segments.is_empty(),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        false_start.discarded_segments.len(),
        1,
        "the 1 ms false start is shorter than min_speech_ms and is discarded, log={}",
        log.path.display()
    );
    assert_eq!(false_start.discarded_segments[0].speech_samples, 1);

    assert_eq!(
        utterance.closed_segments.len(),
        1,
        "log={}",
        log.path.display()
    );
    let segment = &utterance.closed_segments[0];
    assert_eq!(segment.speech_start_sample, 5);
    // The 3 ms before the onset at sample 5 are samples 2-4; sample 1 was the
    // discarded false start's post-roll.
    assert_eq!(
        segment.audio_start_sample,
        2,
        "the utterance must start one pre-roll before its onset, log={}",
        log.path.display()
    );
    assert_eq!(
        segment.evidence.pre_roll_samples,
        3,
        "log={}",
        log.path.display()
    );
    assert_eq!(
        segment.samples,
        input[2..].to_vec(),
        "the utterance's leading audio must be the input before its onset, log={}",
        log.path.display()
    );
}

/// `record_selected_vad_segment_until_stopped` records from the selected
/// input device. A selection that names no device of the host is a
/// `VoiceError::Recording` (the "no longer available" contract that
/// `FakeAudioCaptureBackend` pins for an unplugged device), never a recorded
/// segment. The stop flag is raised from the start, so even a device that
/// matched would yield `Ok(None)`, not audio.
// Kills: recorder.rs:102 record_selected_vad_segment_until_stopped -> Ok(Some(vec![]))
#[test]
#[serial_test::serial]
fn vad_segment_recording_from_an_unknown_device_is_a_recording_error() {
    let mut log = TestLog::new("vad_segment_recording_from_an_unknown_device_is_a_recording_error");
    let selection = AudioDeviceSelection::Id(UNKNOWN_DEVICE_ID.to_string());

    let outcome = AudioRecorder::new()
        .record_selected_vad_segment_until_stopped(&selection, VadOptions::default(), || true)
        .map(|segment| segment.map(|wav| wav.len()));
    log.record(format!("outcome={outcome:?}"));

    match outcome {
        // "input device selection is no longer available", or "failed to
        // enumerate input devices" on a host that cannot list its devices.
        Err(VoiceError::Recording(message)) => assert!(
            message.contains("input device"),
            "unexpected recording error {message:?}, log={}",
            log.path.display()
        ),
        other => panic!(
            "an unknown capture device must be a Recording error, got {other:?}, log={}",
            log.path.display()
        ),
    }
}

/// A capture of zero length records nothing, but the recorder's
/// `AudioCaptureBackend::capture_wav` still returns WAV data: an empty 16 kHz
/// mono 16-bit file. CPAL's ALSA host always offers its virtual `default` PCM
/// as the default input device, and selecting it opens nothing, so on Linux
/// the default selection succeeds without a sound card. Another platform may
/// have no default input device at all, which is a Recording error.
// Kills: recorder.rs:121 record_cpal_device_until_stopped -> Ok(vec![0])
#[test]
#[serial_test::serial]
fn zero_length_capture_from_the_default_device_is_an_empty_16khz_mono_wav() {
    let mut log =
        TestLog::new("zero_length_capture_from_the_default_device_is_an_empty_16khz_mono_wav");

    let result = AudioRecorder::new().capture_wav(&AudioDeviceSelection::Default, Duration::ZERO);

    match result {
        Ok(input) => {
            log.record(format!(
                "format={:?} bytes={}",
                input.format,
                input.data.len()
            ));
            assert_eq!(input.format, AudioFormat::Wav, "log={}", log.path.display());
            assert_eq!(
                wav_spec(&input.data, &log),
                RECORDER_WAV_SPEC,
                "log={}",
                log.path.display()
            );
            let (samples, _) =
                AudioRecorder::decode_wav(&input.data).expect("decode zero-length capture");
            assert!(
                samples.is_empty(),
                "a zero-length capture must hold no samples, got {}, log={}",
                samples.len(),
                log.path.display()
            );
        }
        Err(VoiceError::Recording(message)) if !cfg!(target_os = "linux") => {
            log.record(format!("no default input device on this host: {message}"));
        }
        Err(err) => panic!(
            "zero-length capture from the default device failed: {err}, log={}",
            log.path.display()
        ),
    }
}

/// With no capture device that can be opened, every recording entry point
/// fails with a `VoiceError::Recording` rather than returning a recording:
/// the desktop hold-to-talk shows a failed capture, with the error, only for
/// an error, and reads an empty or silent recording as a cancelled capture.
// Kills: recorder.rs:102 record_selected_vad_segment_until_stopped -> Ok(Some(vec![]))
// Kills: recorder.rs:121 record_cpal_device_until_stopped -> Ok(vec![0])
// Kills: recorder.rs:139 record_raw_until_stopped -> Ok((vec![0.0], 1))
// Kills: recorder.rs:158 record_raw_from_device_until_stopped -> Ok((vec![], 1))
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn recording_without_a_capture_device_is_a_recording_error_at_every_entry_point() {
    let mut log = TestLog::new(
        "recording_without_a_capture_device_is_a_recording_error_at_every_entry_point",
    );
    let _alsa = alsa_fixture::AlsaConfig::without_devices();
    let recorder = AudioRecorder::new();

    // Nothing below may reach a real microphone: check first that the
    // configuration hides every device of the host.
    let devices = recorder.list_input_devices().expect("enumerate input devices");
    log.record(format!("devices={devices:?}"));
    assert!(
        devices.is_empty(),
        "the empty ALSA configuration must hide every input device, got {devices:?}, log={}",
        log.path.display()
    );

    let window = Duration::from_millis(50);
    let default = AudioDeviceSelection::Default;
    let outcomes: Vec<(&str, ah_voice::Result<usize>)> = vec![
        (
            "record_until_stopped",
            recorder.record_until_stopped(window, || true).map(|wav| wav.len()),
        ),
        (
            "record_duration",
            recorder.record_duration(0.05).map(|wav| wav.len()),
        ),
        (
            "record_selected_until_stopped",
            recorder
                .record_selected_until_stopped(&default, window, || true)
                .map(|wav| wav.len()),
        ),
        (
            "capture_wav",
            recorder.capture_wav(&default, window).map(|input| input.data.len()),
        ),
        (
            "record_selected_vad_segment_until_stopped",
            recorder
                .record_selected_vad_segment_until_stopped(&default, VadOptions::default(), || true)
                .map(|segment| segment.map_or(0, |wav| wav.len())),
        ),
    ];

    let mut unexpected = Vec::new();
    for (entry_point, outcome) in &outcomes {
        log.record(format!("{entry_point}: {outcome:?}"));
        if !matches!(outcome, Err(VoiceError::Recording(_))) {
            unexpected.push(format!("{entry_point} returned {outcome:?}"));
        }
    }
    assert!(
        unexpected.is_empty(),
        "with no capture device every entry point must fail with a Recording error: \
         {unexpected:?}, log={}",
        log.path.display()
    );
}

/// The recorder returns 16 kHz mono audio. A stereo input device is
/// downmixed by averaging each frame's channels, so the level and the sign of
/// the frame survive: left -0.5 and right -0.25 record as -0.375, neither
/// channel alone, nor their sum, nor a clipped value.
// Kills: recorder.rs:484 delete - in append_downmixed_samples
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial]
fn stereo_capture_is_downmixed_to_mono_by_averaging_the_channels() {
    let mut log = TestLog::new("stereo_capture_is_downmixed_to_mono_by_averaging_the_channels");
    // One second of the frame at 44.1 kHz, the rate CPAL picks for the
    // virtual device, outlasts the 250 ms recording below.
    let _alsa = alsa_fixture::AlsaConfig::with_virtual_stereo_microphone(
        [alsa_fixture::LEFT_SAMPLE, alsa_fixture::RIGHT_SAMPLE],
        44_100,
    );
    let recorder = AudioRecorder::new();

    // Record only once the virtual microphone is the default device; otherwise
    // the configuration did not take and the recording could reach a real one.
    let devices = recorder.list_input_devices().expect("enumerate input devices");
    log.record(format!("devices={devices:?}"));
    assert!(
        matches!(
            devices.as_slice(),
            [device] if device.name == alsa_fixture::VIRTUAL_MICROPHONE && device.is_default
        ),
        "the virtual stereo microphone must be the only, default, input device, \
         got {devices:?}, log={}",
        log.path.display()
    );

    let wav = recorder
        .record_until_stopped(Duration::from_millis(250), || false)
        .expect("record from the virtual stereo microphone");
    assert_eq!(
        wav_spec(&wav, &log),
        RECORDER_WAV_SPEC,
        "log={}",
        log.path.display()
    );
    let (samples, _) = AudioRecorder::decode_wav(&wav).expect("decode recording");
    log.record(format!(
        "samples={} first={:?} last={:?}",
        samples.len(),
        samples.first(),
        samples.last()
    ));

    // 250 ms at 16 kHz is 4,000 samples: the recording never outlasts
    // max_duration.
    assert!(
        !samples.is_empty() && samples.len() <= 4_000,
        "expected between 1 and 4000 samples, got {}, log={}",
        samples.len(),
        log.path.display()
    );
    let left = f32::from(alsa_fixture::LEFT_SAMPLE) / 32_768.0;
    let right = f32::from(alsa_fixture::RIGHT_SAMPLE) / 32_768.0;
    let average = (left + right) / 2.0;
    // The 16-bit WAV quantizes each sample by less than 1/32767.
    let outlier = samples.iter().enumerate().find(|(_, sample)| (**sample - average).abs() > 1e-4);
    assert!(
        outlier.is_none(),
        "every sample must be the channel average {average} of left {left} and right {right}; \
         first outlier (index, sample) {outlier:?}, log={}",
        log.path.display()
    );
}

/// The libasound configurations the device tests run under.
#[cfg(target_os = "linux")]
mod alsa_fixture {
    use std::ffi::OsString;
    use std::path::Path;
    use tempfile::TempDir;

    /// libasound reads its configuration from the files this variable names,
    /// instead of `alsa.conf` (which pulls in `/etc/asound.conf` and
    /// `~/.asoundrc`), and re-reads it when the named files change:
    /// <https://www.alsa-project.org/alsa-doc/alsa-lib/conf.html>.
    const ALSA_CONFIG_PATH: &str = "ALSA_CONFIG_PATH";

    /// The virtual microphone's description; device enumeration reports it as
    /// the device name.
    pub const VIRTUAL_MICROPHONE: &str = "ah-voice test virtual stereo microphone";
    /// The virtual microphone's left channel: -0.5 of full scale.
    pub const LEFT_SAMPLE: i16 = -16_384;
    /// The virtual microphone's right channel: -0.25 of full scale.
    pub const RIGHT_SAMPLE: i16 = -8_192;

    /// A test-written libasound configuration, selected through
    /// `ALSA_CONFIG_PATH` until dropped. Dropping restores the variable before
    /// the files go away.
    pub struct AlsaConfig {
        previous: Option<OsString>,
        _dir: TempDir,
    }

    impl AlsaConfig {
        /// A configuration that defines no PCM: CPAL's `default` input device
        /// still exists, but opening it fails, as on a host without a sound
        /// card.
        pub fn without_devices() -> Self {
            let dir = tempfile::tempdir().expect("create ALSA configuration directory");
            let config = "# No PCM is defined: opening any capture device fails.\n";
            Self::install(dir, config)
        }

        /// A configuration whose `default` PCM is a virtual stereo
        /// microphone that captures `frames` copies of `frame` (left, right)
        /// without any hardware:
        ///
        /// - `null` captures forever: its poll descriptor is always ready;
        /// - `file` replaces each captured frame with the next frame of its
        ///   `infile`, a raw S16_LE stereo stream;
        /// - `linear` fixes that stream's format at S16_LE and offers CPAL
        ///   only integer formats, which it converts exactly, so the samples
        ///   arrive unchanged whichever format CPAL picks;
        /// - `hint` lists the PCM in device enumeration under
        ///   [`VIRTUAL_MICROPHONE`].
        ///
        /// Plugins: <https://www.alsa-project.org/alsa-doc/alsa-lib/pcm_plugins.html>.
        pub fn with_virtual_stereo_microphone(frame: [i16; 2], frames: usize) -> Self {
            let dir = tempfile::tempdir().expect("create ALSA configuration directory");
            let raw_path = dir.path().join("virtual-microphone.raw");
            let mut raw = Vec::with_capacity(frames * 4);
            for _ in 0..frames {
                for sample in frame {
                    raw.extend_from_slice(&sample.to_le_bytes());
                }
            }
            std::fs::write(&raw_path, raw).expect("write virtual microphone samples");
            let config = format!(
                r#"pcm.!default {{
    type linear
    slave {{
        pcm {{
            type file
            slave.pcm {{ type null }}
            file "/dev/null"
            infile {infile}
            format "raw"
        }}
        format S16_LE
    }}
    hint {{
        show on
        description "{VIRTUAL_MICROPHONE}"
    }}
}}
"#,
                infile = alsa_string(&raw_path)
            );
            Self::install(dir, &config)
        }

        fn install(dir: TempDir, config: &str) -> Self {
            let config_path = dir.path().join("asound.conf");
            std::fs::write(&config_path, config).expect("write ALSA configuration");
            let previous = std::env::var_os(ALSA_CONFIG_PATH);
            std::env::set_var(ALSA_CONFIG_PATH, &config_path);
            Self {
                previous,
                _dir: dir,
            }
        }
    }

    impl Drop for AlsaConfig {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(previous) => std::env::set_var(ALSA_CONFIG_PATH, previous),
                None => std::env::remove_var(ALSA_CONFIG_PATH),
            }
        }
    }

    /// A path as an ALSA configuration string: double-quoted, with `\` and
    /// `"` escaped.
    fn alsa_string(path: &Path) -> String {
        let path = path.to_str().expect("UTF-8 temporary directory path");
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    }
}
