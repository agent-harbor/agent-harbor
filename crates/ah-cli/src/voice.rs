// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah voice` — Voice pipeline debugging commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_voice::model_manager;
use ah_voice::recorder::AudioRecorder;
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct VoiceArgs {
    #[command(subcommand)]
    pub command: VoiceCommands,
}

#[derive(Subcommand)]
pub enum VoiceCommands {
    /// Record audio from microphone and save to file
    Record {
        /// Output file path
        #[arg(long, default_value = "recording.wav")]
        output: PathBuf,

        /// Recording duration in seconds
        #[arg(long, default_value = "5")]
        duration: f32,
    },
    /// Transcribe an audio file
    Transcribe {
        /// ASR backend id
        #[arg(long, default_value = "whisper-local")]
        backend: String,

        /// Audio file path (WAV format)
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,

        /// Audio file path (WAV format), kept for compatibility
        #[arg(value_name = "FILE")]
        positional_file: Option<PathBuf>,

        /// Whisper model id (tiny, base, small)
        #[arg(long, default_value = "tiny")]
        model: String,

        /// Whisper model cache directory
        #[arg(long, value_name = "DIR")]
        cache_dir: Option<PathBuf>,

        /// ASR language code, or auto
        #[arg(long)]
        language: Option<String>,

        /// Prompt/context hint passed to ASR
        #[arg(long)]
        prompt: Option<String>,
    },
    /// Test domain error correction on text input
    Correct {
        /// Text to correct
        text: Vec<String>,
    },
    /// Rebuild the domain dictionary from the Semantic Index
    RebuildDictionary,
    /// List available TTS voices
    Voices,
}

pub async fn run(args: &VoiceArgs, repo_root: &std::path::Path) -> anyhow::Result<()> {
    match &args.command {
        VoiceCommands::Record { output, duration } => run_record(output, *duration).await,
        VoiceCommands::Transcribe {
            backend,
            file,
            positional_file,
            model,
            cache_dir,
            language,
            prompt,
        } => {
            let file = resolve_transcribe_file(file.as_deref(), positional_file.as_deref())?;
            run_transcribe(
                backend,
                file,
                model,
                cache_dir.clone(),
                language.clone(),
                prompt.clone(),
            )
            .await
        }
        VoiceCommands::Correct { text } => run_correct(&text.join(" "), repo_root).await,
        VoiceCommands::RebuildDictionary => run_rebuild_dictionary(repo_root).await,
        VoiceCommands::Voices => {
            println!("TTS voices not yet available.");
            println!("Voice output support is planned for a future release.");
            Ok(())
        }
    }
}

async fn run_record(output: &std::path::Path, duration: f32) -> anyhow::Result<()> {
    println!("Recording {duration}s of audio...");
    let recorder = AudioRecorder::new();
    let wav_data = recorder.record_duration(duration)?;
    std::fs::write(output, &wav_data)?;
    println!("Saved to: {}", output.display());
    println!("Size: {} bytes", wav_data.len());
    Ok(())
}

#[allow(clippy::needless_return)] // return needed for cfg branches
fn resolve_transcribe_file<'a>(
    file: Option<&'a Path>,
    positional_file: Option<&'a Path>,
) -> anyhow::Result<&'a Path> {
    match (file, positional_file) {
        (Some(_), Some(_)) => anyhow::bail!(
            "Use either `ah voice transcribe --file <FILE>` or `ah voice transcribe <FILE>`, not both"
        ),
        (Some(file), None) | (None, Some(file)) => Ok(file),
        (None, None) => anyhow::bail!("Missing audio file. Use `--file <FILE>`"),
    }
}

#[allow(clippy::needless_return)] // return needed for cfg branches
async fn run_transcribe(
    backend: &str,
    file: &std::path::Path,
    model: &str,
    cache_dir: Option<PathBuf>,
    language: Option<String>,
    prompt: Option<String>,
) -> anyhow::Result<()> {
    if !file.exists() {
        anyhow::bail!("File not found: {}", file.display());
    }

    let wav_data = std::fs::read(file)?;

    if backend != ah_voice::whisper_local::WHISPER_LOCAL_BACKEND_ID {
        anyhow::bail!("Unsupported ASR backend '{backend}'");
    }

    let options = ah_voice::whisper_local::WhisperLocalOptions {
        model: model.parse::<model_manager::WhisperModel>()?,
        cache_dir,
        language: language.or_else(|| Some("en".to_string())),
        prompt,
        context_hints: Vec::new(),
    };
    let provider = ah_voice::whisper_local::WhisperLocalProvider::from_options(options)?;
    let transcript = ah_voice::AsrBackend::transcribe(
        &provider,
        ah_voice::AudioInput::wav(wav_data),
        ah_voice::backend::AsrOptions::default(),
    )
    .await?;
    println!("{}", transcript.text);
    Ok(())
}

