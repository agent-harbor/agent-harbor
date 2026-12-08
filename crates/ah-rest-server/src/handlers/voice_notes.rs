// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST handlers of the rough-note drafts (specs/REST-Service/API.md § Voice
//! Input, TTS, and Calls; specs/Communication-Channels.md § Rough Notes):
//!
//! - `POST /api/v1/voice/notes`: upload a note as `audio/wav`, with
//!   `X-AH-Note-Id` (the client's UUID; a repeated upload with the same id
//!   from the same user returns the existing note, and another user's is
//!   refused with `409`), `X-AH-Captured-At` (RFC 3339) and
//!   `X-AH-Surface`, and optionally `X-AH-Note-Context` (the page in focus).
//!   Returns `201 { id, status }`, or `200` with the same body for a repeat.
//! - `GET /api/v1/voice/notes?status=unreviewed|reviewed|all`: the note drafts.
//! - `GET /api/v1/voice/notes/{noteId}/audio`: the audio, while it is kept.
//! - `DELETE /api/v1/voice/notes/{noteId}`: delete a note and its audio.
//!
//! The notes of each organisation are kept apart (`voice_notes::NoteStore`),
//! and each note keeps the user who captured it ([`note_user`]). A note's
//! audio is kept `[voice.notes] retention_days` (default 30), and its inbox
//! item takes `[voice.notes] inbox_priority` (default `low`), both read from
//! the hub's voice config (`AH_VOICE_REST_CONFIG`, the file its transcription
//! reads too).
//! A note whose transcription fails is still kept, with the reason: the phone
//! deletes its copy on the acknowledgement, so refusing it would lose it.

use axum::{
    Json,
    body::Bytes,
    extract::{Extension, Path, Query},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use ah_local_db::TenantContext;
use ah_voice::VoiceNotesConfig;

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::voice_notes::{
    self, DEFAULT_RETENTION_DAYS, NewNote, NoteFilter, NoteRecord, NoteStatus, NoteStore,
    NoteStoreError,
};

/// A note's audio may not exceed the transcription limit (16 MiB, about eight
/// minutes of 16 kHz mono; `[voice.notes] max_duration_secs` is 300).
const MAX_NOTE_AUDIO_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct NoteUploadResponse {
    pub id: String,
    pub status: NoteStatus,
}

#[derive(Debug, Deserialize)]
pub struct NoteListQuery {
    pub status: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct NoteListResponse {
    pub notes: Vec<ListedNote>,
}

/// A note as `GET /api/v1/voice/notes` lists it (`specs/REST-Service/API.md`
/// § Voice Input, TTS, and Calls): the record without the hub's bookkeeping
/// (who captured it, its inbox item's priority).
#[derive(Debug, Serialize, PartialEq)]
pub struct ListedNote {
    pub id: String,
    pub captured_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    pub surface: String,
    pub context: Option<String>,
    pub transcript: Option<String>,
    pub transcription_error: Option<String>,
    pub redactions: usize,
    pub status: NoteStatus,
    pub audio_kept: bool,
}

impl From<NoteRecord> for ListedNote {
    fn from(note: NoteRecord) -> Self {
        Self {
            id: note.id,
            captured_at: note.captured_at,
            received_at: note.received_at,
            surface: note.surface,
            context: note.context,
            transcript: note.transcript,
            transcription_error: note.transcription_error,
            redactions: note.redactions,
            status: note.status,
            audio_kept: note.audio_kept,
        }
    }
}

fn store_for(tenant: &TenantContext) -> ServerResult<NoteStore> {
    let root = voice_notes::default_root().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "voice notes need a data directory ($XDG_DATA_HOME or $HOME)".to_string(),
        )
    })?;
    Ok(NoteStore::for_org(&root, tenant.org_id().as_str()))
}

fn store_error(error: NoteStoreError) -> ServerError {
    match error {
        NoteStoreError::InvalidId(_) | NoteStoreError::InvalidSurface(_) => {
            ServerError::BadRequest(error.to_string())
        }
        NoteStoreError::NotFound(_) => ServerError::NotFound(error.to_string()),
        NoteStoreError::HeldByAnotherUser(_) => ServerError::Conflict(error.to_string()),
        NoteStoreError::Io(_) | NoteStoreError::Record { .. } => {
            ServerError::Internal(error.to_string())
        }
    }
}

/// Run a store operation off the async runtime (it does file I/O).
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, NoteStoreError> + Send + 'static,
) -> ServerResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|join| ServerError::Internal(format!("voice notes task failed: {join}")))?
        .map_err(store_error)
}

