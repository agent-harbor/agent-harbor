// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah voice` — Voice pipeline debugging commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_voice::model_manager;
use ah_voice::recorder::AudioRecorder;
use clap::{Args, Subcommand};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    /// Synthesize text into a WAV artifact
    Synthesize {
        /// TTS backend id
        #[arg(long, default_value = "fixture-tts")]
        backend: String,

        /// Text file to synthesize instead of positional text
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,

        /// Output WAV path. Defaults to .ah/voice-artifacts/synth-*.wav
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,

        /// Artifact directory used when --output is not supplied
        #[arg(long, value_name = "DIR")]
        artifact_dir: Option<PathBuf>,

        /// Voice id/name for backends that support voice selection
        #[arg(long)]
        voice: Option<String>,

        /// Output sample rate hint for fixture TTS
        #[arg(long)]
        sample_rate_hz: Option<u32>,

        /// Runtime command path for system-tts or piper
        #[arg(long, value_name = "PATH")]
        runtime: Option<PathBuf>,

        /// Piper model path when --backend piper is used
        #[arg(long, value_name = "FILE")]
        model_path: Option<PathBuf>,

        /// Skip speech-oriented content adaptation
        #[arg(long)]
        no_adapt: bool,

        /// Text to synthesize
        text: Vec<String>,
    },
    /// Synthesize text into WAV audio and play it locally
    Say {
        /// TTS backend id
        #[arg(long, default_value = "fixture-tts")]
        backend: String,

        /// Text file to synthesize instead of positional text
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,

        /// Output WAV path. Defaults to .ah/voice-artifacts/synth-*.wav
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,

        /// Artifact directory used when --output is not supplied
        #[arg(long, value_name = "DIR")]
        artifact_dir: Option<PathBuf>,

        /// Voice id/name for backends that support voice selection
        #[arg(long)]
        voice: Option<String>,

        /// Output sample rate hint for fixture TTS
        #[arg(long)]
        sample_rate_hz: Option<u32>,

        /// Runtime command path for system-tts or piper
        #[arg(long, value_name = "PATH")]
        runtime: Option<PathBuf>,

        /// Piper model path when --backend piper is used
        #[arg(long, value_name = "FILE")]
        model_path: Option<PathBuf>,

        /// Skip speech-oriented content adaptation
        #[arg(long)]
        no_adapt: bool,

        /// Do not play audio after synthesis
        #[arg(long)]
        no_play: bool,

        /// Explicit playback command. The generated WAV path is appended.
        #[arg(long, value_name = "COMMAND")]
        player_command: Option<String>,

        /// Text to synthesize
        text: Vec<String>,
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
    /// Run VAD diagnostics on a WAV file
    Vad {
        /// Audio file path (WAV format)
        #[arg(long, value_name = "FILE")]
        file: PathBuf,

        /// Threshold VAD backend id
        #[arg(long, default_value = "threshold-vad")]
        backend: String,

        /// Absolute amplitude threshold
        #[arg(long, default_value = "0.02")]
        threshold: f32,

        /// End-of-utterance silence timeout in milliseconds
        #[arg(long, default_value = "250")]
        silence_ms: u64,

        /// Audio retained before speech onset in milliseconds
        #[arg(long, default_value = "0")]
        pre_roll_ms: u64,

        /// Audio retained after speech end in milliseconds
        #[arg(long, default_value = "0")]
        post_roll_ms: u64,

        /// Maximum speech segment duration in milliseconds
        #[arg(long, default_value = "60000")]
        max_segment_ms: u64,
    },
    /// Test domain error correction on text input
    Correct {
        /// Text to correct
        text: Vec<String>,
    },
    /// Rebuild the domain dictionary from the Semantic Index
    RebuildDictionary,
    /// List configured TTS voices
    Voices {
        /// Voice config TOML path. Defaults to fixture voice config.
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
    },
    /// Generate one TTS WAV sample per configured backend
    Samples {
        /// Voice config TOML path. Defaults to configs/voice/local-models.toml.
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,

        /// Directory for generated WAV files and the JSON report.
        #[arg(long, value_name = "DIR")]
        output_dir: Option<PathBuf>,

        /// JSON report output path. Defaults to <output-dir>/voice-samples.json.
        #[arg(long = "json-report", value_name = "FILE")]
        json_report: Option<PathBuf>,

        /// Text to synthesize for each backend.
        #[arg(
            long,
            default_value = "Agent Harbor local voice sample for comparing text to speech engines."
        )]
        text: String,

        /// Skip speech-oriented content adaptation
        #[arg(long)]
        no_adapt: bool,
    },
    /// Run repeatable local backend benchmark suites
    Bench {
        /// Voice config TOML path. Defaults to fixture voice config.
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,

        /// Artifact directory used when --json/--markdown are not supplied
        #[arg(long, value_name = "DIR")]
        output_dir: Option<PathBuf>,

        /// JSON report output path
        #[arg(long = "json-report", value_name = "FILE")]
        json_report: Option<PathBuf>,

        /// Markdown report output path
        #[arg(long, value_name = "FILE")]
        markdown: Option<PathBuf>,

        /// Measurement mode: auto, system, or deterministic
        #[arg(long, default_value = "auto")]
        measurement_mode: BenchMeasurementModeArg,
    },
    /// Measure local voice backend resident-resource budget phases
    Budget {
        /// Voice config TOML path. Defaults to fixture voice config.
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,

        /// Artifact directory used when --json/--markdown are not supplied
        #[arg(long, value_name = "DIR")]
        output_dir: Option<PathBuf>,

        /// JSON report output path
        #[arg(long = "json-report", value_name = "FILE")]
        json_report: Option<PathBuf>,

        /// Markdown report output path
        #[arg(long, value_name = "FILE")]
        markdown: Option<PathBuf>,

        /// Measurement mode: auto, system, or deterministic
        #[arg(long, default_value = "auto")]
        measurement_mode: BenchMeasurementModeArg,
    },
    /// Act as a voice endpoint: pair with a hub, or check the pairing
    /// (Voice-Apps.md § Pairing and signed requests)
    Endpoint {
        #[command(subcommand)]
        command: crate::voice_endpoint::EndpointCommands,
    },
}

