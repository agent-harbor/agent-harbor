// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server verifier's last good answers on disk (decision Q117,
//! `specs/LLM-Request-Capture.md` § Remote proxy service, "Hub outages":
//! "Kept across restarts", "The file's contents", "Its permissions", "When
//! it is written", "At start").
//!
//! `device-token-answers.json` in `serve-remote --state-dir` lists, for each
//! token the Agent Harbor server last accepted, the token's SHA-256, the
//! device id and expiry the server gave, and when it gave them:
//!
//! ```json
//! {"format": "ah-device-token-answers/v1",
//!  "answers": [{"token_sha256": "…", "device_id": "…",
//!               "expires_at": null, "accepted_at": "2026-11-10T08:00:00Z"}]}
//! ```
//!
//! It never holds a token: the proxy hashes whatever a client presents, so a
//! digest read from the file cannot be presented as one. The file is
//! written with [`super::state::write_atomic`] (a fresh `O_CREAT | O_EXCL`
//! temporary file at mode `0600`, synced and renamed over the old one, so
//! it never exists at a wider mode and a planted symlink is replaced, never
//! written through) and read with [`super::state::read_owner_only_bounded`],
//! which refuses a symlink, a file owned by another user, one with any group
//! or other permission bit and one larger than [`MAX_FILE_BYTES`] (read no
//! further than that, so a crafted file cannot exhaust memory at start; of
//! what it lists, the newest 4096 answers are kept). Nothing here is ever
//! fatal: a file that cannot
//! be used is logged and treated as empty, and the next write replaces it.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::state::{OwnerOnlyReadError, read_owner_only_bounded, write_atomic};

/// The file's name in the state directory.
pub const DEVICE_TOKEN_ANSWERS_FILE: &str = "device-token-answers.json";

/// The file's `format`.
pub const DEVICE_TOKEN_ANSWERS_FORMAT: &str = "ah-device-token-answers/v1";

/// The file's mode.
const FILE_MODE: u32 = 0o600;

/// The largest file loaded. The proxy writes at most 4096 answers of a few
/// hundred bytes each (a device id of up to 256 characters, JSON-escaped at
/// worst sixfold), well under this; a larger file is not one it wrote, and
/// is not read past this bound, so it cannot exhaust memory or time at
/// start.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// One last good answer as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAnswer {
    /// Lowercase hex SHA-256 of the token.
    pub token_sha256: String,
    /// The device the server named.
    pub device_id: String,
    /// The token's expiry as the server gave it.
    pub expires_at: Option<DateTime<Utc>>,
    /// When the server last gave an answer with these values.
    pub accepted_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Document {
    format: String,
    answers: Vec<serde_json::Value>,
}

/// The answers file of one state directory.
#[derive(Debug, Clone)]
pub struct AnswersFile {
    path: PathBuf,
}

impl AnswersFile {
    /// The answers file in `state_dir`.
    pub fn in_state_dir(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join(DEVICE_TOKEN_ANSWERS_FILE),
        }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load the answers usable at `now`, newest first, at most `limit`.
    ///
    /// A missing file is empty. A file that cannot be read safely (a
    /// symlink, another owner, a group or other bit), cannot be parsed, or
    /// has another `format` is logged at `warn` and is empty. Entries whose
    /// expiry has passed or that are malformed are dropped and counted in
    /// one `warn` line that names neither a token nor a digest.
    pub fn load(&self, now: DateTime<Utc>, limit: usize) -> Vec<StoredAnswer> {
        let text = match read_owner_only_bounded(&self.path, MAX_FILE_BYTES) {
            Ok(text) => text,
            Err(OwnerOnlyReadError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Vec::new();
            }
            Err(OwnerOnlyReadError::Io { action, source }) => {
                tracing::warn!(
                    path = %self.path.display(),
                    action,
                    error = %source,
                    "cannot read the device token answers file (a symlink, a file that is not \
                     regular and one larger than 16 MiB are refused); starting with no last good \
                     answers"
                );
                return Vec::new();
            }
            Err(OwnerOnlyReadError::Permissions { mode }) => {
                tracing::warn!(
                    path = %self.path.display(),
                    mode = format!("{mode:03o}"),
                    "the device token answers file is owned by another user or readable by \
                     others; not loaded, the next write replaces it"
                );
                return Vec::new();
            }
        };
        let document = match serde_json::from_str::<Document>(&text) {
            Ok(document) if document.format == DEVICE_TOKEN_ANSWERS_FORMAT => document,
            Ok(document) => {
                tracing::warn!(
                    path = %self.path.display(),
                    format = %document.format.chars().take(64).collect::<String>(),
                    "the device token answers file has an unknown format; not loaded"
                );
                return Vec::new();
            }
            Err(error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "the device token answers file is not valid; not loaded"
                );
                return Vec::new();
            }
        };
        let total = document.answers.len();
        let (mut expired, mut malformed) = (0_usize, 0_usize);
        let mut answers: Vec<StoredAnswer> = document
            .answers
            .into_iter()
            .filter_map(
                |value| match serde_json::from_value::<StoredAnswer>(value) {
                    Ok(answer) if !is_well_formed(&answer) => {
                        malformed += 1;
                        None
                    }
                    Ok(answer) if answer.expires_at.is_some_and(|at| at <= now) => {
                        expired += 1;
                        None
                    }
                    Ok(answer) => Some(answer),
                    Err(_) => {
                        malformed += 1;
                        None
                    }
                },
            )
            .collect();
        if expired + malformed > 0 {
            tracing::warn!(
                path = %self.path.display(),
                expired,
                malformed,
                "dropped device token answers that expired or are malformed"
            );
        }
        answers.sort_by(|a, b| b.accepted_at.cmp(&a.accepted_at));
        answers.dedup_by(|later, earlier| later.token_sha256 == earlier.token_sha256);
        answers.truncate(limit);
        tracing::info!(
            path = %self.path.display(),
            loaded = answers.len(),
            listed = total,
            "loaded the last good device token answers"
        );
        answers
    }

    /// Replace the file with `answers` (atomically, mode `0600`).
    pub fn write(&self, answers: &[StoredAnswer]) -> Result<(), String> {
        let document = serde_json::json!({
            "format": DEVICE_TOKEN_ANSWERS_FORMAT,
            "answers": answers,
        });
        let bytes = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
        write_atomic(&self.path, &bytes, FILE_MODE).map_err(|error| error.to_string())
    }
}

