// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **metadata-only progress record** of a login request's hard-credential
//! enrollment (Credential-Automation **M17** / **M13**,
//! `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5.2).
//!
//! The intent sidecar ([`crate::enrollment::EnrollmentIntent`]) shrinks as
//! factors are established and disappears when the enrollment is complete, so
//! it cannot say what was established. This record sits beside it
//! (`login-enrollment-progress-{request_id}.json`, owner-only, in the same
//! login-surface registry directory) and keeps, per requested factor, whether
//! it is pending, established or failed. The REST server reads it to show the
//! WebUI's enrollment step; `ah credentials enroll` writes it as the
//! ceremonies run.
//!
//! It records factor *kinds* and states only: never a seed, a code, a key, a
//! token, a credential id, a mailbox address or an error message. A failed
//! factor says that it failed; the reason is in the command's output on the
//! host that ran it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::enrollment::{EnrollFactor, EnrollPurpose, EnrollmentIntent};
use crate::error::{Error, Result};

/// One credential an enrollment can establish: the `enroll` factors plus the
/// `mint_issued_token` purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentFactorKind {
    /// An AH-managed soft-passkey.
    Passkey,
    /// A TOTP seed.
    Totp,
    /// The login mailbox (email channel).
    EmailChannel,
    /// The long-lived Claude setup-token.
    SetupToken,
}

impl From<EnrollFactor> for EnrollmentFactorKind {
    fn from(factor: EnrollFactor) -> Self {
        match factor {
            EnrollFactor::Passkey => Self::Passkey,
            EnrollFactor::Totp => Self::Totp,
            EnrollFactor::EmailChannel => Self::EmailChannel,
        }
    }
}

/// Where one requested factor stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactorState {
    /// Not attempted yet (or a retry is due).
    Pending,
    /// Sealed or registered.
    Established,
    /// The last attempt failed; a retry of the command runs it again.
    Failed,
}

/// The progress of one request's enrollment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentProgress {
    /// The login request.
    pub request_id: String,
    /// The provider the account is for.
    pub provider: String,
    /// The tenant that raised the request; the REST route serves the record
    /// to that tenant only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    /// Every factor the request asked for, in the order they run.
    pub requested: Vec<EnrollmentFactorKind>,
    /// The factors established so far.
    #[serde(default)]
    pub established: Vec<EnrollmentFactorKind>,
    /// The factors whose last attempt failed.
    #[serde(default)]
    pub failed: Vec<EnrollmentFactorKind>,
    /// When the record last changed (RFC 3339).
    pub updated_at: String,
}

impl EnrollmentProgress {
    /// The all-pending record of a freshly recorded `intent`. The setup-token
    /// runs last, after the `enroll` factors, as the driver orders it.
    pub fn for_intent(intent: &EnrollmentIntent) -> Self {
        let mut requested: Vec<EnrollmentFactorKind> =
            intent.enroll.iter().copied().map(Into::into).collect();
        if intent.purpose == EnrollPurpose::MintIssuedToken {
            requested.push(EnrollmentFactorKind::SetupToken);
        }
        Self {
            request_id: intent.request_id.clone(),
            provider: intent.provider.clone(),
            owner: intent.owner.clone(),
            requested,
            established: Vec::new(),
            failed: Vec::new(),
            updated_at: now(),
        }
    }

    /// The state of `kind`; a factor the request did not ask for is
    /// [`FactorState::Pending`] only if requested, so callers iterate
    /// [`Self::requested`].
    pub fn state_of(&self, kind: EnrollmentFactorKind) -> FactorState {
        if self.established.contains(&kind) {
            FactorState::Established
        } else if self.failed.contains(&kind) {
            FactorState::Failed
        } else {
            FactorState::Pending
        }
    }

    /// Whether every requested factor is established.
    pub fn is_complete(&self) -> bool {
        self.requested.iter().all(|kind| self.established.contains(kind))
    }

    /// Record that `kind` was established (clears an earlier failure).
    pub fn mark_established(&mut self, kind: EnrollmentFactorKind) {
        self.failed.retain(|k| *k != kind);
        if !self.established.contains(&kind) {
            self.established.push(kind);
        }
        self.updated_at = now();
    }

