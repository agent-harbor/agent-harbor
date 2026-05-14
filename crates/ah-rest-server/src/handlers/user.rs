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
use ah_rest_api_contract::{UpdatePreferencesRequest, UserPreferences};
use axum::Json;
use std::path::PathBuf;

/// Resolve the preferences file path.
///
/// Uses the `dirs` crate to locate the platform config directory
/// (`~/.config` on Linux/macOS, `%APPDATA%` on Windows) and appends
/// `agent-harbor/preferences.json`.
fn preferences_path() -> Result<PathBuf, ServerError> {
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

    // Merge: only overwrite fields that are present in the incoming request.
    if body.preferences.auto_show_inbox.is_some() {
        existing.auto_show_inbox = body.preferences.auto_show_inbox;
    }
    if body.preferences.agent_selection.is_some() {
        existing.agent_selection = body.preferences.agent_selection;
    }
    if body.preferences.theme.is_some() {
        existing.theme = body.preferences.theme;
    }
    if body.preferences.open_ide_preference.is_some() {
        existing.open_ide_preference = body.preferences.open_ide_preference;
    }

    write_preferences(&existing)?;
    Ok(Json(existing))
}
