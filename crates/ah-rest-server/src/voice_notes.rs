// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's rough-note drafts (specs/Communication-Channels.md § Rough Notes;
//! the REST surface is specs/REST-Service/API.md § Voice Input, TTS, and Calls).
//!
//! A rough note is a voice memo that expects no answer. The hub that
//! transcribes it keeps it as a **note draft** until the user reviews or deletes
//! it. Notes are files, not database rows: specs/Voice-Transcription.md
//! § Real-Use Data Collection keeps them "under the same directory modes and
//! redaction, in a sibling `voice-notes/` directory", that is
//! `$XDG_DATA_HOME/agent-harbor/voice-notes/` (macOS:
//! `~/Library/Application Support/agent-harbor/voice-notes/`), mode 0700, with
//! files 0600. Each organisation has its own subdirectory, so one tenant's
//! notes are never listed to another.
//!
//! Per note, `<id>.json` holds the record and `<id>.wav` the audio. The record
//! is written last, through a temporary file and a rename, so a crash leaves no
//! half-written record. Transcripts are redacted before they are written
//! (`[REDACTED:<detector>]`, the same detectors as the LLM-traffic capture);
//! audio cannot be redacted. Audio older than `retention_days` is deleted by
//! [`NoteStore::purge_expired_audio`]; the transcript stays until the note is
//! deleted.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ah_credentials::traffic_redaction::TrafficRedactor;
use ah_voice::NoteInboxPriority;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// Audio kept this many days unless configured (`[voice.notes] retention_days`).
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

/// Whether the user has reviewed a note yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteStatus {
    Unreviewed,
    Reviewed,
}

/// One note draft, as stored and as listed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteRecord {
    /// The client's UUID (`X-AH-Note-Id`), the idempotency key.
    pub id: String,
    /// When the recording started, as the client reported it.
    pub captured_at: DateTime<Utc>,
    /// When the hub received it.
    pub received_at: DateTime<Utc>,
    /// Where it was captured (`phone-shortcut`, `phone-app`, …).
    pub surface: String,
    /// The page or session in focus at capture, when the surface had one.
    pub context: Option<String>,
    /// The corrected transcript, redacted; `None` when transcription failed.
    pub transcript: Option<String>,
    /// Why there is no transcript, when there is none.
    pub transcription_error: Option<String>,
    /// How many secrets the redaction removed from the transcript.
    pub redactions: usize,
    pub status: NoteStatus,
    /// Whether the audio is still kept (it is deleted after the retention).
    pub audio_kept: bool,
    /// The user who captured it; `None` on a hub with one user, where every
    /// caller is that user. A note is its capturer's own: only they repeat
    /// its upload, and only their inbox lists it
    /// (`specs/Inbox-Prioritization.md` § Inbox Items, "unreviewed note").
    /// Not part of the listing's wire shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The priority of the note's inbox item, `[voice.notes] inbox_priority`
    /// when the note was stored. A record kept before the setting existed
    /// reads as `low`, the setting's default.
    #[serde(default)]
    pub inbox_priority: NoteInboxPriority,
}

/// A new note as the upload carries it.
#[derive(Debug, Clone)]
pub struct NewNote {
    pub id: String,
    pub captured_at: DateTime<Utc>,
    pub surface: String,
    pub context: Option<String>,
    pub wav: Vec<u8>,
    /// The user uploading it ([`NoteRecord::user`]).
    pub user: Option<String>,
    /// `[voice.notes] inbox_priority` at the upload.
    pub inbox_priority: NoteInboxPriority,
}

/// What a transcription produced for a new note.
pub type TranscriptionOutcome = Result<String, String>;

/// Which notes a listing returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteFilter {
    Unreviewed,
    Reviewed,
    All,
}