    /// Record that the attempt at `kind` failed.
    pub fn mark_failed(&mut self, kind: EnrollmentFactorKind) {
        if !self.failed.contains(&kind) {
            self.failed.push(kind);
        }
        self.updated_at = now();
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The progress sidecar path of `request_id` in `dir`. An id that could escape
/// the directory is refused (the intent sidecar's rule).
pub fn progress_sidecar_path(dir: &Path, request_id: &str) -> Result<PathBuf> {
    // Reuse the intent path's id validation.
    crate::enrollment::intent_sidecar_path(dir, request_id)?;
    Ok(dir.join(format!("login-enrollment-progress-{request_id}.json")))
}

/// Write `progress` (owner-only, replaced atomically).
pub fn persist_progress(dir: &Path, progress: &EnrollmentProgress) -> Result<PathBuf> {
    let path = progress_sidecar_path(dir, &progress.request_id)?;
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(progress)?;
    let staging = dir.join(format!(
        ".login-enrollment-progress-{}.json.tmp",
        progress.request_id
    ));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&staging)?;
        std::io::Write::write_all(&mut file, &json)?;
        file.sync_all()?;
    }
    std::fs::rename(&staging, &path)?;
    Ok(path)
}

/// Load the progress of `request_id`: `None` when none was recorded. A
/// symlink or a non-regular file in its place is refused.
pub fn load_progress(dir: &Path, request_id: &str) -> Result<Option<EnrollmentProgress>> {
    let path = progress_sidecar_path(dir, request_id)?;
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Io(e)),
    };
    if !metadata.file_type().is_file() {
        return Err(Error::Validation(format!(
            "the enrollment progress of request {request_id} is not a regular file"
        )));
    }
    let progress: EnrollmentProgress = serde_json::from_slice(&std::fs::read(&path)?)?;
    if progress.request_id != request_id {
        return Err(Error::Validation(format!(
            "the enrollment progress at {} names another request",
            path.display()
        )));
    }
    Ok(Some(progress))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::two_factor::AutonomyLevel;

    fn intent(purpose: EnrollPurpose, enroll: Vec<EnrollFactor>) -> EnrollmentIntent {
        EnrollmentIntent {
            request_id: "req-1".to_string(),
            provider: "claude".to_string(),
            account: String::new(),
            profile_path: "/profiles.example.test/claude-work".to_string(),
            owner: "org-1".to_string(),
            purpose,
            autonomy: AutonomyLevel::StoredFactors,
            enroll,
        }
    }

    #[test]
    fn a_new_record_lists_the_requested_factors_with_the_token_last() {
        let progress = EnrollmentProgress::for_intent(&intent(
            EnrollPurpose::MintIssuedToken,
            vec![EnrollFactor::Passkey, EnrollFactor::Totp],
        ));
        assert_eq!(
            progress.requested,
            vec![
                EnrollmentFactorKind::Passkey,
                EnrollmentFactorKind::Totp,
                EnrollmentFactorKind::SetupToken
            ]
        );
        assert!(!progress.is_complete());
        assert_eq!(
            progress.state_of(EnrollmentFactorKind::Totp),
            FactorState::Pending
        );
    }

    #[test]
    fn established_failed_and_retry_transitions() {
        let mut progress = EnrollmentProgress::for_intent(&intent(
            EnrollPurpose::PersistentAccount,
            vec![EnrollFactor::Passkey, EnrollFactor::Totp],
        ));
        progress.mark_established(EnrollmentFactorKind::Passkey);
        progress.mark_failed(EnrollmentFactorKind::Totp);
        assert_eq!(
            progress.state_of(EnrollmentFactorKind::Passkey),
            FactorState::Established
        );
        assert_eq!(
            progress.state_of(EnrollmentFactorKind::Totp),
            FactorState::Failed
        );
        assert!(!progress.is_complete());
        progress.mark_established(EnrollmentFactorKind::Totp);
        assert_eq!(
            progress.state_of(EnrollmentFactorKind::Totp),
            FactorState::Established
        );
        assert!(progress.failed.is_empty(), "a retry clears the failure");
        assert!(progress.is_complete());
    }

    #[test]
    fn the_record_round_trips_and_carries_only_kinds_and_states() {
        let dir = tempfile::tempdir().unwrap();
        let mut progress = EnrollmentProgress::for_intent(&intent(
            EnrollPurpose::MintIssuedToken,
            vec![EnrollFactor::EmailChannel],
        ));
        progress.mark_established(EnrollmentFactorKind::EmailChannel);
        persist_progress(dir.path(), &progress).unwrap();
        assert_eq!(
            load_progress(dir.path(), "req-1").unwrap().as_ref(),
            Some(&progress)
        );
        let text =
            std::fs::read_to_string(progress_sidecar_path(dir.path(), "req-1").unwrap()).unwrap();
        for forbidden in ["seed", "secret", "address", "password", "@"] {
            assert!(!text.contains(forbidden), "{forbidden} in {text}");
        }
        assert_eq!(load_progress(dir.path(), "other").unwrap(), None);
    }

    #[test]
    fn a_request_id_cannot_name_a_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(progress_sidecar_path(dir.path(), "../x").is_err());
        assert!(load_progress(dir.path(), "a/b").is_err());
    }
}
