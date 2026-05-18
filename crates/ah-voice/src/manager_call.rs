// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local audio-call draft composition for manager-style task kickoff.

use crate::backend::{
    AudioInput, TtsOptions, VoiceCorrectionOptions, VoicePipeline, VoicePipelineArtifacts,
    VoicePipelineOptions,
};
use crate::leader::LeaderPhraseConfig;
use crate::pipeline::BackendVoicePipeline;
use crate::{Result, VoiceError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A task draft confirmed through a local voice manager call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDraft {
    pub id: String,
    pub description: String,
    pub confirmed: bool,
    pub user_turns: Vec<String>,
    pub assistant_turns: Vec<String>,
    pub artifact_ids: Vec<String>,
}

/// Scripted local manager response policy used until real manager-agent
/// dialogue is wired to this audio path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockManagerCallScript {
    pub first_response: String,
    pub confirmation_response: String,
}

impl Default for MockManagerCallScript {
    fn default() -> Self {
        Self {
            first_response: "I have a draft. Please confirm the task.".to_string(),
            confirmation_response: "Confirmed. I saved the task draft.".to_string(),
        }
    }
}

/// Options for a two-turn local manager audio call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManagerAudioCallOptions {
    pub correction: VoiceCorrectionOptions,
    pub required_leader: Option<LeaderPhraseConfig>,
    pub artifact_dir: Option<PathBuf>,
    pub tts: TtsOptions,
    pub script: MockManagerCallScript,
}

/// Run two user audio turns and two assistant TTS turns into a confirmed draft.
pub async fn run_mock_manager_audio_call(
    pipeline: &BackendVoicePipeline,
    first_user_turn: AudioInput,
    second_user_turn: AudioInput,
    options: ManagerAudioCallOptions,
) -> Result<TaskDraft> {
    let first = pipeline
        .transcribe_prompt(
            first_user_turn,
            VoicePipelineOptions {
                correction: options.correction.clone(),
                required_leader: options.required_leader.clone(),
                artifact_dir: options.artifact_dir.clone(),
                ..VoicePipelineOptions::default()
            },
        )
        .await?;
    let first_text = first.command_text.clone().ok_or_else(|| {
        VoiceError::Transcription("first manager call turn did not produce text".to_string())
    })?;

    let (_, first_tts_artifacts) = pipeline
        .synthesize_response(
            &options.script.first_response,
            options.tts.clone(),
            options.artifact_dir.clone(),
        )
        .await?;

    let second = pipeline
        .transcribe_prompt(
            second_user_turn,
            VoicePipelineOptions {
                correction: options.correction.clone(),
                artifact_dir: options.artifact_dir.clone(),
                ..VoicePipelineOptions::default()
            },
        )
        .await?;
    let second_text = second.command_text.clone().ok_or_else(|| {
        VoiceError::Transcription("second manager call turn did not produce text".to_string())
    })?;

    let (_, second_tts_artifacts) = pipeline
        .synthesize_response(
            &options.script.confirmation_response,
            options.tts,
            options.artifact_dir,
        )
        .await?;

    let mut artifact_ids = Vec::new();
    collect_artifact_ids(&first.artifacts, &mut artifact_ids);
    collect_artifact_ids(&first_tts_artifacts, &mut artifact_ids);
    collect_artifact_ids(&second.artifacts, &mut artifact_ids);
    collect_artifact_ids(&second_tts_artifacts, &mut artifact_ids);

    let confirmed = second_text.to_ascii_lowercase().contains("confirm");
    if !confirmed {
        return Err(VoiceError::Transcription(
            "manager call was not confirmed by the second user turn".to_string(),
        ));
    }

    Ok(TaskDraft {
        id: format!(
            "voice-draft-{}",
            &blake3::hash(first_text.as_bytes()).to_hex().to_string()[..12]
        ),
        description: first_text,
        confirmed,
        user_turns: vec![first.command_text.unwrap_or_default(), second_text],
        assistant_turns: vec![
            options.script.first_response,
            options.script.confirmation_response,
        ],
        artifact_ids,
    })
}

fn collect_artifact_ids(artifacts: &VoicePipelineArtifacts, out: &mut Vec<String>) {
    out.extend(artifacts.input_audio_id.iter().cloned());
    out.extend(artifacts.turn_metadata_id.iter().cloned());
    out.extend(artifacts.tts_audio_ids.iter().cloned());
}