async fn run_correct(text: &str, repo_root: &std::path::Path) -> anyhow::Result<()> {
    use ah_semantic_index::{SemanticIndex, SqliteSemanticIndex};
    use ah_voice::correction::DomainErrorCorrector;

    // Try to load vocabulary from the semantic index
    let db_path = repo_root.join(".ah/semantic-index.db");
    let vocab = if db_path.exists() {
        let index = SqliteSemanticIndex::open(&db_path).await?;
        index.vocabulary().await.unwrap_or_default()
    } else {
        eprintln!(
            "Warning: No semantic index found. Run 'ah search reindex' first for vocabulary."
        );
        vec![]
    };

    let corrector = DomainErrorCorrector::new(vocab);
    let corrected = corrector.correct(text);

    if corrected == text {
        println!("{text}");
        println!("(no corrections applied)");
    } else {
        println!("Original:  {text}");
        println!("Corrected: {corrected}");
    }

    Ok(())
}

async fn run_rebuild_dictionary(repo_root: &std::path::Path) -> anyhow::Result<()> {
    use ah_semantic_index::{SemanticIndex, SqliteSemanticIndex};

    let db_path = repo_root.join(".ah/semantic-index.db");
    if !db_path.exists() {
        anyhow::bail!("No semantic index found. Run 'ah search reindex' first.");
    }

    let index = SqliteSemanticIndex::open(&db_path).await?;
    let vocab = index.vocabulary().await?;
    println!("Domain vocabulary: {} terms", vocab.len());

    // Show top 20 terms
    for term in vocab.iter().take(20) {
        println!("  {term}");
    }
    if vocab.len() > 20 {
        println!("  ... and {} more", vocab.len() - 20);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;
    use std::fs::{File, create_dir_all};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-cli-voice");
            create_dir_all(&dir).expect("create voice CLI test log directory");
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos();
            let path = dir.join(format!(
                "{test_name}-{}-{timestamp}.log",
                std::process::id()
            ));
            let mut file = File::create(&path).expect("create voice CLI test log");
            writeln!(file, "test={test_name}").expect("write voice CLI test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write voice CLI test log");
        }
    }

    #[test]
    fn parses_voice_transcribe_backend_and_file_flags() {
        let log = TestLog::new("parses_voice_transcribe_backend_and_file_flags");
        let cli = Cli::try_parse_from([
            "ah",
            "voice",
            "transcribe",
            "--backend",
            "whisper-local",
            "--file",
            "prompt.wav",
            "--model",
            "base",
            "--language",
            "auto",
            "--prompt",
            "Agent Harbor context",
        ])
        .expect("parse ah voice transcribe flags");

        let Commands::Voice(args) = cli.command else {
            panic!("expected voice command, log={}", log.path.display());
        };
        let VoiceCommands::Transcribe {
            backend,
            file,
            positional_file,
            model,
            language,
            prompt,
            ..
        } = args.command
        else {
            panic!("expected transcribe subcommand, log={}", log.path.display());
        };

        assert_eq!(backend, "whisper-local");
        assert_eq!(file.as_deref(), Some(Path::new("prompt.wav")));
        assert!(positional_file.is_none());
        assert_eq!(model, "base");
        assert_eq!(language.as_deref(), Some("auto"));
        assert_eq!(prompt.as_deref(), Some("Agent Harbor context"));
    }

    #[test]
    fn rejects_duplicate_transcribe_file_sources() {
        let log = TestLog::new("rejects_duplicate_transcribe_file_sources");
        let err = resolve_transcribe_file(Some(Path::new("flag.wav")), Some(Path::new("pos.wav")))
            .expect_err("duplicate file sources should be rejected");
        assert!(
            err.to_string().contains("not both"),
            "unexpected error {err}, log={}",
            log.path.display()
        );
    }

    #[tokio::test]
    async fn voice_transcribe_whisper_local_file_reports_missing_model_deterministically() {
        let mut log = TestLog::new(
            "voice_transcribe_whisper_local_file_reports_missing_model_deterministically",
        );
        let temp_dir = tempfile::tempdir().expect("create voice CLI temp dir");
        let audio_path = temp_dir.path().join("prompt.wav");
        let wav_data = ah_voice::AudioRecorder::encode_wav(&[0.0; 1_600], 16_000)
            .expect("encode deterministic CLI WAV");
        std::fs::write(&audio_path, wav_data).expect("write deterministic CLI WAV");
        let cache_dir = temp_dir.path().join("whisper-cache");

        let err = run_transcribe(
            ah_voice::whisper_local::WHISPER_LOCAL_BACKEND_ID,
            &audio_path,
            "tiny",
            Some(cache_dir.clone()),
            Some("en".to_string()),
            Some("Agent Harbor prompt".to_string()),
        )
        .await
        .expect_err("missing configured Whisper model should fail deterministically");
        let message = err.to_string();
        log.record(format!("error={message} cache_dir={}", cache_dir.display()));

        assert!(message.contains("Whisper model 'tiny' not found"));
        assert!(message.contains("ggml-tiny.bin"));
        assert!(message.contains(&cache_dir.display().to_string()));
    }
}