#[derive(Debug, thiserror::Error)]
pub enum NoteStoreError {
    #[error("invalid note id {0:?}: expected a UUID")]
    InvalidId(String),
    #[error("invalid surface {0:?}: expected 1-64 letters, digits, '-' or '_'")]
    InvalidSurface(String),
    #[error("note {0} not found")]
    NotFound(String),
    /// Another user's note has this id (`409 Conflict`): a client's UUID is
    /// the note's key, so one user cannot repeat, or overwrite, another's.
    #[error("note {0} is another user's")]
    HeldByAnotherUser(String),
    #[error("voice-notes storage: {0}")]
    Io(#[from] std::io::Error),
    #[error("voice-notes record {path}: {source}")]
    Record {
        path: PathBuf,
        source: serde_json::Error,
    },
}

/// The note drafts of one organisation, in one directory.
#[derive(Debug, Clone)]
pub struct NoteStore {
    dir: PathBuf,
}

/// The hub's voice-notes root, beside the voice-collection directory.
pub fn default_root() -> Option<PathBuf> {
    dirs::data_dir().map(|data| data.join("agent-harbor").join("voice-notes"))
}

/// A note id must be a UUID: it becomes a file name, so nothing else is
/// accepted (no path separators, no dots).
fn validate_id(id: &str) -> Result<(), NoteStoreError> {
    uuid::Uuid::parse_str(id)
        .map(|_| ())
        .map_err(|_| NoteStoreError::InvalidId(id.to_string()))
}

fn validate_surface(surface: &str) -> Result<(), NoteStoreError> {
    let ok = !surface.is_empty()
        && surface.len() <= 64
        && surface.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(NoteStoreError::InvalidSurface(surface.to_string()))
    }
}

/// Create `dir` (and its parents) and make it private to the hub's user.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write `bytes` to `path` as a private file, atomically (temporary file, then
/// rename), so a reader never sees half a file.
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)
}

impl NoteStore {
    /// The notes of `org_id` under `root`. The org id becomes a directory name,
    /// so anything but letters, digits, `-` and `_` is replaced.
    pub fn for_org(root: &Path, org_id: &str) -> Self {
        let safe: String = org_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Self {
            dir: root.join(if safe.is_empty() {
                "_".to_string()
            } else {
                safe
            }),
        }
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn audio_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.wav"))
    }

