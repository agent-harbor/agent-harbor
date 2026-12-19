// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Kokoro voice the shipped config selects is a speaker of the shipped
//! model.
//!
//! A Kokoro model picks its voice by speaker ID, and each release numbers its
//! speakers differently (`ah_voice::kokoro_speakers`). The shipped
//! `configs/voice/local-models.toml` once named the v1.1 model with the v1.0
//! voice `af_heart` and its v1.0 ID 3, which in v1.1 is the Chinese voice
//! `zf_001`; nothing failed, the profile just spoke with the wrong voice.
//! These tests read the shipped config and hold every Kokoro backend in it to
//! the speaker table of its model's release, so a model bump without a table
//! for the new release fails here instead of shipping.

use ah_voice::config::VoiceBackendDefinition;
use ah_voice::kokoro_speakers::{KOKORO_V1_0, KOKORO_V1_1};
use ah_voice::sherpa_onnx_tts::is_sherpa_onnx_tts_id;
use ah_voice::{KOKORO_RELEASES, KokoroRelease, SherpaOnnxTtsOptions, VoiceConfig};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The checked-in runtime config whose Kokoro profile ships.
const SHIPPED_CONFIG: &str = "configs/voice/local-models.toml";
/// The script that fetches the shipped models.
const PROVISIONING_SCRIPT: &str = "scripts/provision-voice-local-models.py";
/// The script's default cache root; its `extract_dir`s are relative to it.
const PROVISIONED_ROOT: &str = "resources/voice-models";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-kokoro-speaker-map");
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

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The TTS backends of `config` that the registry builds as Sherpa ONNX TTS
/// (it selects them by id) and that resolve to the Kokoro family.
fn kokoro_backends(config: &VoiceConfig) -> Vec<&VoiceBackendDefinition> {
    config
        .backends
        .tts
        .iter()
        .filter(|definition| is_sherpa_onnx_tts_id(&definition.id))
        .filter(|definition| {
            SherpaOnnxTtsOptions::from_backend_definition(definition).family == "kokoro"
        })
        .collect()
}

fn known_model_dirs() -> Vec<&'static str> {
    KOKORO_RELEASES
        .iter()
        .flat_map(|release| release.model_dirs.iter().copied())
        .collect()
}

fn english_speakers(release: &KokoroRelease) -> Vec<&'static str> {
    release
        .speakers()
        .filter(|name| name.starts_with("af_") || name.starts_with("bf_"))
        .collect()
}

#[test]
fn shipped_kokoro_default_voice_exists_in_model_speaker_map() {
    let mut log = TestLog::new("shipped_kokoro_default_voice_exists_in_model_speaker_map");
    let root = repo_root();
    let config_text =
        std::fs::read_to_string(root.join(SHIPPED_CONFIG)).expect("read the shipped voice config");
    let config = VoiceConfig::from_toml_str(&config_text).expect("the shipped voice config parses");
    let provisioning = std::fs::read_to_string(root.join(PROVISIONING_SCRIPT))
        .expect("read the voice model provisioning script");

    let backends = kokoro_backends(&config);
    log.record(format!(
        "kokoro backends: {:?}",
        backends.iter().map(|definition| &definition.id).collect::<Vec<_>>()
    ));
    assert!(
        !backends.is_empty(),
        "{SHIPPED_CONFIG} declares no Kokoro TTS backend; this test guards its voice, log={}",
        log.path.display()
    );

    let mut failures = Vec::new();
    for definition in backends {
        let id = &definition.id;
        let Some(model) = definition.model.as_deref() else {
            failures.push(format!("backend {id}: no `model` is configured"));
            continue;
        };
        log.record(format!(
            "backend={id} model={model} voice={:?} speaker_id={:?}",
            definition.voice, definition.speaker_id
        ));

        // The model must be one the provisioning script ships, under the
        // directory name it extracts to.
        let shipped_dir = Path::new(model)
            .strip_prefix(PROVISIONED_ROOT)
            .ok()
            .and_then(Path::to_str)
            .filter(|relative| provisioning.contains(&format!("\"{relative}\"")));
        if shipped_dir.is_none() {
            failures.push(format!(
                "backend {id}: model {model} is not an extract_dir of {PROVISIONING_SCRIPT} \
                 under {PROVISIONED_ROOT}"
            ));
        }

        // The model must belong to a release whose speaker table is known:
        // a model bump needs the new release's table first.
        let Some(release) = KokoroRelease::for_model_path(Path::new(model)) else {
            failures.push(format!(
                "backend {id}: no Kokoro speaker table claims model {model}; add the release's \
                 `speaker_names` model metadata to ah_voice::kokoro_speakers (known: {:?})",
                known_model_dirs()
            ));
            continue;
        };

        // The voice the backend speaks with, as the backend resolves it.
        let options = SherpaOnnxTtsOptions::from_backend_definition(definition);
        let voice = options.voice.clone().unwrap_or_default();
        let expected_speaker_id = release.speaker_id(&voice);
        log.record(format!(
            "release={} resolved voice={voice} speaker_id={} table speaker_id={expected_speaker_id:?} \
             table name of resolved id={:?}",
            release.version,
            options.speaker_id,
            release.speaker_name(options.speaker_id)
        ));
        let Some(expected_speaker_id) = expected_speaker_id else {
            failures.push(format!(
                "backend {id}: voice {voice} is not a speaker of Kokoro {} ({model}); its English \
                 voices are {:?}",
                release.version,
                english_speakers(release)
            ));
            continue;
        };
        if let Some(configured) =
            definition.speaker_id.filter(|configured| *configured != expected_speaker_id)
        {
            failures.push(format!(
                "backend {id}: speaker_id = {configured} is {:?} in Kokoro {}, not voice {voice} \
                 (speaker {expected_speaker_id})",
                release.speaker_name(configured),
                release.version
            ));
        }
        if options.speaker_id != expected_speaker_id {
            failures.push(format!(
                "backend {id}: resolves to speaker {} ({:?}), not voice {voice} (speaker \
                 {expected_speaker_id}) of Kokoro {}",
                options.speaker_id,
                release.speaker_name(options.speaker_id),
                release.version
            ));
        }
    }

    log.record(format!("failures={failures:#?}"));
    assert!(
        failures.is_empty(),
        "{SHIPPED_CONFIG} Kokoro voices do not match the shipped model's speaker table:\n{}\nlog={}",
        failures.join("\n"),
        log.path.display()
    );
}