pub async fn run(args: &VoiceArgs, repo_root: &std::path::Path) -> anyhow::Result<()> {
    match &args.command {
        VoiceCommands::Endpoint { command } => crate::voice_endpoint::run(command).await,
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
        VoiceCommands::Synthesize {
            backend,
            file,
            output,
            artifact_dir,
            voice,
            sample_rate_hz,
            runtime,
            model_path,
            no_adapt,
            text,
        } => {
            let report = run_synthesize(SynthesizeRequest {
                backend,
                file: file.as_deref(),
                output: output.as_deref(),
                artifact_dir: artifact_dir.as_deref(),
                voice: voice.clone(),
                sample_rate_hz: *sample_rate_hz,
                runtime: runtime.clone(),
                model_path: model_path.clone(),
                adapt_content: !no_adapt,
                text,
                repo_root,
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        VoiceCommands::Say {
            backend,
            file,
            output,
            artifact_dir,
            voice,
            sample_rate_hz,
            runtime,
            model_path,
            no_adapt,
            no_play,
            player_command,
            text,
        } => {
            let report = run_say(SayRequest {
                backend,
                file: file.as_deref(),
                output: output.as_deref(),
                artifact_dir: artifact_dir.as_deref(),
                voice: voice.clone(),
                sample_rate_hz: *sample_rate_hz,
                runtime: runtime.clone(),
                model_path: model_path.clone(),
                adapt_content: !no_adapt,
                play: !no_play,
                player_command: player_command.as_deref(),
                text,
                repo_root,
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        VoiceCommands::Vad {
            file,
            backend,
            threshold,
            silence_ms,
            pre_roll_ms,
            post_roll_ms,
            max_segment_ms,
        } => {
            let report = run_vad(VadRequest {
                backend,
                file,
                threshold: *threshold,
                silence_ms: *silence_ms,
                pre_roll_ms: *pre_roll_ms,
                post_roll_ms: *post_roll_ms,
                max_segment_ms: *max_segment_ms,
            })?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        VoiceCommands::Correct { text } => run_correct(&text.join(" "), repo_root).await,
        VoiceCommands::RebuildDictionary => run_rebuild_dictionary(repo_root).await,
        VoiceCommands::Voices { config } => {
            let voices = configured_tts_voices(config.as_deref())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&VoicesReport { voices })?
            );
            Ok(())
        }
        VoiceCommands::Samples {
            config,
            output_dir,
            json_report,
            text,
            no_adapt,
        } => {
            let report = run_samples(SamplesRequest {
                config: config.as_deref(),
                output_dir: output_dir.as_deref(),
                json: json_report.as_deref(),
                text,
                adapt_content: !no_adapt,
                repo_root,
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        VoiceCommands::Bench {
            config,
            output_dir,
            json_report,
            markdown,
            measurement_mode,
        } => {
            let report = run_bench(BenchRequest {
                config: config.as_deref(),
                output_dir: output_dir.as_deref(),
                json: json_report.as_deref(),
                markdown: markdown.as_deref(),
                measurement_mode: (*measurement_mode).into(),
                repo_root,
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        VoiceCommands::Budget {
            config,
            output_dir,
            json_report,
            markdown,
            measurement_mode,
        } => {
            let report = run_budget(BudgetRequest {
                config: config.as_deref(),
                output_dir: output_dir.as_deref(),
                json: json_report.as_deref(),
                markdown: markdown.as_deref(),
                measurement_mode: (*measurement_mode).into(),
                repo_root,
            })
            .await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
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

struct SynthesizeRequest<'a> {
    backend: &'a str,
    file: Option<&'a Path>,
    output: Option<&'a Path>,
    artifact_dir: Option<&'a Path>,
    voice: Option<String>,
    sample_rate_hz: Option<u32>,
    runtime: Option<PathBuf>,
    model_path: Option<PathBuf>,
    adapt_content: bool,
    text: &'a [String],
    repo_root: &'a Path,
}

struct SayRequest<'a> {
    backend: &'a str,
    file: Option<&'a Path>,
    output: Option<&'a Path>,
    artifact_dir: Option<&'a Path>,
    voice: Option<String>,
    sample_rate_hz: Option<u32>,
    runtime: Option<PathBuf>,
    model_path: Option<PathBuf>,
    adapt_content: bool,
    play: bool,
    player_command: Option<&'a str>,
    text: &'a [String],
    repo_root: &'a Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SynthesizeReport {
    backend_id: String,
    output_path: PathBuf,
    bytes: usize,
    sample_rate_hz: u32,
    channels: u16,
    duration_ms: u64,
    voice: Option<String>,
    adapted: bool,
    adaptation_rules: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SayReport {
    synthesis: SynthesizeReport,
    playback: Option<PlaybackReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct PlaybackReport {
    command: Vec<String>,
    exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct VoicesReport {
    voices: Vec<ah_voice::TtsVoiceInfo>,
}

struct SamplesRequest<'a> {
    config: Option<&'a Path>,
    output_dir: Option<&'a Path>,
    json: Option<&'a Path>,
    text: &'a str,
    adapt_content: bool,
    repo_root: &'a Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SamplesReport {
    config_path: PathBuf,
    output_dir: PathBuf,
    json_path: PathBuf,
    generated: usize,
    skipped: usize,
    samples: Vec<SampleReportEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum SampleReportEntry {
    Generated {
        backend_id: String,
        voice: Option<String>,
        output_path: PathBuf,
        bytes: usize,
        sample_rate_hz: u32,
        duration_ms: u64,
    },
    Skipped {
        backend_id: String,
        voice: Option<String>,
        availability: ah_voice::BackendAvailability,
    },
    Failed {
        backend_id: String,
        voice: Option<String>,
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BenchMeasurementModeArg {
    Auto,
    System,
    Deterministic,
}

impl From<BenchMeasurementModeArg> for ah_voice::BenchmarkMeasurementMode {
    fn from(value: BenchMeasurementModeArg) -> Self {
        match value {
            BenchMeasurementModeArg::Auto => Self::Auto,
            BenchMeasurementModeArg::System => Self::System,
            BenchMeasurementModeArg::Deterministic => Self::Deterministic,
        }
    }
}

struct BenchRequest<'a> {
    config: Option<&'a Path>,
    output_dir: Option<&'a Path>,
    json: Option<&'a Path>,
    markdown: Option<&'a Path>,
    measurement_mode: ah_voice::BenchmarkMeasurementMode,
    repo_root: &'a Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BenchCliReport {
    json_path: PathBuf,
    markdown_path: PathBuf,
    runs: usize,
    measurement_mode: ah_voice::BenchmarkMeasurementMode,
}

struct BudgetRequest<'a> {
    config: Option<&'a Path>,
    output_dir: Option<&'a Path>,
    json: Option<&'a Path>,
    markdown: Option<&'a Path>,
    measurement_mode: ah_voice::BenchmarkMeasurementMode,
    repo_root: &'a Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BudgetCliReport {
    json_path: PathBuf,
    markdown_path: PathBuf,
    phases: usize,
    degraded: bool,
    measurement_mode: ah_voice::BenchmarkMeasurementMode,
}

struct VadRequest<'a> {
    backend: &'a str,
    file: &'a Path,
    threshold: f32,
    silence_ms: u64,
    pre_roll_ms: u64,
    post_roll_ms: u64,
    max_segment_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct VadReport {
    backend_id: String,
    sample_rate_hz: u32,
    audio_samples: usize,
    segments: Vec<VadReportSegment>,
    discarded_segments: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct VadReportSegment {
    speech_start_sample: usize,
    speech_end_sample: usize,
    audio_start_sample: usize,
    audio_end_sample: usize,
    peak_amplitude: f32,
    reason: ah_voice::VadSegmentEndReason,
}

fn run_vad(request: VadRequest<'_>) -> anyhow::Result<VadReport> {
    if request.backend != ah_voice::THRESHOLD_VAD_ID {
        anyhow::bail!("Unsupported VAD backend '{}'", request.backend);
    }
    let wav = std::fs::read(request.file)?;
    let (samples, sample_rate_hz) = ah_voice::AudioRecorder::decode_wav(&wav)?;
    let backend = ah_voice::ThresholdVadBackend::default();
    let mut stream = ah_voice::VadBackend::start_stream(
        &backend,
        sample_rate_hz,
        ah_voice::VadOptions {
            threshold: request.threshold,
            min_speech_ms: 0,
            pre_roll_ms: request.pre_roll_ms,
            post_roll_ms: request.post_roll_ms,
            silence_timeout_ms: request.silence_ms,
            max_segment_ms: request.max_segment_ms,
        },
    )?;
    let output = stream.push_chunk(ah_voice::VadStreamChunk {
        samples: samples.clone(),
        sample_rate_hz,
        sequence: 0,
        end_of_input: true,
    })?;

    Ok(VadReport {
        backend_id: output.backend_id,
        sample_rate_hz,
        audio_samples: samples.len(),
        discarded_segments: output.discarded_segments.len(),
        segments: output
            .closed_segments
            .into_iter()
            .map(|segment| VadReportSegment {
                speech_start_sample: segment.speech_start_sample,
                speech_end_sample: segment.speech_end_sample,
                audio_start_sample: segment.audio_start_sample,
                audio_end_sample: segment.audio_end_sample,
                peak_amplitude: segment.peak_amplitude,
                reason: segment.reason,
            })
            .collect(),
    })
}

async fn run_bench(request: BenchRequest<'_>) -> anyhow::Result<BenchCliReport> {
    let (voice_config, benchmark_config) = if let Some(config_path) = request.config {
        let config_text = std::fs::read_to_string(config_path)?;
        (
            ah_voice::VoiceConfig::from_toml_str(&config_text)?,
            ah_voice::VoiceBenchmarkConfig::from_toml_str(&config_text)?,
        )
    } else {
        (
            ah_voice::VoiceConfig::fixture_defaults(),
            ah_voice::VoiceBenchmarkConfig::default(),
        )
    };

    let output_dir = request
        .output_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| request.repo_root.join(".ah/voice-bench"));
    let json_path = request
        .json
        .map(PathBuf::from)
        .unwrap_or_else(|| output_dir.join("voice-bench.json"));
    let markdown_path = request
        .markdown
        .map(PathBuf::from)
        .unwrap_or_else(|| output_dir.join("voice-bench.md"));

    let report = ah_voice::run_voice_benchmark(
        &voice_config,
        &benchmark_config,
        ah_voice::VoiceBenchmarkOptions {
            measurement_mode: request.measurement_mode,
        },
    )
    .await?;
    report.write_artifacts(&json_path, &markdown_path)?;

    Ok(BenchCliReport {
        json_path,
        markdown_path,
        runs: report.runs.len(),
        measurement_mode: report.measurement_mode,
    })
}

async fn run_budget(request: BudgetRequest<'_>) -> anyhow::Result<BudgetCliReport> {
    let config = if let Some(config_path) = request.config {
        let config_text = std::fs::read_to_string(config_path)?;
        ah_voice::VoiceConfig::from_toml_str(&config_text)?
    } else {
        ah_voice::VoiceConfig::fixture_defaults()
    };

    let output_dir = request
        .output_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| request.repo_root.join(".ah/voice-budget"));
    let json_path = request
        .json
        .map(PathBuf::from)
        .unwrap_or_else(|| output_dir.join("voice-budget.json"));
    let markdown_path = request
        .markdown
        .map(PathBuf::from)
        .unwrap_or_else(|| output_dir.join("voice-budget.md"));

    let report = ah_voice::run_voice_resource_budget(
        &config,
        ah_voice::VoiceResourceBudgetOptions {
            measurement_mode: request.measurement_mode,
        },
    )
    .await?;
    report.write_artifacts(&json_path, &markdown_path)?;

    Ok(BudgetCliReport {
        json_path,
        markdown_path,
        phases: report.phases.len(),
        degraded: report.health.degraded,
        measurement_mode: report.measurement_mode,
    })
}

async fn run_synthesize(request: SynthesizeRequest<'_>) -> anyhow::Result<SynthesizeReport> {
    let original_text = read_synthesis_text(request.file, request.text)?;
    let adaptation = if request.adapt_content {
        ah_voice::adapt_tts_content(&original_text)
    } else {
        ah_voice::ContentAdaptation {
            text: original_text.clone(),
            rules_applied: Vec::new(),
        }
    };
    let backend = build_tts_backend(
        request.backend,
        request.runtime,
        request.model_path,
        request.voice.clone(),
    )?;
    let availability = backend.availability();
    if !availability.is_available() {
        anyhow::bail!(
            "TTS backend '{}' unavailable: {:?}",
            request.backend,
            availability
        );
    }
    let audio = backend
        .synthesize(
            &adaptation.text,
            ah_voice::backend::TtsOptions {
                voice: request.voice.clone(),
                sample_rate_hz: request.sample_rate_hz,
            },
        )
        .await?;
    let output_path = request.output.map(PathBuf::from).unwrap_or_else(|| {
        let artifact_dir = request
            .artifact_dir
            .map(PathBuf::from)
            .unwrap_or_else(|| request.repo_root.join(".ah/voice-artifacts"));
        ah_voice::default_synthesis_artifact_path(&artifact_dir, backend.id(), &adaptation.text)
    });
    let artifact = ah_voice::persist_synthesis_artifact(
        &audio,
        &output_path,
        &original_text,
        &adaptation.text,
        request.voice.clone(),
    )?;

    Ok(SynthesizeReport {
        backend_id: artifact.backend_id,
        output_path: artifact.path,
        bytes: artifact.bytes,
        sample_rate_hz: artifact.sample_rate_hz,
        channels: artifact.channels,
        duration_ms: artifact.duration_ms,
        voice: artifact.voice,
        adapted: !adaptation.rules_applied.is_empty(),
        adaptation_rules: adaptation.rules_applied.iter().map(|rule| format!("{rule:?}")).collect(),
    })
}

async fn run_say(request: SayRequest<'_>) -> anyhow::Result<SayReport> {
    let synthesis = run_synthesize(SynthesizeRequest {
        backend: request.backend,
        file: request.file,
        output: request.output,
        artifact_dir: request.artifact_dir,
        voice: request.voice,
        sample_rate_hz: request.sample_rate_hz,
        runtime: request.runtime,
        model_path: request.model_path,
        adapt_content: request.adapt_content,
        text: request.text,
        repo_root: request.repo_root,
    })
    .await?;
    let playback = if request.play {
        Some(play_wav(&synthesis.output_path, request.player_command)?)
    } else {
        None
    };
    Ok(SayReport {
        synthesis,
        playback,
    })
}

async fn run_samples(request: SamplesRequest<'_>) -> anyhow::Result<SamplesReport> {
    let config_path = request
        .config
        .map(PathBuf::from)
        .unwrap_or_else(|| request.repo_root.join("configs/voice/local-models.toml"));
    let config_text = std::fs::read_to_string(&config_path)?;
    let config = ah_voice::VoiceConfig::from_toml_str(&config_text)?;
    let registry = ah_voice::VoiceBackendRegistry::tts_from_config(&config)?;
    let output_dir = request
        .output_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| request.repo_root.join(".ah/voice-samples"));
    let json_path = request
        .json
        .map(PathBuf::from)
        .unwrap_or_else(|| output_dir.join("voice-samples.json"));
    std::fs::create_dir_all(&output_dir)?;

    let adaptation = if request.adapt_content {
        ah_voice::adapt_tts_content(request.text)
    } else {
        ah_voice::ContentAdaptation {
            text: request.text.to_string(),
            rules_applied: Vec::new(),
        }
    };
    let mut samples = Vec::new();

    for definition in &config.backends.tts {
        let backend_id = definition.id.clone();
        let voice = definition.voice.clone();
        let Some(backend) = registry.tts(&backend_id) else {
            samples.push(SampleReportEntry::Failed {
                backend_id,
                voice,
                error: "configured TTS backend was not registered".to_string(),
            });
            continue;
        };
        let availability = backend.availability();
        if !availability.is_available() {
            samples.push(SampleReportEntry::Skipped {
                backend_id,
                voice,
                availability,
            });
            continue;
        }

        match backend
            .synthesize(
                &adaptation.text,
                ah_voice::backend::TtsOptions {
                    voice: voice.clone(),
                    sample_rate_hz: definition.sample_rate_hz,
                },
            )
            .await
        {
            Ok(audio) => {
                let output_path =
                    output_dir.join(format!("{}.wav", sanitize_filename_component(&backend_id)));
                match ah_voice::persist_synthesis_artifact(
                    &audio,
                    &output_path,
                    request.text,
                    &adaptation.text,
                    voice.clone(),
                ) {
                    Ok(artifact) => samples.push(SampleReportEntry::Generated {
                        backend_id: artifact.backend_id,
                        voice: artifact.voice,
                        output_path: artifact.path,
                        bytes: artifact.bytes,
                        sample_rate_hz: artifact.sample_rate_hz,
                        duration_ms: artifact.duration_ms,
                    }),
                    Err(error) => samples.push(SampleReportEntry::Failed {
                        backend_id,
                        voice,
                        error: error.to_string(),
                    }),
                }
            }
            Err(error) => samples.push(SampleReportEntry::Failed {
                backend_id,
                voice,
                error: error.to_string(),
            }),
        }
    }

    let generated = samples
        .iter()
        .filter(|entry| matches!(entry, SampleReportEntry::Generated { .. }))
        .count();
    let skipped = samples
        .iter()
        .filter(|entry| matches!(entry, SampleReportEntry::Skipped { .. }))
        .count();
    let report = SamplesReport {
        config_path,
        output_dir,
        json_path,
        generated,
        skipped,
        samples,
    };
    if let Some(parent) = report.json_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&report.json_path, serde_json::to_vec_pretty(&report)?)?;
    Ok(report)
}

fn play_wav(path: &Path, explicit_command: Option<&str>) -> anyhow::Result<PlaybackReport> {
    let command = explicit_command
        .map(parse_player_command)
        .transpose()?
        .or_else(detect_player_command)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No local audio player found. Install one of pw-play, paplay, aplay, ffplay, or afplay, or pass --player-command"
            )
        })?;
    if command.is_empty() {
        anyhow::bail!("--player-command must not be empty");
    }

    let mut process = Command::new(&command[0]);
    process.args(&command[1..]).arg(path);
    let command_display = display_command(&command);
    let status = process.status().map_err(|error| {
        anyhow::anyhow!("failed to run audio player '{command_display}': {error}")
    })?;
    if !status.success() {
        anyhow::bail!("audio player '{command_display}' failed with status {status}");
    }
    Ok(PlaybackReport {
        command: command
            .into_iter()
            .map(|part| part.to_string_lossy().into_owned())
            .chain(std::iter::once(path.display().to_string()))
            .collect(),
        exit_code: status.code(),
    })
}

fn display_command(command: &[std::ffi::OsString]) -> String {
    command.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join(" ")
}

fn parse_player_command(command: &str) -> anyhow::Result<Vec<std::ffi::OsString>> {
    shell_words::split(command)
        .map(|parts| parts.into_iter().map(Into::into).collect())
        .map_err(|error| anyhow::anyhow!("failed to parse --player-command: {error}"))
}

fn detect_player_command() -> Option<Vec<std::ffi::OsString>> {
    for candidate in ["pw-play", "paplay", "aplay"] {
        if let Ok(path) = which::which(candidate) {
            return Some(vec![path.into_os_string()]);
        }
    }
    if let Ok(path) = which::which("ffplay") {
        return Some(vec![
            path.into_os_string(),
            "-nodisp".into(),
            "-autoexit".into(),
            "-loglevel".into(),
            "error".into(),
        ]);
    }
    if let Ok(path) = which::which("afplay") {
        return Some(vec![path.into_os_string()]);
    }
    None
}

fn sanitize_filename_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "backend".to_string()
    } else {
        sanitized
    }
}

fn configured_tts_voices(
    config_path: Option<&Path>,
) -> anyhow::Result<Vec<ah_voice::TtsVoiceInfo>> {
    let config = if let Some(config_path) = config_path {
        let config_text = std::fs::read_to_string(config_path)?;
        ah_voice::VoiceConfig::from_toml_str(&config_text)?
    } else {
        ah_voice::VoiceConfig::fixture_defaults()
    };
    let registry = ah_voice::VoiceBackendRegistry::tts_from_config(&config)?;
    Ok(registry.tts_voices())
}

fn build_tts_backend(
    backend: &str,
    runtime: Option<PathBuf>,
    model_path: Option<PathBuf>,
    voice: Option<String>,
) -> anyhow::Result<Box<dyn ah_voice::TtsBackend>> {
    match backend {
        ah_voice::fixtures::FIXTURE_TTS_ID => Ok(Box::new(ah_voice::FixtureTtsBackend::default())),
        ah_voice::SYSTEM_TTS_ID => {
            let backend = runtime
                .map(|runtime| ah_voice::SystemTtsBackend::with_command(runtime, voice.clone()))
                .unwrap_or_default();
            Ok(Box::new(backend))
        }
        ah_voice::PIPER_TTS_ID => Ok(Box::new(ah_voice::PiperTtsBackend::from_paths(
            runtime, model_path, voice,
        ))),
        other => anyhow::bail!("Unsupported TTS backend '{other}'"),
    }
}

fn read_synthesis_text(file: Option<&Path>, text: &[String]) -> anyhow::Result<String> {
    match (file, text.is_empty()) {
        (Some(_), false) => anyhow::bail!(
            "Use either `ah voice synthesize --file <FILE>` or positional text, not both"
        ),
        (Some(file), true) => Ok(std::fs::read_to_string(file)?),
        (None, false) => Ok(text.join(" ")),
        (None, true) => anyhow::bail!("Missing text. Pass positional text or --file <FILE>"),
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
    #[serial_test::parallel(env)]
    fn parses_voice_transcribe_backend_and_file_flags() {
        let log = TestLog::new("parses_voice_transcribe_backend_and_file_flags");
        let cli = crate::on_ah_main_stack(move || {
            Cli::try_parse_from([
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
        })
        .expect("parse ah voice transcribe flags");

        let Some(Commands::Voice(args)) = cli.command else {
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
    #[serial_test::parallel(env)]
    fn parses_voice_synthesize_fixture_flags() {
        let log = TestLog::new("parses_voice_synthesize_fixture_flags");
        let cli = crate::on_ah_main_stack(move || {
            Cli::try_parse_from([
                "ah",
                "voice",
                "synthesize",
                "--backend",
                "fixture-tts",
                "--output",
                "reply.wav",
                "--voice",
                "fixture-voice",
                "Run",
                "AgentHarborFS",
                "tests",
            ])
        })
        .expect("parse ah voice synthesize flags");

        let Some(Commands::Voice(args)) = cli.command else {
            panic!("expected voice command, log={}", log.path.display());
        };
        let VoiceCommands::Synthesize {
            backend,
            output,
            voice,
            text,
            ..
        } = args.command
        else {
            panic!("expected synthesize subcommand, log={}", log.path.display());
        };

        assert_eq!(backend, "fixture-tts");
        assert_eq!(output.as_deref(), Some(Path::new("reply.wav")));
        assert_eq!(voice.as_deref(), Some("fixture-voice"));
        assert_eq!(text, ["Run", "AgentHarborFS", "tests"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_voice_say_playback_flags() {
        let log = TestLog::new("parses_voice_say_playback_flags");
        let cli = crate::on_ah_main_stack(move || {
            Cli::try_parse_from([
                "ah",
                "voice",
                "say",
                "--backend",
                "fixture-tts",
                "--output",
                "reply.wav",
                "--voice",
                "fixture-voice",
                "--sample-rate-hz",
                "22050",
                "--player-command",
                "true",
                "Hello",
                "from",
                "voice",
            ])
        })
        .expect("parse ah voice say flags");

        let Some(Commands::Voice(args)) = cli.command else {
            panic!("expected voice command, log={}", log.path.display());
        };
        let VoiceCommands::Say {
            backend,
            output,
            voice,
            sample_rate_hz,
            player_command,
            text,
            ..
        } = args.command
        else {
            panic!("expected say subcommand, log={}", log.path.display());
        };

        assert_eq!(backend, "fixture-tts");
        assert_eq!(output.as_deref(), Some(Path::new("reply.wav")));
        assert_eq!(voice.as_deref(), Some("fixture-voice"));
        assert_eq!(sample_rate_hz, Some(22_050));
        assert_eq!(player_command.as_deref(), Some("true"));
        assert_eq!(text, ["Hello", "from", "voice"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_voice_samples_flags() {
        let log = TestLog::new("parses_voice_samples_flags");
        let cli = crate::on_ah_main_stack(move || {
            Cli::try_parse_from([
                "ah",
                "voice",
                "samples",
                "--config",
                "voice.toml",
                "--output-dir",
                "samples-out",
                "--json-report",
                "samples.json",
                "--text",
                "sample text",
                "--no-adapt",
            ])
        })
        .expect("parse ah voice samples flags");

        let Some(Commands::Voice(args)) = cli.command else {
            panic!("expected voice command, log={}", log.path.display());
        };
        let VoiceCommands::Samples {
            config,
            output_dir,
            json_report,
            text,
            no_adapt,
        } = args.command
        else {
            panic!("expected samples subcommand, log={}", log.path.display());
        };

        assert_eq!(config.as_deref(), Some(Path::new("voice.toml")));
        assert_eq!(output_dir.as_deref(), Some(Path::new("samples-out")));
        assert_eq!(json_report.as_deref(), Some(Path::new("samples.json")));
        assert_eq!(text, "sample text");
        assert!(no_adapt);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn voice_vad_uses_threshold_backend_for_file_diagnostics() {
        let mut log = TestLog::new("voice_vad_uses_threshold_backend_for_file_diagnostics");
        let temp_dir = tempfile::tempdir().expect("create VAD temp dir");
        let audio_path = temp_dir.path().join("vad.wav");
        let samples = [0.0, 0.0, 0.25, 0.25, 0.0, 0.0, 0.0];
        let wav =
            ah_voice::AudioRecorder::encode_wav(&samples, 1_000).expect("encode diagnostic WAV");
        std::fs::write(&audio_path, wav).expect("write diagnostic WAV");

        let report = run_vad(VadRequest {
            backend: ah_voice::THRESHOLD_VAD_ID,
            file: &audio_path,
            threshold: 0.02,
            silence_ms: 2,
            pre_roll_ms: 1,
            post_roll_ms: 1,
            max_segment_ms: 60_000,
        })
        .expect("run VAD diagnostics");
        log.record(format!("report={report:?}"));

        assert_eq!(report.backend_id, ah_voice::THRESHOLD_VAD_ID);
        assert_eq!(report.segments.len(), 1, "log={}", log.path.display());
        assert_eq!(report.segments[0].speech_start_sample, 2);
        assert_eq!(report.segments[0].speech_end_sample, 4);
        assert_eq!(report.segments[0].audio_start_sample, 1);
        assert_eq!(report.segments[0].audio_end_sample, 5);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    #[test]
    #[serial_test::parallel(env)]
    fn voice_voices_reports_configured_voices_without_audio_hardware() {
        let mut log = TestLog::new("voice_voices_reports_configured_voices_without_audio_hardware");
        let temp_dir = tempfile::tempdir().expect("create voice config temp dir");
        let config_path = temp_dir.path().join("voice.toml");
        std::fs::write(
            &config_path,
            r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"
voice = "fixture-voice"

[[voice.backends.tts]]
id = "piper"
kind = "local"
model = "/definitely/missing/piper-model.onnx"
voice = "missing-piper-model"
"#,
        )
        .expect("write voice config");

        let voices = configured_tts_voices(Some(&config_path)).expect("collect configured voices");
        log.record(format!("voices={voices:?}"));

        let fixture = voices
            .iter()
            .find(|voice| voice.backend_id == ah_voice::fixtures::FIXTURE_TTS_ID)
            .expect("fixture voice reported");
        assert!(fixture.availability.is_available());

        let piper = voices
            .iter()
            .find(|voice| voice.backend_id == ah_voice::PIPER_TTS_ID)
            .expect("piper voice reported");
        assert!(
            !piper.availability.is_available(),
            "piper should report structured unavailable without model, log={}",
            log.path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_voice_bench_flags() {
        let log = TestLog::new("parses_voice_bench_flags");
        let cli = crate::on_ah_main_stack(move || {
            Cli::try_parse_from([
                "ah",
                "voice",
                "bench",
                "--config",
                "voice.toml",
                "--output-dir",
                "bench-out",
                "--json-report",
                "bench.json",
                "--markdown",
                "bench.md",
                "--measurement-mode",
                "deterministic",
            ])
        })
        .expect("parse ah voice bench flags");

        let Some(Commands::Voice(args)) = cli.command else {
            panic!("expected voice command, log={}", log.path.display());
        };
        let VoiceCommands::Bench {
            config,
            output_dir,
            json_report,
            markdown,
            measurement_mode,
        } = args.command
        else {
            panic!("expected bench subcommand, log={}", log.path.display());
        };

        assert_eq!(config.as_deref(), Some(Path::new("voice.toml")));
        assert_eq!(output_dir.as_deref(), Some(Path::new("bench-out")));
        assert_eq!(json_report.as_deref(), Some(Path::new("bench.json")));
        assert_eq!(markdown.as_deref(), Some(Path::new("bench.md")));
        assert_eq!(measurement_mode, BenchMeasurementModeArg::Deterministic);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_voice_budget_flags() {
        let log = TestLog::new("parses_voice_budget_flags");
        let cli = crate::on_ah_main_stack(move || {
            Cli::try_parse_from([
                "ah",
                "voice",
                "budget",
                "--config",
                "voice.toml",
                "--output-dir",
                "budget-out",
                "--json-report",
                "budget.json",
                "--markdown",
                "budget.md",
                "--measurement-mode",
                "deterministic",
            ])
        })
        .expect("parse ah voice budget flags");

        let Some(Commands::Voice(args)) = cli.command else {
            panic!("expected voice command, log={}", log.path.display());
        };
        let VoiceCommands::Budget {
            config,
            output_dir,
            json_report,
            markdown,
            measurement_mode,
        } = args.command
        else {
            panic!("expected budget subcommand, log={}", log.path.display());
        };

        assert_eq!(config.as_deref(), Some(Path::new("voice.toml")));
        assert_eq!(output_dir.as_deref(), Some(Path::new("budget-out")));
        assert_eq!(json_report.as_deref(), Some(Path::new("budget.json")));
        assert_eq!(markdown.as_deref(), Some(Path::new("budget.md")));
        assert_eq!(measurement_mode, BenchMeasurementModeArg::Deterministic);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn voice_bench_fixture_writes_json_and_markdown_reports() {
        let mut log = TestLog::new("voice_bench_fixture_writes_json_and_markdown_reports");
        let temp_dir = tempfile::tempdir().expect("create bench temp dir");
        let output_dir = temp_dir.path().join("bench");
        let report = run_bench(BenchRequest {
            config: None,
            output_dir: Some(&output_dir),
            json: None,
            markdown: None,
            measurement_mode: ah_voice::BenchmarkMeasurementMode::Deterministic,
            repo_root: temp_dir.path(),
        })
        .await
        .expect("run fixture voice benchmark");
        log.record(format!("report={report:?}"));

        assert_eq!(report.runs, 4);
        assert_eq!(report.json_path, output_dir.join("voice-bench.json"));
        assert_eq!(report.markdown_path, output_dir.join("voice-bench.md"));
        let json = std::fs::read_to_string(&report.json_path).expect("read JSON report");
        let markdown =
            std::fs::read_to_string(&report.markdown_path).expect("read Markdown report");
        assert!(json.contains("\"schema_version\": 1"));
        assert!(markdown.contains("# Voice Benchmark Report"));

        let benchmark_report: ah_voice::VoiceBenchmarkReport =
            serde_json::from_str(&json).expect("parse benchmark JSON report");
        assert_eq!(
            benchmark_report.measurement_mode,
            ah_voice::BenchmarkMeasurementMode::Deterministic
        );
        for run in &benchmark_report.runs {
            assert_eq!(
                run.resources.before,
                ah_voice::BenchmarkResourceSnapshot {
                    rss_bytes: Some(1_000_000),
                    cpu_user_ms: Some(20),
                    cpu_system_ms: Some(5),
                    threads: Some(3),
                    file_descriptors: Some(7),
                },
                "deterministic CLI reports must not contain live resource samples, log={}",
                log.path.display()
            );
            assert_eq!(
                run.resources.delta,
                ah_voice::BenchmarkResourceDelta {
                    rss_bytes: Some(0),
                    cpu_user_ms: Some(0),
                    cpu_system_ms: Some(0),
                    threads: Some(0),
                    file_descriptors: Some(0),
                },
                "deterministic CLI reports must have stable resource deltas, log={}",
                log.path.display()
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn voice_budget_fixture_writes_json_and_markdown_reports() {
        let mut log = TestLog::new("voice_budget_fixture_writes_json_and_markdown_reports");
        let temp_dir = tempfile::tempdir().expect("create budget temp dir");
        let output_dir = temp_dir.path().join("budget");
        let report = run_budget(BudgetRequest {
            config: None,
            output_dir: Some(&output_dir),
            json: None,
            markdown: None,
            measurement_mode: ah_voice::BenchmarkMeasurementMode::Deterministic,
            repo_root: temp_dir.path(),
        })
        .await
        .expect("run fixture voice budget diagnostic");
        log.record(format!("report={report:?}"));

        assert_eq!(report.phases, 7);
        assert!(!report.degraded);
        assert_eq!(report.json_path, output_dir.join("voice-budget.json"));
        assert_eq!(report.markdown_path, output_dir.join("voice-budget.md"));
        let json = std::fs::read_to_string(&report.json_path).expect("read JSON report");
        let markdown =
            std::fs::read_to_string(&report.markdown_path).expect("read Markdown report");
        assert!(json.contains("\"phase\": \"tier1-baseline-hidden\""));
        assert!(json.contains("\"phase\": \"full-local-manager-call\""));
        assert!(markdown.contains("# Voice Resource Budget Report"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn voice_synthesize_fixture_tts_produces_valid_wav() {
        let mut log = TestLog::new("voice_synthesize_fixture_tts_produces_valid_wav");
        let temp_dir = tempfile::tempdir().expect("create synthesize temp dir");
        let output_path = temp_dir.path().join("reply.wav");

        let report = run_synthesize(SynthesizeRequest {
            backend: ah_voice::fixtures::FIXTURE_TTS_ID,
            file: None,
            output: Some(&output_path),
            artifact_dir: None,
            voice: Some("fixture-voice".to_string()),
            sample_rate_hz: Some(16_000),
            runtime: None,
            model_path: None,
            adapt_content: true,
            text: &[
                "Run".to_string(),
                "AgentHarborFS".to_string(),
                "tests".to_string(),
            ],
            repo_root: temp_dir.path(),
        })
        .await
        .expect("fixture TTS synthesizes CLI WAV");

        let wav = std::fs::read(&output_path).expect("read synthesized WAV");
        let (samples, sample_rate_hz) =
            ah_voice::AudioRecorder::decode_wav(&wav).expect("decode synthesized WAV");
        log.record(format!(
            "report={report:?} samples={} sample_rate={sample_rate_hz}",
            samples.len()
        ));

        assert_eq!(report.backend_id, ah_voice::fixtures::FIXTURE_TTS_ID);
        assert_eq!(report.output_path, output_path);
        assert_eq!(sample_rate_hz, 16_000);
        assert!(!samples.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn voice_say_fixture_tts_can_skip_or_fake_playback() {
        let mut log = TestLog::new("voice_say_fixture_tts_can_skip_or_fake_playback");
        let temp_dir = tempfile::tempdir().expect("create say temp dir");
        let no_play_output = temp_dir.path().join("say-no-play.wav");
        let played_output = temp_dir.path().join("say-played.wav");

        let no_play = run_say(SayRequest {
            backend: ah_voice::fixtures::FIXTURE_TTS_ID,
            file: None,
            output: Some(&no_play_output),
            artifact_dir: None,
            voice: Some("fixture-voice".to_string()),
            sample_rate_hz: Some(16_000),
            runtime: None,
            model_path: None,
            adapt_content: true,
            play: false,
            player_command: None,
            text: &["Automated".to_string(), "voice".to_string()],
            repo_root: temp_dir.path(),
        })
        .await
        .expect("fixture say without playback");
        assert!(no_play.playback.is_none());

        let played = run_say(SayRequest {
            backend: ah_voice::fixtures::FIXTURE_TTS_ID,
            file: None,
            output: Some(&played_output),
            artifact_dir: None,
            voice: Some("fixture-voice".to_string()),
            sample_rate_hz: Some(16_000),
            runtime: None,
            model_path: None,
            adapt_content: true,
            play: true,
            player_command: Some("true"),
            text: &["Automated".to_string(), "voice".to_string()],
            repo_root: temp_dir.path(),
        })
        .await
        .expect("fixture say with fake player");
        log.record(format!("no_play={no_play:?} played={played:?}"));

        let playback = played.playback.expect("fake player playback report");
        assert_eq!(playback.exit_code, Some(0));
        assert!(
            playback
                .command
                .last()
                .is_some_and(|arg| arg == &played_output.display().to_string()),
            "playback should append synthesized WAV path, log={}",
            log.path.display()
        );
        assert!(std::fs::metadata(no_play_output).expect("no-play wav exists").len() > 0);
        assert!(std::fs::metadata(played_output).expect("played wav exists").len() > 0);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn voice_samples_generates_fixture_and_skips_unavailable_backend() {
        let mut log = TestLog::new("voice_samples_generates_fixture_and_skips_unavailable_backend");
        let temp_dir = tempfile::tempdir().expect("create samples temp dir");
        let config_path = temp_dir.path().join("voice.toml");
        let output_dir = temp_dir.path().join("samples");
        std::fs::write(
            &config_path,
            r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"
voice = "fixture-voice"
sample_rate_hz = 16000

[[voice.backends.tts]]
id = "piper"
kind = "local"
runtime = "/definitely/missing/piper"
model = "/definitely/missing/piper-model.onnx"
voice = "missing-piper-model"
"#,
        )
        .expect("write voice sample config");

        let report = run_samples(SamplesRequest {
            config: Some(&config_path),
            output_dir: Some(&output_dir),
            json: None,
            text: "Generate a practical local voice sample.",
            adapt_content: true,
            repo_root: temp_dir.path(),
        })
        .await
        .expect("generate voice samples with skipped backend");
        log.record(format!("report={report:?}"));

        assert_eq!(report.generated, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.json_path, output_dir.join("voice-samples.json"));
        assert!(output_dir.join("fixture-tts.wav").exists());
        assert!(report.samples.iter().any(|entry| matches!(
            entry,
            SampleReportEntry::Generated {
                backend_id,
                voice,
                ..
            } if backend_id == ah_voice::fixtures::FIXTURE_TTS_ID
                && voice.as_deref() == Some("fixture-voice")
        )));
        assert!(report.samples.iter().any(|entry| matches!(
            entry,
            SampleReportEntry::Skipped {
                backend_id,
                availability,
                ..
            } if backend_id == ah_voice::PIPER_TTS_ID && !availability.is_available()
        )));
        let json = std::fs::read_to_string(&report.json_path).expect("read sample report");
        assert!(json.contains("\"generated\": 1"));
        assert!(json.contains("\"skipped\": 1"));
    }
}
