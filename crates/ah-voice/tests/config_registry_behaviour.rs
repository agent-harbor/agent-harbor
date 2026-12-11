// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration and registry behaviour of the default-feature `ah-voice` build: the JSON a
//! server backend's configured limits compare as, which TTS ids `VoiceConfig::from_toml_str`
//! accepts as the pipeline default, the ASR ids `VoiceBackendRegistry::from_config` refuses to
//! build, the error an unavailable Sherpa ONNX ASR backend refuses work with, the speaker id a
//! Kokoro voice name selects, and the id a Whisper model displays as. These tests were added to
//! kill surviving cargo-mutants mutants in the `config`, `registry`, `sherpa_onnx_offline`,
//! `sherpa_onnx_streaming`, `sherpa_onnx_tts` and `model_manager` modules.

use ah_voice::backend::{AsrOptions, BackendAvailability};
use ah_voice::config::{VoiceBackendDefinition, VoiceConfigError, is_supported_tts_backend_id};
use ah_voice::fixtures::{FIXTURE_ASR_ID, FIXTURE_TTS_ID};
use ah_voice::model_manager::WhisperModel;
use ah_voice::{
    AsrBackend, AsrStreamOptions, AudioInput, AudioRecorder, KITTEN_TTS_ID, KOKORO_TTS_ID,
    NVIDIA_NEMOTRON_STREAMING_ASR_ID, NVIDIA_PARAKEET_TDT_ASR_ID, PIPER_TTS_ID,
    SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID, SHERPA_ONNX_TTS_ID, SYSTEM_TTS_ID,
    SherpaOnnxOfflineTransducerAsrBackend, SherpaOnnxStreamingAsrBackend, SherpaOnnxTtsOptions,
    StreamingAsrBackend, VoiceBackendRegistry, VoiceConfig, VoiceError,
};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-config-registry");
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

/// The English Kokoro voices of the speaker map sherpa-onnx publishes for its Kokoro
/// multi-lang model (`kokoro-multi-lang-v1_0`, "Speaker to ID", on
/// https://k2-fsa.github.io/sherpa/onnx/tts/pretrained_models/kokoro.html), in speaker-id
/// order: `af_alloy -> 0` through `bm_lewis -> 27`.
const KOKORO_ENGLISH_VOICES: [&str; 28] = [
    "af_alloy",
    "af_aoede",
    "af_bella",
    "af_heart",
    "af_jessica",
    "af_kore",
    "af_nicole",
    "af_nova",
    "af_river",
    "af_sarah",
    "af_sky",
    "am_adam",
    "am_echo",
    "am_eric",
    "am_fenrir",
    "am_liam",
    "am_michael",
    "am_onyx",
    "am_puck",
    "am_santa",
    "bf_alice",
    "bf_emma",
    "bf_isabella",
    "bf_lily",
    "bm_daniel",
    "bm_fable",
    "bm_george",
    "bm_lewis",
];

/// Parses a config whose pipeline uses the fixture ASR and the TTS backend `id`, declared in
/// `[[voice.backends.tts]]` with `kind`.
fn parse_with_default_tts(id: &str, kind: &str) -> Result<VoiceConfig, VoiceConfigError> {
    VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "{FIXTURE_ASR_ID}"
default_tts = "{id}"

[[voice.backends.asr]]
id = "{FIXTURE_ASR_ID}"
kind = "fixture"

[[voice.backends.tts]]
id = "{id}"
kind = "{kind}"
"#
    ))
}

/// A config whose pipeline uses the fixture ASR and which declares one more ASR backend,
/// `entry`. Parsing validates only the pipeline's default ASR, so the extra entry reaches the
/// registry as written.
fn config_with_extra_asr(entry: &str) -> VoiceConfig {
    VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "{FIXTURE_ASR_ID}"

[[voice.backends.asr]]
id = "{FIXTURE_ASR_ID}"
kind = "fixture"

[[voice.backends.asr]]
{entry}
"#
    ))
    .expect("a config whose default ASR is the fixture parses")
}

fn path_string(path: &Path) -> String {
    path.to_str().expect("the temp model path is UTF-8").to_string()
}