/// A digest of 64 lowercase hex characters and a non-empty device id.
fn is_well_formed(answer: &StoredAnswer) -> bool {
    answer.token_sha256.len() == 64
        && answer
            .token_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && !answer.device_id.trim().is_empty()
        && answer.device_id.len() <= 256
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(digest_byte: char, expires_at: Option<DateTime<Utc>>, age_secs: i64) -> StoredAnswer {
        StoredAnswer {
            token_sha256: digest_byte.to_string().repeat(64),
            device_id: format!("device-{digest_byte}"),
            expires_at,
            accepted_at: Utc::now() - chrono::Duration::seconds(age_secs),
        }
    }

    #[test]
    fn a_written_file_loads_back_without_expired_or_malformed_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AnswersFile::in_state_dir(dir.path());
        let now = Utc::now();
        let kept = answer('a', Some(now + chrono::Duration::hours(1)), 10);
        let unbounded = answer('b', None, 5);
        let expired = answer('c', Some(now - chrono::Duration::seconds(1)), 1);
        let mut malformed = answer('d', None, 1);
        malformed.token_sha256 = "D".repeat(64);
        file.write(&[kept.clone(), unbounded.clone(), expired, malformed])
            .expect("write");
        assert_eq!(file.load(now, 10), vec![unbounded, kept]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(file.path()).expect("stat").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn the_newest_answers_are_kept_up_to_the_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AnswersFile::in_state_dir(dir.path());
        let answers = [
            answer('a', None, 30),
            answer('b', None, 10),
            answer('c', None, 20),
        ];
        file.write(&answers).expect("write");
        let loaded = file.load(Utc::now(), 2);
        assert_eq!(loaded, vec![answers[1].clone(), answers[2].clone()]);
    }

    #[test]
    fn a_missing_corrupt_or_foreign_file_is_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AnswersFile::in_state_dir(dir.path());
        assert!(file.load(Utc::now(), 10).is_empty(), "missing");
        for text in [
            "{ not json".to_string(),
            serde_json::json!({"format": "something-else/v9", "answers": []}).to_string(),
        ] {
            std::fs::write(file.path(), text).expect("write");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600))
                    .expect("chmod");
            }
            assert!(file.load(Utc::now(), 10).is_empty());
        }
    }

    #[test]
    fn a_file_over_the_size_bound_is_not_loaded_and_is_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AnswersFile::in_state_dir(dir.path());
        let stored = answer('f', None, 1);
        file.write(std::slice::from_ref(&stored)).expect("write");
        let mut text = std::fs::read_to_string(file.path()).expect("read");
        // Valid JSON, padded past the bound with whitespace.
        text.push_str(&" ".repeat(usize::try_from(MAX_FILE_BYTES).expect("bound")));
        std::fs::write(file.path(), text).expect("pad");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        assert!(file.load(Utc::now(), 10).is_empty(), "too large");
        file.write(std::slice::from_ref(&stored)).expect("rewrite");
        assert_eq!(file.load(Utc::now(), 10), vec![stored], "repaired");
    }

    #[cfg(unix)]
    #[test]
    fn a_readable_by_others_or_symlinked_file_is_not_loaded_and_is_replaced() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AnswersFile::in_state_dir(dir.path());
        let stored = answer('e', None, 1);
        file.write(std::slice::from_ref(&stored)).expect("write");
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644))
            .expect("chmod");
        assert!(file.load(Utc::now(), 10).is_empty(), "0644 is not loaded");
        file.write(std::slice::from_ref(&stored)).expect("rewrite");
        assert_eq!(file.load(Utc::now(), 10), vec![stored.clone()], "repaired");

        let target = dir.path().join("elsewhere.json");
        std::fs::rename(file.path(), &target).expect("move");
        std::os::unix::fs::symlink(&target, file.path()).expect("symlink");
        assert!(
            file.load(Utc::now(), 10).is_empty(),
            "a symlink is not loaded"
        );
        let before = std::fs::read(&target).expect("target");
        file.write(&[]).expect("write over the symlink");
        assert!(
            std::fs::symlink_metadata(file.path()).expect("stat").file_type().is_file(),
            "the symlink was replaced"
        );
        assert_eq!(
            std::fs::read(&target).expect("target"),
            before,
            "not written through"
        );
    }
}