    fn read_record(&self, path: &Path) -> Result<NoteRecord, NoteStoreError> {
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|source| NoteStoreError::Record {
            path: path.to_path_buf(),
            source,
        })
    }

    fn write_record(&self, record: &NoteRecord) -> Result<(), NoteStoreError> {
        let bytes = serde_json::to_vec_pretty(record).map_err(|source| NoteStoreError::Record {
            path: self.record_path(&record.id),
            source,
        })?;
        write_private_file(&self.record_path(&record.id), &bytes)?;
        Ok(())
    }

    /// The note with this id, if the store has it.
    pub fn get(&self, id: &str) -> Result<Option<NoteRecord>, NoteStoreError> {
        validate_id(id)?;
        let path = self.record_path(id);
        if !path.exists() {
            return Ok(None);
        }
        self.read_record(&path).map(Some)
    }

    /// Keep a new note. A note whose id the store already has is returned as
    /// it is, with `false`, when the same user uploads it: the upload is
    /// idempotent, so a phone that retries after a lost acknowledgement never
    /// makes a duplicate. Another user's upload with that id is refused
    /// ([`NoteStoreError::HeldByAnotherUser`]). `transcribe` runs only for a
    /// new note, before the record is written, so a stored note's transcript
    /// is final; its text is redacted before anything is written.
    pub fn put(
        &self,
        note: NewNote,
        now: DateTime<Utc>,
        transcribe: impl FnOnce(&[u8]) -> TranscriptionOutcome,
    ) -> Result<(NoteRecord, bool), NoteStoreError> {
        validate_id(&note.id)?;
        validate_surface(&note.surface)?;
        if let Some(existing) = self.get(&note.id)? {
            if existing.user != note.user {
                return Err(NoteStoreError::HeldByAnotherUser(note.id));
            }
            return Ok((existing, false));
        }
        create_private_dir(&self.dir)?;
        // The audio first: the record is what makes a note exist, so a crash
        // between the two leaves an orphaned WAV, never a record without audio.
        write_private_file(&self.audio_path(&note.id), &note.wav)?;
        let redactor = TrafficRedactor::new();
        let (transcript, transcription_error, redactions) = match transcribe(&note.wav) {
            Ok(text) => {
                let redacted = redactor.redact_text(&text);
                (Some(redacted.text), None, redacted.redactions)
            }
            Err(error) => (None, Some(redactor.redact_text(&error).text), 0),
        };
        let context = note.context.map(|context| redactor.redact_text(&context).text);
        let record = NoteRecord {
            id: note.id,
            captured_at: note.captured_at,
            received_at: now,
            surface: note.surface,
            context,
            transcript,
            transcription_error,
            redactions,
            status: NoteStatus::Unreviewed,
            audio_kept: true,
            user: note.user,
            inbox_priority: note.inbox_priority,
        };
        self.write_record(&record)?;
        Ok((record, true))
    }

    /// The notes that match `filter`, oldest capture first.
    pub fn list(&self, filter: NoteFilter) -> Result<Vec<NoteRecord>, NoteStoreError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut notes = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let record = self.read_record(&path)?;
            let keep = match filter {
                NoteFilter::All => true,
                NoteFilter::Unreviewed => record.status == NoteStatus::Unreviewed,
                NoteFilter::Reviewed => record.status == NoteStatus::Reviewed,
            };
            if keep {
                notes.push(record);
            }
        }
        notes.sort_by(|a, b| a.captured_at.cmp(&b.captured_at).then(a.id.cmp(&b.id)));
        Ok(notes)
    }

    /// The notes of `user` ([`NoteRecord::user`]) that match `filter`, oldest
    /// capture first: what the user's inbox lists.
    pub fn list_of(
        &self,
        filter: NoteFilter,
        user: Option<&str>,
    ) -> Result<Vec<NoteRecord>, NoteStoreError> {
        let mut notes = self.list(filter)?;
        notes.retain(|note| note.user.as_deref() == user);
        Ok(notes)
    }

    /// The note's audio, while it is kept.
    pub fn audio(&self, id: &str) -> Result<Vec<u8>, NoteStoreError> {
        validate_id(id)?;
        match fs::read(self.audio_path(id)) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(NoteStoreError::NotFound(id.to_string()))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The audio of `user`'s note ([`NoteRecord::user`]). Another user's
    /// note answers [`NoteStoreError::NotFound`], as a note the store does not
    /// have does, so an id never tells whether someone else holds it.
    pub fn audio_of(&self, id: &str, user: Option<&str>) -> Result<Vec<u8>, NoteStoreError> {
        self.owned(id, user)?;
        self.audio(id)
    }

    /// Delete `user`'s note; another user's answers
    /// [`NoteStoreError::NotFound`] and stays.
    pub fn delete_of(&self, id: &str, user: Option<&str>) -> Result<(), NoteStoreError> {
        self.owned(id, user)?;
        self.delete(id)
    }

    /// `Ok` when the store holds note `id` and it is `user`'s.
    fn owned(&self, id: &str, user: Option<&str>) -> Result<(), NoteStoreError> {
        match self.get(id)? {
            Some(note) if note.user.as_deref() == user => Ok(()),
            _ => Err(NoteStoreError::NotFound(id.to_string())),
        }
    }

    /// Delete a note: its record and its audio.
    pub fn delete(&self, id: &str) -> Result<(), NoteStoreError> {
        validate_id(id)?;
        let record = self.record_path(id);
        if !record.exists() {
            return Err(NoteStoreError::NotFound(id.to_string()));
        }
        match fs::remove_file(self.audio_path(id)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        fs::remove_file(record)?;
        Ok(())
    }

    /// Delete the audio of every note received more than `retention_days` ago;
    /// the transcripts stay. Returns the ids whose audio was deleted.
    pub fn purge_expired_audio(
        &self,
        now: DateTime<Utc>,
        retention_days: u32,
    ) -> Result<Vec<String>, NoteStoreError> {
        let cutoff = now - Duration::days(i64::from(retention_days));
        let mut purged = Vec::new();
        for mut record in self.list(NoteFilter::All)? {
            if !record.audio_kept || record.received_at > cutoff {
                continue;
            }
            match fs::remove_file(self.audio_path(&record.id)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            record.audio_kept = false;
            self.write_record(&record)?;
            purged.push(record.id);
        }
        Ok(purged)
    }
}

#[cfg(test)]
mod tests {
    //! The store against a real temporary directory: no mocks. Transcription
    //! is a closure here because the store takes the transcript as an input;
    //! the REST path that calls the hub's transcription is covered by the
    //! phone suite (phn_m4_note_capture_e2e) against a real hub.
    use super::*;

    const ID_A: &str = "0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f";
    const ID_B: &str = "7a6b5c4d-2222-4e3f-8a9b-0c1d2e3f4a5b";

    fn note(id: &str, minute: u32) -> NewNote {
        NewNote {
            id: id.to_string(),
            captured_at: DateTime::parse_from_rfc3339(&format!("2026-11-29T10:{minute:02}:00Z"))
                .unwrap()
                .with_timezone(&Utc),
            surface: "phone-shortcut".to_string(),
            context: None,
            wav: b"RIFF....WAVE".to_vec(),
            user: None,
            inbox_priority: NoteInboxPriority::Low,
        }
    }

    fn by(user: &str, mut new: NewNote) -> NewNote {
        new.user = Some(user.to_string());
        new
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-29T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn store() -> (tempfile::TempDir, NoteStore) {
        let root = tempfile::tempdir().unwrap();
        let store = NoteStore::for_org(root.path(), "org-1");
        (root, store)
    }

    #[test]
    fn put_keeps_audio_and_a_redacted_transcript() {
        let (_root, store) = store();
        let (record, created) = store
            .put(note(ID_A, 1), now(), |_| {
                Ok(
                    "remind me to rotate sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
                        .into(),
                )
            })
            .unwrap();
        assert!(created);
        let transcript = record.transcript.unwrap();
        assert!(
            transcript.starts_with("remind me to rotate [REDACTED:"),
            "{transcript}"
        );
        assert!(!transcript.contains("sk-ant-api03"));
        assert_eq!(record.redactions, 1);
        assert_eq!(record.status, NoteStatus::Unreviewed);
        assert_eq!(store.audio(ID_A).unwrap(), b"RIFF....WAVE");
        // What was written to disk is the redacted text, too.
        let on_disk = fs::read_to_string(store.record_path(ID_A)).unwrap();
        assert!(!on_disk.contains("sk-ant-api03"));
    }

    #[test]
    fn a_repeated_upload_returns_the_existing_note_without_transcribing() {
        let (_root, store) = store();
        let (first, _) = store.put(note(ID_A, 1), now(), |_| Ok("first".into())).unwrap();
        let (again, created) = store
            .put(note(ID_A, 1), now(), |_| {
                panic!("a known note is not transcribed again")
            })
            .unwrap();
        assert!(!created);
        assert_eq!(again, first);
        assert_eq!(store.list(NoteFilter::All).unwrap().len(), 1);
    }

    #[test]
    fn the_capturing_user_is_kept_and_their_repeat_is_the_same_note() {
        let (_root, store) = store();
        let (first, created) =
            store.put(by("alice", note(ID_A, 1)), now(), |_| Ok("first".into())).unwrap();
        assert!(created);
        assert_eq!(first.user.as_deref(), Some("alice"));
        let (again, created) = store
            .put(by("alice", note(ID_A, 1)), now(), |_| {
                panic!("a known note is not transcribed again")
            })
            .unwrap();
        assert!(!created);
        assert_eq!(again, first);
    }

    #[test]
    fn another_users_upload_with_an_id_the_hub_holds_is_refused() {
        let (_root, store) = store();
        store.put(by("alice", note(ID_A, 1)), now(), |_| Ok("hers".into())).unwrap();
        let refused = store.put(by("bob", note(ID_A, 1)), now(), |_| {
            panic!("a refused upload is not transcribed")
        });
        assert!(
            matches!(refused, Err(NoteStoreError::HeldByAnotherUser(ref id)) if id == ID_A),
            "{refused:?}"
        );
        // A hub's one user (no user recorded) and a named user are different
        // users too: neither takes the other's note.
        assert!(matches!(
            store.put(note(ID_A, 1), now(), |_| Ok(String::new())),
            Err(NoteStoreError::HeldByAnotherUser(_))
        ));
        let kept = store.get(ID_A).unwrap().unwrap();
        assert_eq!(kept.user.as_deref(), Some("alice"));
        assert_eq!(kept.transcript.as_deref(), Some("hers"));
    }

    #[test]
    fn the_inbox_priority_is_fixed_when_the_note_is_stored() {
        let (_root, store) = store();
        let mut normal = note(ID_A, 1);
        normal.inbox_priority = NoteInboxPriority::Normal;
        store.put(normal, now(), |_| Ok("a".into())).unwrap();
        // A setting changed afterwards reaches only the notes captured after it.
        let mut retried = note(ID_A, 1);
        retried.inbox_priority = NoteInboxPriority::High;
        let (kept, created) = store.put(retried, now(), |_| Ok("a".into())).unwrap();
        assert!(!created);
        assert_eq!(kept.inbox_priority, NoteInboxPriority::Normal);
    }

    #[test]
    fn a_record_kept_before_users_were_recorded_is_the_hubs_one_users_at_low() {
        let (_root, store) = store();
        create_private_dir(&store.dir).unwrap();
        let legacy = format!(
            r#"{{"id":"{ID_A}","captured_at":"2026-11-29T10:01:00Z","received_at":"2026-11-29T10:01:05Z","surface":"phone-app","context":null,"transcript":"old","transcription_error":null,"redactions":0,"status":"unreviewed","audio_kept":true}}"#
        );
        fs::write(store.record_path(ID_A), legacy).unwrap();
        let record = store.get(ID_A).unwrap().unwrap();
        assert_eq!(record.user, None);
        assert_eq!(record.inbox_priority, NoteInboxPriority::Low);
        assert_eq!(
            store.list_of(NoteFilter::Unreviewed, None).unwrap().len(),
            1
        );
    }

    #[test]
    fn list_of_returns_only_the_users_own_notes() {
        let (_root, store) = store();
        store.put(by("alice", note(ID_A, 1)), now(), |_| Ok("a".into())).unwrap();
        store.put(by("bob", note(ID_B, 2)), now(), |_| Ok("b".into())).unwrap();
        let ids = |user: Option<&str>| -> Vec<String> {
            store
                .list_of(NoteFilter::Unreviewed, user)
                .unwrap()
                .into_iter()
                .map(|n| n.id)
                .collect()
        };
        assert_eq!(ids(Some("alice")), vec![ID_A]);
        assert_eq!(ids(Some("bob")), vec![ID_B]);
        assert!(ids(None).is_empty());
        assert_eq!(store.list(NoteFilter::All).unwrap().len(), 2);
    }

    #[test]
    fn another_users_note_is_not_found_for_audio_or_delete() {
        let (_root, store) = store();
        store.put(by("alice", note(ID_A, 1)), now(), |_| Ok("a".into())).unwrap();
        for user in [Some("bob"), None] {
            assert!(matches!(
                store.audio_of(ID_A, user),
                Err(NoteStoreError::NotFound(_))
            ));
            assert!(matches!(
                store.delete_of(ID_A, user),
                Err(NoteStoreError::NotFound(_))
            ));
        }
        assert!(store.get(ID_A).unwrap().is_some(), "her note stays");
        assert!(store.audio_of(ID_A, Some("alice")).is_ok());
        store.delete_of(ID_A, Some("alice")).unwrap();
        assert!(store.get(ID_A).unwrap().is_none());
    }

    #[test]
    fn a_failed_transcription_still_keeps_the_note() {
        let (_root, store) = store();
        let (record, created) = store
            .put(note(ID_A, 1), now(), |_| {
                Err("no provider configured".into())
            })
            .unwrap();
        assert!(created);
        assert_eq!(record.transcript, None);
        assert_eq!(
            record.transcription_error.as_deref(),
            Some("no provider configured")
        );
        assert!(store.audio(ID_A).is_ok());
    }

    #[test]
    fn ids_and_surfaces_that_could_escape_the_directory_are_refused() {
        let (_root, store) = store();
        for id in ["../etc/passwd", "a/b", "", "not-a-uuid"] {
            assert!(matches!(
                store.put(note(id, 1), now(), |_| Ok(String::new())),
                Err(NoteStoreError::InvalidId(_))
            ));
            assert!(matches!(store.audio(id), Err(NoteStoreError::InvalidId(_))));
            assert!(matches!(
                store.delete(id),
                Err(NoteStoreError::InvalidId(_))
            ));
        }
        let mut bad = note(ID_A, 1);
        bad.surface = "../x".into();
        assert!(matches!(
            store.put(bad, now(), |_| Ok(String::new())),
            Err(NoteStoreError::InvalidSurface(_))
        ));
    }

    #[test]
    fn list_filters_by_status_oldest_first_and_orgs_are_separate() {
        let (root, store) = store();
        store.put(note(ID_B, 5), now(), |_| Ok("b".into())).unwrap();
        store.put(note(ID_A, 1), now(), |_| Ok("a".into())).unwrap();
        let ids: Vec<_> =
            store.list(NoteFilter::Unreviewed).unwrap().into_iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![ID_A, ID_B]);
        assert!(store.list(NoteFilter::Reviewed).unwrap().is_empty());
        let other = NoteStore::for_org(root.path(), "org-2");
        assert!(other.list(NoteFilter::All).unwrap().is_empty());
        // An org id with path characters stays one directory below the root.
        let odd = NoteStore::for_org(root.path(), "../../x");
        assert_eq!(odd.dir.parent(), Some(root.path()));
    }

    #[test]
    fn delete_removes_the_record_and_the_audio() {
        let (_root, store) = store();
        store.put(note(ID_A, 1), now(), |_| Ok("a".into())).unwrap();
        store.delete(ID_A).unwrap();
        assert!(store.get(ID_A).unwrap().is_none());
        assert!(matches!(
            store.audio(ID_A),
            Err(NoteStoreError::NotFound(_))
        ));
        assert!(matches!(
            store.delete(ID_A),
            Err(NoteStoreError::NotFound(_))
        ));
    }

    #[test]
    fn retention_deletes_old_audio_and_keeps_the_transcript() {
        let (_root, store) = store();
        let long_ago = now() - Duration::days(31);
        store.put(note(ID_A, 1), long_ago, |_| Ok("old".into())).unwrap();
        store.put(note(ID_B, 2), now(), |_| Ok("new".into())).unwrap();
        assert_eq!(
            store.purge_expired_audio(now(), 30).unwrap(),
            vec![ID_A.to_string()]
        );
        let old = store.get(ID_A).unwrap().unwrap();
        assert!(!old.audio_kept);
        assert_eq!(old.transcript.as_deref(), Some("old"));
        assert!(matches!(
            store.audio(ID_A),
            Err(NoteStoreError::NotFound(_))
        ));
        assert!(store.audio(ID_B).is_ok());
        // A second pass finds nothing more to do.
        assert!(store.purge_expired_audio(now(), 30).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_directory_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, store) = store();
        store.put(note(ID_A, 1), now(), |_| Ok("a".into())).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store.dir), 0o700);
        assert_eq!(mode(&store.record_path(ID_A)), 0o600);
        assert_eq!(mode(&store.audio_path(ID_A)), 0o600);
    }
}
