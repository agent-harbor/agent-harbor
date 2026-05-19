// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User preferences endpoints
//!
//! Stores per-user preferences in a local JSON file at
//! `~/.config/agent-harbor/preferences.json`. For the platform (multi-user)
//! version this would be backed by a database table keyed on tenant/user id;
//! the file-based approach is sufficient for the single-user local mode.

use crate::ServerResult;
use crate::error::ServerError;
use ah_rest_api_contract::{UpdatePreferencesRequest, UserPreferences, UserVoicePreferences};
use axum::Json;
use std::path::PathBuf;

const PREFERENCES_PATH_ENV: &str = "AH_USER_PREFERENCES_PATH";

/// Resolve the preferences file path.
///
/// Uses the `dirs` crate to locate the platform config directory
/// (`~/.config` on Linux/macOS, `%APPDATA%` on Windows) and appends
/// `agent-harbor/preferences.json`.
fn preferences_path() -> Result<PathBuf, ServerError> {
    if let Some(path) = std::env::var_os(PREFERENCES_PATH_ENV) {
        return Ok(PathBuf::from(path));
    }

    let config_dir = dirs::config_dir().ok_or_else(|| {
        ServerError::Internal("Unable to determine user config directory".to_string())
    })?;
    Ok(config_dir.join("agent-harbor").join("preferences.json"))
}

/// Read the current preferences from disk, returning defaults when the file
/// does not yet exist.
fn read_preferences() -> Result<UserPreferences, ServerError> {
    let path = preferences_path()?;
    if !path.exists() {
        return Ok(UserPreferences::default());
    }
    let data = std::fs::read_to_string(&path)
        .map_err(|e| ServerError::Internal(format!("Failed to read preferences file: {}", e)))?;
    let prefs: UserPreferences = serde_json::from_str(&data)
        .map_err(|e| ServerError::Internal(format!("Failed to parse preferences file: {}", e)))?;
    Ok(prefs)
}

/// Write preferences to disk, creating the parent directory if necessary.
fn write_preferences(prefs: &UserPreferences) -> Result<(), ServerError> {
    let path = preferences_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            ServerError::Internal(format!("Failed to create preferences directory: {}", e))
        })?;
    }
    let data = serde_json::to_string_pretty(prefs)
        .map_err(|e| ServerError::Internal(format!("Failed to serialize preferences: {}", e)))?;
    std::fs::write(&path, data)
        .map_err(|e| ServerError::Internal(format!("Failed to write preferences file: {}", e)))?;
    Ok(())
}

fn merge_voice_preferences(
    existing: &mut Option<UserVoicePreferences>,
    incoming: UserVoicePreferences,
) {
    let target = existing.get_or_insert_with(UserVoicePreferences::default);
    if incoming.audio_mode.is_some() {
        target.audio_mode = incoming.audio_mode;
    }
    if incoming.tts_engine_id.is_some() {
        target.tts_engine_id = incoming.tts_engine_id;
    }
    if incoming.tts_voice_id.is_some() {
        target.tts_voice_id = incoming.tts_voice_id;
    }
    if incoming.leader_phrase.is_some() {
        target.leader_phrase = incoming.leader_phrase;
    }
    if incoming.wake_phrase.is_some() {
        target.wake_phrase = incoming.wake_phrase;
    }
    if incoming.screen_context_mode.is_some() {
        target.screen_context_mode = incoming.screen_context_mode;
    }
    if incoming.always_on_enabled.is_some() {
        target.always_on_enabled = incoming.always_on_enabled;
    }
}

fn merge_preferences(existing: &mut UserPreferences, incoming: UserPreferences) {
    if incoming.auto_show_inbox.is_some() {
        existing.auto_show_inbox = incoming.auto_show_inbox;
    }
    if incoming.agent_selection.is_some() {
        existing.agent_selection = incoming.agent_selection;
    }
    if incoming.theme.is_some() {
        existing.theme = incoming.theme;
    }
    if incoming.open_ide_preference.is_some() {
        existing.open_ide_preference = incoming.open_ide_preference;
    }
    if let Some(voice_preferences) = incoming.voice_preferences {
        merge_voice_preferences(&mut existing.voice_preferences, voice_preferences);
    }
}