/// A tenth of a second of silence as WAV: the input an ASR backend would be given.
fn silent_wav() -> AudioInput {
    AudioInput::wav(AudioRecorder::encode_wav(&[0.0; 1_600], 16_000).expect("encode silent WAV"))
}

/// The reason an unavailable backend reports. These tests need a backend that cannot run, so
/// one that reports itself available fails the test.
fn unavailable_reason(availability: BackendAvailability, log: &TestLog) -> String {
    match availability {
        BackendAvailability::Unavailable { reason } => reason,
        BackendAvailability::Available => panic!(
            "a Sherpa ONNX backend without model files must be unavailable, log={}",
            log.path.display()
        ),
    }
}

/// Asserts that `err` is the model error of a backend that cannot run, carrying the reason
/// its `availability()` reports. In this default build, which has no `sherpa-onnx-runtime`
/// feature, that reason names the feature to rebuild with.
fn assert_refusal_carries_reason(what: &str, err: &VoiceError, reason: &str, log: &TestLog) {
    let VoiceError::Model(message) = err else {
        panic!(
            "{what}: an unavailable backend refuses with a model error, got {err:?}, log={}",
            log.path.display()
        );
    };
    assert!(
        message.contains(reason),
        "{what}: the refusal {message:?} must carry the availability reason {reason:?}, log={}",
        log.path.display()
    );
    if cfg!(not(feature = "sherpa-onnx-runtime")) {
        assert!(
            message.contains("sherpa-onnx-runtime"),
            "{what}: without the runtime the refusal {message:?} must name the feature to \
             rebuild with, log={}",
            log.path.display()
        );
    }
}

/// A server backend's `limits` take the value types an inference-node manifest's `limits`
/// carries, and `LimitValue::to_json` is "the value as JSON, to compare with a manifest's"
/// (Inference-Node.md IN-AREQ5): each configured limit converts to the JSON value the same
/// limit has in a manifest, keeping its JSON type (boolean, integer, string, list of strings),
/// so configuration that agrees with discovery compares equal to it.
// Kills: src/config.rs:216 LimitValue::to_json -> Default::default()
#[test]
fn server_limits_convert_to_the_manifest_json_they_compare_with() {
    let mut log = TestLog::new("server_limits_convert_to_the_manifest_json_they_compare_with");
    let config = config_with_extra_asr(
        r#"id = "gpu-stt"
kind = "openai-audio-http"
url = "http://inference-node.example:8771"
limits = { slots = 4, word_timestamps = true, precision = "int8", languages = ["en", "bg"] }"#,
    );
    let server = config
        .backends
        .asr
        .iter()
        .find(|backend| backend.id == "gpu-stt")
        .expect("the server ASR entry is kept in the config");
    let manifest_limits = serde_json::json!({
        "slots": 4,
        "word_timestamps": true,
        "precision": "int8",
        "languages": ["en", "bg"],
    });

    let configured: serde_json::Map<String, serde_json::Value> = server
        .limits
        .iter()
        .map(|(key, value)| (key.clone(), value.to_json()))
        .collect();
    let configured = serde_json::Value::Object(configured);
    log.record(format!(
        "parsed={:?} as_json={configured} manifest={manifest_limits}",
        server.limits
    ));

    assert_eq!(
        configured,
        manifest_limits,
        "configured limits must compare equal to the same limits in a manifest, log={}",
        log.path.display()
    );
}

/// `is_supported_tts_backend_id` answers "whether a TTS backend id is available in the
/// default build": the fixture, system, Piper and Sherpa ONNX (generic, Kokoro, Kitten) ids
/// are; the spec's cloud TTS providers, a self-hosted server's user-chosen id and an ASR id
/// are not.
// Kills: src/config.rs:354 is_supported_tts_backend_id -> true
#[test]
fn only_the_tts_ids_this_build_provides_are_supported() {
    let mut log = TestLog::new("only_the_tts_ids_this_build_provides_are_supported");

    for id in [
        FIXTURE_TTS_ID,
        SYSTEM_TTS_ID,
        PIPER_TTS_ID,
        SHERPA_ONNX_TTS_ID,
        KOKORO_TTS_ID,
        KITTEN_TTS_ID,
    ] {
        let supported = is_supported_tts_backend_id(id);
        log.record(format!("{id:?} supported={supported}"));
        assert!(
            supported,
            "{id} is a TTS backend of this build, log={}",
            log.path.display()
        );
    }

    for id in ["elevenlabs", "openai", "gpu-tts", FIXTURE_ASR_ID, ""] {
        let supported = is_supported_tts_backend_id(id);
        log.record(format!("{id:?} supported={supported}"));
        assert!(
            !supported,
            "{id:?} is not a TTS backend of this build, log={}",
            log.path.display()
        );
    }
}

