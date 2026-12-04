// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST handlers of the rough-note drafts (specs/REST-Service/API.md § Voice
//! Input, TTS, and Calls; specs/Communication-Channels.md § Rough Notes):
//!
//! - `POST /api/v1/voice/notes`: upload a note as `audio/wav`, with
//!   `X-AH-Note-Id` (the client's UUID; a repeated upload with the same id
//!   returns the existing note), `X-AH-Captured-At` (RFC 3339) and
//!   `X-AH-Surface`, and optionally `X-AH-Note-Context` (the page in focus).
//!   Returns `201 { id, status }`, or `200` with the same body for a repeat.
//! - `GET /api/v1/voice/notes?status=unreviewed|reviewed|all`: the note drafts.
//! - `GET /api/v1/voice/notes/{noteId}/audio`: the audio, while it is kept.
//! - `DELETE /api/v1/voice/notes/{noteId}`: delete a note and its audio.
//!
//! The notes of each organisation are kept apart (`voice_notes::NoteStore`).
//! A note's audio is kept `[voice.notes] retention_days` (default 30), read
//! from the hub's voice config (`AH_VOICE_REST_CONFIG`, the file its
//! transcription reads too).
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

use crate::error::{ServerError, ServerResult};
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
    pub notes: Vec<NoteRecord>,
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

/// The audio retention in days from the text of the hub's voice config, or the
/// default when there is none. A config that does not parse keeps the default
/// and is reported: a typo must not make the hub delete audio early.
pub(crate) fn retention_days_from(config_text: Option<&str>) -> u32 {
    let Some(text) = config_text else {
        return DEFAULT_RETENTION_DAYS;
    };
    match ah_voice::VoiceConfig::from_toml_str(text) {
        Ok(config) => config.notes.retention_days,
        Err(error) => {
            tracing::warn!(%error, "voice config unreadable; notes keep audio the default {DEFAULT_RETENTION_DAYS} days");
            DEFAULT_RETENTION_DAYS
        }
    }
}

/// The audio retention configured for this hub (`[voice.notes] retention_days`).
async fn retention_days() -> u32 {
    let Some(path) = std::env::var_os(crate::handlers::voice::VOICE_REST_CONFIG_ENV) else {
        return DEFAULT_RETENTION_DAYS;
    };
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => retention_days_from(Some(&text)),
        Err(error) => {
            tracing::warn!(%error, path = %std::path::Path::new(&path).display(), "voice config not readable; notes keep audio the default");
            DEFAULT_RETENTION_DAYS
        }
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

pub async fn upload_note(
    Extension(tenant): Extension<TenantContext>,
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
    // A repeat is answered from the store without transcribing again.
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
    };
    let retention = retention_days().await;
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

pub async fn list_notes(
    Extension(tenant): Extension<TenantContext>,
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
    let retention = retention_days().await;
    let notes = blocking(move || {
        store.purge_expired_audio(Utc::now(), retention)?;
        store.list(filter)
    })
    .await?;
    Ok(Json(NoteListResponse { notes }))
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
    Path(note_id): Path<String>,
) -> ServerResult<StatusCode> {
    let store = store_for(&tenant)?;
    blocking(move || store.delete(&note_id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIPELINE: &str = "[voice.pipeline]\ndefault_asr = \"fixture-asr\"\n\n[[voice.backends.asr]]\nid = \"fixture-asr\"\nkind = \"fixture\"\n";

    #[test]
    fn retention_is_the_default_without_a_voice_config() {
        assert_eq!(retention_days_from(None), DEFAULT_RETENTION_DAYS);
    }

    #[test]
    fn retention_comes_from_voice_notes() {
        let text = format!("[voice]\n{PIPELINE}\n[voice.notes]\nretention_days = 7\n");
        assert_eq!(retention_days_from(Some(&text)), 7);
        let without = format!("[voice]\n{PIPELINE}");
        assert_eq!(retention_days_from(Some(&without)), 30);
    }

    #[test]
    fn an_unparseable_config_keeps_the_default_rather_than_deleting_early() {
        assert_eq!(
            retention_days_from(Some("[voice.notes]\nretention_days = 0x\n")),
            DEFAULT_RETENTION_DAYS
        );
    }
}