/// `GET /api/v1/user/preferences`
///
/// Returns the current user preferences. If no preferences file exists yet,
/// returns default values (all fields `None`).
#[utoipa::path(
    get,
    path = "/api/v1/user/preferences",
    responses(
        (status = 200, description = "Current user preferences", body = UserPreferences)
    )
)]
pub async fn get_preferences() -> ServerResult<Json<UserPreferences>> {
    let prefs = read_preferences()?;
    Ok(Json(prefs))
}

/// `PUT /api/v1/user/preferences`
///
/// Merges the provided fields into the existing preferences. Fields that are
/// absent (`None` / not present in the JSON body) are left unchanged.
/// Returns the full merged preferences object.
#[utoipa::path(
    put,
    path = "/api/v1/user/preferences",
    request_body = UpdatePreferencesRequest,
    responses(
        (status = 200, description = "Updated user preferences", body = UserPreferences)
    )
)]
pub async fn update_preferences(
    Json(body): Json<UpdatePreferencesRequest>,
) -> ServerResult<Json<UserPreferences>> {
    let mut existing = read_preferences()?;
    merge_preferences(&mut existing, body.preferences);

    write_preferences(&existing)?;
    Ok(Json(existing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{
        OpenIdePreference, VoiceAudioModePreference, VoiceScreenContextModePreference,
    };
    use serde_json::json;

    #[test]
    fn merge_preferences_merges_voice_preferences_field_by_field() {
        let mut existing = UserPreferences {
            auto_show_inbox: Some(true),
            agent_selection: Some(json!({"agent": "codex"})),
            theme: Some("dark".to_string()),
            open_ide_preference: Some(OpenIdePreference::Cursor),
            voice_preferences: Some(UserVoicePreferences {
                audio_mode: Some(VoiceAudioModePreference::AlwaysOn),
                tts_engine_id: Some("fixture-tts".to_string()),
                tts_voice_id: Some("fixture-voice".to_string()),
                leader_phrase: Some("Harbor".to_string()),
                wake_phrase: Some("please".to_string()),
                screen_context_mode: Some(VoiceScreenContextModePreference::Metadata),
                always_on_enabled: Some(true),
            }),
        };

        merge_preferences(
            &mut existing,
            UserPreferences {
                voice_preferences: Some(UserVoicePreferences {
                    tts_voice_id: Some("new-voice".to_string()),
                    screen_context_mode: Some(VoiceScreenContextModePreference::VisionSummary),
                    ..UserVoicePreferences::default()
                }),
                ..UserPreferences::default()
            },
        );

        assert_eq!(existing.auto_show_inbox, Some(true));
        assert_eq!(existing.theme.as_deref(), Some("dark"));
        assert_eq!(
            existing.open_ide_preference,
            Some(OpenIdePreference::Cursor)
        );
        let voice_preferences =
            existing.voice_preferences.expect("voice preferences should remain present");
        assert_eq!(
            voice_preferences.audio_mode,
            Some(VoiceAudioModePreference::AlwaysOn)
        );
        assert_eq!(
            voice_preferences.tts_engine_id.as_deref(),
            Some("fixture-tts")
        );
        assert_eq!(voice_preferences.tts_voice_id.as_deref(), Some("new-voice"));
        assert_eq!(voice_preferences.leader_phrase.as_deref(), Some("Harbor"));
        assert_eq!(voice_preferences.wake_phrase.as_deref(), Some("please"));
        assert_eq!(
            voice_preferences.screen_context_mode,
            Some(VoiceScreenContextModePreference::VisionSummary)
        );
        assert_eq!(voice_preferences.always_on_enabled, Some(true));
    }

    #[test]
    fn merge_preferences_creates_voice_preferences_from_partial_update() {
        let mut existing = UserPreferences {
            theme: Some("system".to_string()),
            ..UserPreferences::default()
        };

        merge_preferences(
            &mut existing,
            UserPreferences {
                voice_preferences: Some(UserVoicePreferences {
                    audio_mode: Some(VoiceAudioModePreference::HoldToTalk),
                    always_on_enabled: Some(false),
                    ..UserVoicePreferences::default()
                }),
                ..UserPreferences::default()
            },
        );

        assert_eq!(existing.theme.as_deref(), Some("system"));
        let voice_preferences = existing
            .voice_preferences
            .expect("partial update should create voice preferences");
        assert_eq!(
            voice_preferences.audio_mode,
            Some(VoiceAudioModePreference::HoldToTalk)
        );
        assert_eq!(voice_preferences.always_on_enabled, Some(false));
        assert!(voice_preferences.tts_engine_id.is_none());
    }
}