/// `VoiceConfig::from_toml_str` validates `voice.pipeline.default_tts`: a declared TTS backend
/// whose id this build does not provide is `UnsupportedBackendId`, so an unimplemented
/// provider fails when the config is loaded. A self-hosted server backend has a user-chosen
/// id and only its `openai-audio-http` kind makes it supported (Voice-Backend-System.md
/// § Self-Hosted Server Backends): the spec's `gpu-tts` is accepted with that kind and
/// rejected with any other.
// Kills: src/config.rs:354 is_supported_tts_backend_id -> true
#[test]
fn config_rejects_a_default_tts_backend_the_build_does_not_provide() {
    let mut log = TestLog::new("config_rejects_a_default_tts_backend_the_build_does_not_provide");

    for (id, kind) in [("elevenlabs", "local"), ("gpu-tts", "local")] {
        let parsed = parse_with_default_tts(id, kind);
        log.record(format!("default_tts={id} kind={kind}: {parsed:?}"));
        let err = parsed.expect_err("an unsupported default TTS id is rejected");
        assert_eq!(
            err,
            VoiceConfigError::UnsupportedBackendId {
                role: "tts",
                backend_id: id.to_string(),
            },
            "log={}",
            log.path.display()
        );
    }

    for (id, kind) in [
        (PIPER_TTS_ID, "local"),
        ("gpu-tts", ah_voice::OPENAI_AUDIO_HTTP_KIND),
    ] {
        let parsed = parse_with_default_tts(id, kind);
        log.record(format!("default_tts={id} kind={kind}: {parsed:?}"));
        let config = parsed.expect("a supported default TTS backend parses");
        assert_eq!(
            config.pipeline.default_tts.as_deref(),
            Some(id),
            "log={}",
            log.path.display()
        );
    }
}

/// `VoiceBackendRegistry::from_config` builds the backend each configured ASR id names and
/// refuses an id this build does not implement with `UnsupportedBackendId` naming it; only the
/// pipeline's default ASR is validated at parse time, so the registry is where a further entry
/// is checked. The ASR entries of Voice-Backend-System.md's own examples (`whisper-cpp`,
/// `nemotron-streaming`) and its `qwen3-asr` candidate are not ids of this build and must not
/// be built as a Sherpa ONNX offline transducer: for `nemotron-streaming`, a streaming model,
/// that would report a non-streaming backend. The two offline transducer ids do build as one.
// Kills: src/registry.rs:81 match guard is_sherpa_onnx_offline_transducer_asr_id(id) -> true
#[test]
fn registry_refuses_asr_ids_this_build_does_not_implement() {
    let mut log = TestLog::new("registry_refuses_asr_ids_this_build_does_not_implement");

    for (id, entry) in [
        (
            "nemotron-streaming",
            "id = \"nemotron-streaming\"\nkind = \"local\"\nruntime = \"sherpa-onnx\"",
        ),
        (
            "whisper-cpp",
            "id = \"whisper-cpp\"\nkind = \"local\"\nmodel = \"large-v3-turbo-q5\"",
        ),
        ("qwen3-asr", "id = \"qwen3-asr\"\nkind = \"local\""),
    ] {
        let config = config_with_extra_asr(entry);
        let err = match VoiceBackendRegistry::from_config(&config) {
            Ok(registry) => {
                let built = registry.asr(id).map(|backend| {
                    format!(
                        "capabilities={:?} availability={:?}",
                        backend.capabilities(),
                        backend.availability()
                    )
                });
                log.record(format!("{id}: registry built {built:?}"));
                panic!(
                    "{id} is not an ASR id of this build and must be refused, but the registry \
                     built {built:?}, log={}",
                    log.path.display()
                );
            }
            Err(err) => err,
        };
        log.record(format!("{id}: {err:?}"));
        assert_eq!(
            err,
            VoiceConfigError::UnsupportedBackendId {
                role: "asr",
                backend_id: id.to_string(),
            },
            "log={}",
            log.path.display()
        );
    }

    let config = config_with_extra_asr(&format!(
        r#"id = "{SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID}"
kind = "sherpa-onnx-offline-transducer"

[[voice.backends.asr]]
id = "{NVIDIA_PARAKEET_TDT_ASR_ID}"
kind = "sherpa-onnx-offline-transducer"
model_type = "nemo_transducer""#
    ));
    let registry = match VoiceBackendRegistry::from_config(&config) {
        Ok(registry) => registry,
        Err(err) => panic!(
            "the offline transducer ids are ASR ids of this build, got {err:?}, log={}",
            log.path.display()
        ),
    };
    for id in [
        SHERPA_ONNX_OFFLINE_TRANSDUCER_ASR_ID,
        NVIDIA_PARAKEET_TDT_ASR_ID,
    ] {
        let backend = registry.asr(id).unwrap_or_else(|| {
            panic!(
                "{id} must be registered under its id, log={}",
                log.path.display()
            )
        });
        let capabilities = backend.capabilities();
        log.record(format!("{id}: {capabilities:?}"));
        assert_eq!(backend.id(), id, "log={}", log.path.display());
        assert!(
            !capabilities.streaming && capabilities.requires_model,
            "{id} is a model-backed offline backend, log={}",
            log.path.display()
        );
    }
}

