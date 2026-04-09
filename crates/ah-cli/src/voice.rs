// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah voice` — Voice pipeline debugging commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_voice::model_manager;
use ah_voice::recorder::AudioRecorder;
use clap::{Args, Subcommand};
use std::path::PathBuf;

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
        /// Audio file path (WAV format)
        file: PathBuf,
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
        VoiceCommands::Transcribe { file } => run_transcribe(file).await,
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
async fn run_transcribe(file: &std::path::Path) -> anyhow::Result<()> {
    if !file.exists() {
        anyhow::bail!("File not found: {}", file.display());
    }

    let wav_data = std::fs::read(file)?;

    // Get the whisper model
    let model_path = model_manager::ensure_model(model_manager::WhisperModel::Tiny)?;

    #[cfg(feature = "local-whisper")]
    {
        use ah_voice::transcription::TranscriptionProvider;
        let provider = ah_voice::whisper_local::WhisperLocalProvider::new(&model_path)?;
        let text = provider.transcribe(&wav_data)?;
        println!("{text}");
        return Ok(());
    }

    #[cfg(not(feature = "local-whisper"))]
    {
        let _ = model_path;
        let _ = wav_data;
        anyhow::bail!(
            "Transcription requires the 'local-whisper' feature.\n\
             Build with: cargo build --features ah-voice/local-whisper"
        );
    }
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