/// The `[voice.notes]` settings from the text of the hub's voice config, or
/// the defaults when there is none. A config that does not parse keeps the
/// defaults and is reported: a typo must not make the hub delete audio early.
pub(crate) fn notes_settings_from(config_text: Option<&str>) -> VoiceNotesConfig {
    let Some(text) = config_text else {
        return VoiceNotesConfig::default();
    };
    match ah_voice::VoiceConfig::from_toml_str(text) {
        Ok(config) => config.notes,
        Err(error) => {
            tracing::warn!(%error, "voice config unreadable; notes keep the default settings (audio {DEFAULT_RETENTION_DAYS} days)");
            VoiceNotesConfig::default()
        }
    }
}

/// The `[voice.notes]` settings configured for this hub.
pub(crate) async fn notes_settings() -> VoiceNotesConfig {
    let Some(path) = std::env::var_os(crate::handlers::voice::VOICE_REST_CONFIG_ENV) else {
        return VoiceNotesConfig::default();
    };
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => notes_settings_from(Some(&text)),
        Err(error) => {
            tracing::warn!(%error, path = %std::path::Path::new(&path).display(), "voice config not readable; notes keep the default settings");
            VoiceNotesConfig::default()
        }
    }
}

/// The user a note is kept for ([`crate::voice_notes::NoteRecord::user`]):
/// the authenticated user on a hub with users, and `None` on a single-user
/// hub, whose every caller is its one user. There the `X-User-Id` a request
/// may carry is cooperative attribution, not identity, so a note never hangs
/// on it: a phone that sends none and a browser that sends one see the same
/// notes.
pub(crate) fn note_user(
    state: &AppState,
    principal: Option<&AuthenticatedTenantPrincipal>,
) -> Option<String> {
    if matches!(state.config.deployment_mode, DeploymentMode::SingleUser) {
        return None;
    }
    principal.and_then(|principal| principal.user_id.clone())
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

pub async fn upload_note(
    Extension(tenant): Extension<TenantContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Response> {
    let content_type = header_str(&headers, header::CONTENT_TYPE.as_str()).unwrap_or("");
    if !crate::handlers::voice::is_wav_content_type(content_type) {
        return Err(ServerError::UnsupportedMediaType(format!(
            "expected audio/wav, got {content_type:?}"
        )));
    }
    if body.is_empty() {
        return Err(ServerError::BadRequest("the note has no audio".to_string()));
    }
    if body.len() > MAX_NOTE_AUDIO_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "a note's audio is at most {MAX_NOTE_AUDIO_BYTES} bytes"
        )));
    }
    let id = header_str(&headers, "x-ah-note-id")
        .ok_or_else(|| ServerError::BadRequest("X-AH-Note-Id is required".to_string()))?
        .to_string();
    let captured_at = header_str(&headers, "x-ah-captured-at")
        .ok_or_else(|| ServerError::BadRequest("X-AH-Captured-At is required".to_string()))
        .and_then(|value| {
            DateTime::parse_from_rfc3339(value)
                .map(|time| time.with_timezone(&Utc))
                .map_err(|err| {
                    ServerError::BadRequest(format!("X-AH-Captured-At is not RFC 3339: {err}"))
                })
        })?;
    let surface = header_str(&headers, "x-ah-surface")
        .ok_or_else(|| ServerError::BadRequest("X-AH-Surface is required".to_string()))?
        .to_string();
    let context = header_str(&headers, "x-ah-note-context").map(str::to_string);

    let store = store_for(&tenant)?;
    let user = note_user(&state, principal.as_deref());
    let settings = notes_settings().await;
    // A repeat is answered from the store without transcribing again; so is
    // another user's upload with a held id, which the store refuses.
    let known = {
        let store = store.clone();
        let id = id.clone();
        blocking(move || store.get(&id)).await?
    };
    let transcription = match known {
        Some(_) => None,
        None => Some(
            crate::handlers::voice::transcribe_audio_bytes(&body)
                .await
                .map(|response| response.corrected_transcript)
                .map_err(|err| err.to_string()),
        ),
    };
    let note = NewNote {
        id,
        captured_at,
        surface,
        context,
        wav: body.to_vec(),
        user,
        inbox_priority: settings.inbox_priority,
    };
    let retention = settings.retention_days;
    let (record, created) = {
        let store = store.clone();
        blocking(move || {
            let outcome = store.put(note, Utc::now(), move |_| {
                transcription.unwrap_or_else(|| Err("not transcribed".to_string()))
            })?;
            // Retention runs with each upload, so no scheduler is needed.
            store.purge_expired_audio(Utc::now(), retention)?;
            Ok(outcome)
        })
        .await?
    };
    let status = if created {
        // A new note is a new item of its capturer's inbox.
        state.inbox.change_signal().notify_waiters();
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(NoteUploadResponse {
            id: record.id,
            status: record.status,
        }),
    )
        .into_response())
}