/// A model-backed backend reports structured unavailable metadata when it cannot run, and the
/// Sherpa ONNX ASR backends were to "provide clear unavailable errors when model/runtime files
/// are absent" (Voice-Local-Backends milestone L6): `transcribe` on the offline transducer
/// fails with a model error that carries the reason `availability()` reports, as the pipeline's
/// availability gate and the other model-backed backends do. This default build has no
/// `sherpa-onnx-runtime` feature, so the backend is unavailable with or without its model files
/// and the reason names the feature to rebuild with; a build with the runtime would report the
/// missing encoder model here instead.
// Kills: src/sherpa_onnx_offline.rs:275 ensure_available -> Ok(())
#[tokio::test]
async fn unavailable_sherpa_offline_asr_refuses_to_transcribe_with_its_reason() {
    let mut log =
        TestLog::new("unavailable_sherpa_offline_asr_refuses_to_transcribe_with_its_reason");
    let models = tempfile::tempdir().expect("create an empty Sherpa model cache");
    let backend =
        SherpaOnnxOfflineTransducerAsrBackend::from_backend_definition(&VoiceBackendDefinition {
            id: NVIDIA_PARAKEET_TDT_ASR_ID.to_string(),
            kind: Some("sherpa-onnx-offline-transducer".to_string()),
            model: Some(path_string(
                &models.path().join("sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8"),
            )),
            model_type: Some("nemo_transducer".to_string()),
            ..VoiceBackendDefinition::default()
        });
    let reason = unavailable_reason(backend.availability(), &log);

    let err = backend
        .transcribe(silent_wav(), AsrOptions::default())
        .await
        .expect_err("an unavailable backend must not transcribe");
    log.record(format!("reason={reason:?} transcribe={err:?}"));

    assert_refusal_carries_reason("transcribe", &err, &reason, &log);
}