/// A Kokoro backend definition for `model` with an optional voice name and
/// no explicit speaker ID, as `[[voice.backends.tts]]` would declare it.
fn kokoro_definition(model: &str, voice: Option<&str>) -> VoiceBackendDefinition {
    VoiceBackendDefinition {
        id: "kokoro".to_string(),
        kind: Some("sherpa-onnx-tts".to_string()),
        model_family: Some("kokoro".to_string()),
        model: Some(model.to_string()),
        voice: voice.map(ToString::to_string),
        language: Some("en".to_string()),
        ..VoiceBackendDefinition::default()
    }
}

#[test]
fn kokoro_voice_names_resolve_through_the_model_release_table() {
    let mut log = TestLog::new("kokoro_voice_names_resolve_through_the_model_release_table");
    // (model as configured, voice, speaker ID in that release's table)
    let cases = [
        ("/models/kokoro-int8-multi-lang-v1_1", "af_maple", 0),
        ("/models/kokoro-int8-multi-lang-v1_1", "af_sol", 1),
        ("/models/kokoro-int8-multi-lang-v1_1", "bf_vale", 2),
        ("/models/kokoro-multi-lang-v1_1/model.onnx", "zm_100", 102),
        // v1.0 keeps its own numbering (the voice-mode PoC drives it).
        (
            "/models/kokoro-int8-multi-lang-v1_0/model.int8.onnx",
            "af_heart",
            3,
        ),
        ("/models/kokoro-multi-lang-v1_0", "bf_emma", 21),
        // A numeric voice is a speaker ID in any release.
        ("/models/kokoro-int8-multi-lang-v1_1", "7", 7),
    ];
    let mut failures = Vec::new();
    for (model, voice, expected) in cases {
        let options =
            SherpaOnnxTtsOptions::from_backend_definition(&kokoro_definition(model, Some(voice)));
        log.record(format!(
            "model={model} voice={voice} speaker_id={} expected={expected}",
            options.speaker_id
        ));
        if options.speaker_id != expected {
            failures.push(format!(
                "{model} voice {voice}: speaker {} instead of {expected}",
                options.speaker_id
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "voice names resolve against the wrong Kokoro speaker table:\n{}\nlog={}",
        failures.join("\n"),
        log.path.display()
    );
}

#[test]
fn kokoro_default_voice_follows_the_model_release() {
    let mut log = TestLog::new("kokoro_default_voice_follows_the_model_release");
    let mut failures = Vec::new();
    for (model, release) in [
        ("/models/kokoro-int8-multi-lang-v1_1", &KOKORO_V1_1),
        (
            "/models/kokoro-int8-multi-lang-v1_0/model.int8.onnx",
            &KOKORO_V1_0,
        ),
    ] {
        let options =
            SherpaOnnxTtsOptions::from_backend_definition(&kokoro_definition(model, None));
        let expected_voice = release.default_voice;
        let expected_speaker_id = release
            .speaker_id(expected_voice)
            .expect("a release's default voice is one of its speakers");
        log.record(format!(
            "model={model} voice={:?} speaker_id={} expected={expected_voice}/{expected_speaker_id}",
            options.voice, options.speaker_id
        ));
        if options.voice.as_deref() != Some(expected_voice)
            || options.speaker_id != expected_speaker_id
        {
            failures.push(format!(
                "{model}: default voice {:?} speaker {} instead of {expected_voice} speaker \
                 {expected_speaker_id} (Kokoro {})",
                options.voice, options.speaker_id, release.version
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "the Kokoro default voice does not follow the model's release:\n{}\nlog={}",
        failures.join("\n"),
        log.path.display()
    );
}