/// `GET /api/v1/voice/notes`: the caller's own notes ([`note_user`]), the
/// ones the caller's inbox lists as `unreviewed_note` items; on a
/// single-user hub, every note.
pub async fn list_notes(
    Extension(tenant): Extension<TenantContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    axum::extract::State(state): axum::extract::State<AppState>,
    Query(query): Query<NoteListQuery>,
) -> ServerResult<Json<NoteListResponse>> {
    let filter = match query.status.as_deref().unwrap_or("unreviewed") {
        "unreviewed" => NoteFilter::Unreviewed,
        "reviewed" => NoteFilter::Reviewed,
        "all" => NoteFilter::All,
        other => {
            return Err(ServerError::BadRequest(format!(
                "status must be unreviewed, reviewed or all, not {other:?}"
            )));
        }
    };
    let store = store_for(&tenant)?;
    let user = note_user(&state, principal.as_deref());
    let retention = notes_settings().await.retention_days;
    let notes = blocking(move || {
        store.purge_expired_audio(Utc::now(), retention)?;
        store.list_of(filter, user.as_deref())
    })
    .await?;
    Ok(Json(NoteListResponse {
        notes: notes.into_iter().map(ListedNote::from).collect(),
    }))
}

pub async fn get_note_audio(
    Extension(tenant): Extension<TenantContext>,
    Path(note_id): Path<String>,
) -> ServerResult<Response> {
    let store = store_for(&tenant)?;
    let bytes = blocking(move || store.audio(&note_id)).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "audio/wav"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}

pub async fn delete_note(
    Extension(tenant): Extension<TenantContext>,
    axum::extract::State(state): axum::extract::State<AppState>,
    Path(note_id): Path<String>,
) -> ServerResult<StatusCode> {
    let store = store_for(&tenant)?;
    blocking(move || store.delete(&note_id)).await?;
    // A deleted note's item leaves its capturer's inbox.
    state.inbox.change_signal().notify_waiters();
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIPELINE: &str = "[voice.pipeline]\ndefault_asr = \"fixture-asr\"\n\n[[voice.backends.asr]]\nid = \"fixture-asr\"\nkind = \"fixture\"\n";

    #[test]
    fn retention_is_the_default_without_a_voice_config() {
        assert_eq!(
            notes_settings_from(None).retention_days,
            DEFAULT_RETENTION_DAYS
        );
    }

    #[test]
    fn retention_comes_from_voice_notes() {
        let text = format!("[voice]\n{PIPELINE}\n[voice.notes]\nretention_days = 7\n");
        assert_eq!(notes_settings_from(Some(&text)).retention_days, 7);
        let without = format!("[voice]\n{PIPELINE}");
        assert_eq!(notes_settings_from(Some(&without)).retention_days, 30);
    }

    #[test]
    fn the_inbox_priority_comes_from_voice_notes() {
        let text = format!("[voice]\n{PIPELINE}\n[voice.notes]\ninbox_priority = \"high\"\n");
        assert_eq!(
            notes_settings_from(Some(&text)).inbox_priority,
            ah_voice::NoteInboxPriority::High
        );
        assert_eq!(
            notes_settings_from(None).inbox_priority,
            ah_voice::NoteInboxPriority::Low
        );
    }

    #[test]
    fn the_listing_leaves_out_the_capturing_user_and_the_items_priority() {
        let record = NoteRecord {
            id: "0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f".into(),
            captured_at: Utc::now(),
            received_at: Utc::now(),
            surface: "phone-app".into(),
            context: None,
            transcript: Some("t".into()),
            transcription_error: None,
            redactions: 0,
            status: NoteStatus::Unreviewed,
            audio_kept: true,
            user: Some("alice".into()),
            inbox_priority: ah_voice::NoteInboxPriority::High,
        };
        let listed = serde_json::to_value(ListedNote::from(record)).unwrap();
        let mut keys: Vec<_> = listed.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "audio_kept",
                "captured_at",
                "context",
                "id",
                "received_at",
                "redactions",
                "status",
                "surface",
                "transcript",
                "transcription_error"
            ]
        );
    }

    #[test]
    fn an_unparseable_config_keeps_the_default_rather_than_deleting_early() {
        assert_eq!(
            notes_settings_from(Some("[voice.notes]\nretention_days = 0x\n")).retention_days,
            DEFAULT_RETENTION_DAYS
        );
    }
}
