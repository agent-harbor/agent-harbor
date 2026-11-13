// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Real Piper-TTS -> local-Whisper loop. Gated only on the `local-whisper`
// feature: the test needs a real `piper` binary plus the provisioned Whisper
// and Piper voice models. Both Linux (Nix dev-shell `piper-tts`) and Windows
// (DIY env's pinned piper_windows_amd64 runtime) provide these, so there is
// no longer a `target_os = "linux"` restriction.
#![cfg(feature = "local-whisper")]

use ah_process_output::ReliableOutput;
use ah_voice::backend::{AsrBackend, AudioInput, TtsBackend, TtsOptions};
use ah_voice::model_manager::WhisperModel;
use ah_voice::whisper_local::{
    WHISPER_LOCAL_BACKEND_ID, WhisperLocalOptions, WhisperLocalProvider,
};
use ah_voice::{PIPER_TTS_ID, PiperTtsBackend, word_error_rate};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-real-models");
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
fn provisioned_real_loop_model_cache_is_complete() {
    let mut log = TestLog::new("provisioned_real_loop_model_cache_is_complete");
    let cache_root = voice_model_cache_root();
    let script = repo_root().join("scripts/provision-voice-local-models.py");
    let output = Command::new("python3")
        .arg(script)
        .arg("--root")
        .arg(&cache_root)
        .arg("--profile")
        .arg("real-loop")
        .arg("--check")
        .reliable_output()
        .expect("run voice model provisioner check");
    log.record(format!("status={}", output.status));
    log.record(String::from_utf8_lossy(&output.stdout));
    log.record(String::from_utf8_lossy(&output.stderr));

    assert!(
        output.status.success(),
        "real local voice models are not provisioned; run `just voice-models --profile real-loop`, log={}",
        log.path.display()
    );
    assert!(
        command_available("piper"),
        "`piper` must be available in PATH; re-enter the Nix dev shell after nix/devshell.nix changes, log={}",
        log.path.display()
    );
}

#[tokio::test]
async fn local_piper_tts_audio_is_recognized_by_local_whisper() {
    let mut log = TestLog::new("local_piper_tts_audio_is_recognized_by_local_whisper");
    let cache_root = voice_model_cache_root();
    let piper_model = required_file(
        cache_root.join("piper/voices/en_US-lessac-medium.onnx"),
        &log,
    );
    let _piper_config = required_file(
        cache_root.join("piper/voices/en_US-lessac-medium.onnx.json"),
        &log,
    );
    let whisper_model = required_file(cache_root.join("whisper/ggml-tiny.bin"), &log);

    let tts = PiperTtsBackend::from_paths(
        None,
        Some(piper_model),
        Some("en_US-lessac-medium".to_string()),
    );
    let phrase = "Harbor please open the dashboard";
    let audio = tts
        .synthesize(phrase, TtsOptions::default())
        .await
        .expect("Piper synthesizes real voice audio");
    assert_eq!(audio.backend_id, PIPER_TTS_ID, "log={}", log.path.display());

    let provider = WhisperLocalProvider::from_options(WhisperLocalOptions {
        model: WhisperModel::Tiny,
        cache_dir: Some(cache_root.join("whisper")),
        language: Some("en".to_string()),
        prompt: Some("Harbor please open the dashboard".to_string()),
        context_hints: vec!["Harbor".to_string(), "dashboard".to_string()],
    })
    .expect("initialize provisioned local Whisper model");
    let transcript = provider
        .transcribe(
            AudioInput::wav(audio.data),
            ah_voice::backend::AsrOptions {
                language: Some("en".to_string()),
                prompt: Some("Harbor please open the dashboard".to_string()),
            },
        )
        .await
        .expect("Whisper transcribes Piper-generated voice audio");
    let wer = word_error_rate(phrase, &transcript.text);

    log.record(format!(
        "piper_model={} whisper_model={} transcript={} wer={}",
        cache_root.join("piper/voices/en_US-lessac-medium.onnx").display(),
        whisper_model.display(),
        transcript.text,
        wer.rate
    ));

    assert_eq!(transcript.backend_id, WHISPER_LOCAL_BACKEND_ID);
    assert!(
        wer.rate <= 0.35,
        "Piper-to-Whisper transcript drift is too high: expected={phrase:?} actual={:?} wer={}; log={}",
        transcript.text,
        wer.rate,
        log.path.display()
    );
    assert!(
        transcript.text.to_lowercase().contains("dashboard"),
        "domain word should survive local TTS-to-ASR loop, log={}",
        log.path.display()
    );
}

fn required_file(path: PathBuf, log: &TestLog) -> PathBuf {
    assert!(
        path.is_file(),
        "required local voice model file is missing: {}; run `just voice-models --profile real-loop`, log={}",
        path.display(),
        log.path.display()
    );
    path
}

fn command_available(command: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let path = dir.join(command);
            path.is_file() && is_executable(&path)
        })
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn voice_model_cache_root() -> PathBuf {
    repo_root().join("resources/voice-models")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
