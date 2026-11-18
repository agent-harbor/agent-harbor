// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Writing coding sessions into the unified history store — Sensitive Data
//! Sources SDS12 ("Coding sessions in the unified history";
//! `specs/Sensitive-Data-Sources.md`).
//!
//! SDS3 built the page-encrypted unified history store
//! ([`Fts5HistoryStore`]); SDS8 defined the conversation model in which a
//! coding session is a [`SESSION_HISTORY_SOURCE`] conversation; SDS12 turns a
//! supervised task's `.ahr` recording into that model (the pure extraction is
//! [`ah_recorder::coding_transcript`]) and writes it to the store, so a coding
//! session is found by history search alongside chats.
//!
//! This module is the thin, store-aware half: it upserts an extracted
//! transcript, and imports a directory of existing recordings. Idempotency is
//! the store's — [`Fts5HistoryStore::upsert_transcript`] is keyed by the
//! conversation id (the session id), so re-indexing a session at its end and a
//! later re-import both replace its one entry rather than adding a second. The
//! import additionally skips a session already present so the count of
//! *newly added* sessions is observable (the SDS3 migration's "skip-by-id +
//! upsert-by-id" idempotency, applied to recordings).
//!
//! What is **not** here (left outstanding, as SDS3/SDS4 left their live-daemon
//! cutovers): wiring [`index_coding_session`] into the running daemon's
//! recording finalize/append path, and the WebUI surfacing of coding sessions.
//! The functions here are the reusable core those seams will call.

use std::path::Path;

use ah_local_db::history::Fts5HistoryStore;
use ah_recorder::coding_transcript::{
    CodingSessionMeta, RecipientKeypair, collect_session_recordings, extract_coding_transcript,
};

/// What a one-time import of a directory of recordings did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    /// Sessions written to the store for the first time by this import.
    pub added: usize,
    /// Sessions already in the store, left untouched (idempotent re-import).
    pub skipped: usize,
    /// Recordings that could not be read or rendered; the import went on.
    pub failed: usize,
}

/// Extract the coding session at `recording_path` and write it to the unified
/// history store `store` as a [`SESSION_HISTORY_SOURCE`] conversation.
///
/// This is the "at session end" path: the daemon knows the session's metadata
/// (title, agent, workspace, timestamps) and passes it in `meta`; whatever it
/// leaves out is derived from the recording. `recipient` opens a sealed `AHRE`
/// recording (SDS4) and is unused for a legacy `AHRC` one.
///
/// [`SESSION_HISTORY_SOURCE`]: ah_domain_types::conversation::SESSION_HISTORY_SOURCE
pub async fn index_coding_session(
    store: &Fts5HistoryStore,
    recording_path: &Path,
    recipient: Option<&RecipientKeypair>,
    meta: &CodingSessionMeta,
) -> anyhow::Result<()> {
    let transcript = extract_coding_transcript(recording_path, recipient, meta)?;
    store.upsert_transcript(&transcript).await?;
    Ok(())
}

/// Import every `<session_id>/events.ahr` recording under `recordings_dir` into
/// `store`, once each.
///
/// A session already in the store is skipped (not re-read), so running this
/// twice adds nothing the second time and the store keeps exactly one copy of
/// each session. A recording that cannot be read or rendered is counted as a
/// failure and does not stop the import (a cut-short recording is still
/// rendered from what was read, so a failure here is a genuinely unreadable
/// file). `recipient` opens sealed `AHRE` recordings (SDS4).
pub async fn import_recordings(
    store: &Fts5HistoryStore,
    recordings_dir: &Path,
    recipient: Option<&RecipientKeypair>,
) -> anyhow::Result<ImportOutcome> {
    let mut outcome = ImportOutcome::default();
    for (session_id, path) in collect_session_recordings(recordings_dir)? {
        // Skip-by-id: a session already imported is left as it is, so the
        // second run of an import adds nothing.
        if store.has_conversation(&session_id).await? {
            outcome.skipped += 1;
            continue;
        }
        let meta = CodingSessionMeta::for_session(session_id);
        match extract_coding_transcript(&path, recipient, &meta) {
            Ok(transcript) => {
                store.upsert_transcript(&transcript).await?;
                outcome.added += 1;
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    "SDS12 import: a recording could not be read; skipping it"
                );
                outcome.failed += 1;
            }
        }
    }
    Ok(outcome)
}