/// The streaming Sherpa ONNX backend, the one milestone L6 asks for "clear unavailable errors
/// when model/runtime files are absent", refuses to start a stream on the same terms: a model
/// error carrying the reason `availability()` reports. `transcribe`, which runs one stream,
/// refuses with it too.
// Kills: src/sherpa_onnx_streaming.rs:404 ensure_available -> Ok(())
#[tokio::test]
async fn unavailable_sherpa_streaming_asr_refuses_to_stream_with_its_reason() {
    let mut log =
        TestLog::new("unavailable_sherpa_streaming_asr_refuses_to_stream_with_its_reason");
    let models = tempfile::tempdir().expect("create an empty Sherpa model cache");
    let backend = SherpaOnnxStreamingAsrBackend::from_backend_definition(&VoiceBackendDefinition {
        id: NVIDIA_NEMOTRON_STREAMING_ASR_ID.to_string(),
        kind: Some("sherpa-onnx-streaming".to_string()),
        model: Some(path_string(&models.path().join(
            "sherpa-onnx-nemotron-speech-streaming-en-0.6b-80ms-int8-2026-04-25",
        ))),
        ..VoiceBackendDefinition::default()
    });
    let reason = unavailable_reason(backend.availability(), &log);

    let stream_err = match backend.start_stream(AsrStreamOptions::default()).await {
        Ok(_) => panic!(
            "an unavailable backend must not start a stream, log={}",
            log.path.display()
        ),
        Err(err) => err,
    };
    log.record(format!("reason={reason:?} start_stream={stream_err:?}"));
    assert_refusal_carries_reason("start_stream", &stream_err, &reason, &log);

    let transcribe_err = backend
        .transcribe(silent_wav(), AsrOptions::default())
        .await
        .expect_err("an unavailable backend must not transcribe");
    log.record(format!("transcribe={transcribe_err:?}"));
    assert_refusal_carries_reason("transcribe", &transcribe_err, &reason, &log);
}

/// A Kokoro backend configured with a voice name and no `speaker_id` speaks with that voice:
/// Sherpa ONNX selects a Kokoro voice by its integer speaker id, and each English voice name
/// of the upstream speaker map selects its id there (`am_liam` is 15). A name the backend did
/// not translate would fall back to speaker 0, `af_alloy`, a different voice from the one
/// configured.
///
/// The table pinned here is the `kokoro-multi-lang-v1_0` map that the backend's voice table
/// implements. `configs/voice/local-models.toml` provisions `kokoro-int8-multi-lang-v1_1`,
/// whose upstream speaker map differs; if the backend moves to that map, this table moves
/// with it.
// Kills: src/sherpa_onnx_tts.rs:337 delete match arm "am_liam" in voice_name_to_sid
#[test]
fn kokoro_voice_names_select_their_upstream_speaker_ids() {
    let mut log = TestLog::new("kokoro_voice_names_select_their_upstream_speaker_ids");

    for (expected_sid, voice) in (0_i32..).zip(KOKORO_ENGLISH_VOICES) {
        let options = SherpaOnnxTtsOptions::from_backend_definition(&VoiceBackendDefinition {
            id: KOKORO_TTS_ID.to_string(),
            kind: Some("sherpa-onnx-tts".to_string()),
            model_family: Some("kokoro".to_string()),
            voice: Some(voice.to_string()),
            language: Some("en".to_string()),
            ..VoiceBackendDefinition::default()
        });
        log.record(format!(
            "{voice}: voice={:?} speaker_id={}",
            options.voice, options.speaker_id
        ));
        assert_eq!(
            options.voice.as_deref(),
            Some(voice),
            "log={}",
            log.path.display()
        );
        assert_eq!(
            options.speaker_id,
            expected_sid,
            "Kokoro voice {voice} is speaker {expected_sid}, log={}",
            log.path.display()
        );
    }
}

/// `WhisperModel::id` is the "stable model id used by config and CLI options", and a model
/// displays as that id (`tiny`, `base`, `small`), so what a model displays as parses back to
/// the same model, as a config `model` value or a CLI option does.
// Kills: src/model_manager.rs:67 <impl Display for WhisperModel>::fmt -> Ok(Default::default())
#[test]
fn whisper_models_display_as_their_stable_ids() {
    let mut log = TestLog::new("whisper_models_display_as_their_stable_ids");

    for (model, id) in [
        (WhisperModel::Tiny, "tiny"),
        (WhisperModel::Base, "base"),
        (WhisperModel::Small, "small"),
    ] {
        let displayed = model.to_string();
        log.record(format!(
            "{model:?}: displayed={displayed:?} id={:?}",
            model.id()
        ));
        assert_eq!(displayed, id, "log={}", log.path.display());
        assert_eq!(displayed, model.id(), "log={}", log.path.display());
        let parsed: WhisperModel =
            displayed.parse().expect("a displayed Whisper model id parses back");
        assert_eq!(parsed, model, "log={}", log.path.display());
    }
}
