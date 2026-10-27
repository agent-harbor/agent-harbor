// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Operator-provided TOTP factors for a Codex account (CXR M6,
//! `specs/Codex-OAuth-Refresh.md` CXR-AREQ7).
//!
//! This module is storage only. It validates a Base32 seed the operator supplies,
//! and it describes how the seed and its index are laid out in the vault. It never
//! generates a code, never submits one, and never reaches a provider page. Code entry
//! is the operator's own act, the same as the device-code approval in CXR M5.
//!
//! Two vault objects per account, both sealed like any vault service credential:
//!
//! - `codex-totp-<label>`: the seed, as a [`CodexTotpDoc`].
//! - `codex-totp-index`: the labels and enrolment times, as a [`FactorIndex`]. Listing
//!   reads only this object, so it never decrypts a seed.
//!
//! The `SecretTier::TwoFactor` label applies to audit events only. It adds no storage
//! protection (`specs/Codex-OAuth-Refresh.md`, § Tier label).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use ah_authenticator::TwoFactorSeedStore;
use ah_vault_crypto::SymmetricKey;

/// Schema tag of a sealed seed document.
pub const TOTP_DOC_SCHEMA: &str = "codex-totp/v1";
/// Schema tag of the sealed label index.
pub const INDEX_SCHEMA: &str = "codex-totp-index/v1";
/// Service-name prefix of a seed object.
pub const TOTP_SERVICE_PREFIX: &str = "codex-totp-";
/// Service name of the label index object.
pub const INDEX_SERVICE: &str = "codex-totp-index";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CodexFactorError {
    #[error(
        "factor label {0:?} is invalid: use 1-32 of [a-z0-9-], starting with a letter or digit"
    )]
    InvalidLabel(String),
    #[error("the TOTP seed is empty")]
    EmptySeed,
    #[error("the TOTP seed is not valid Base32")]
    InvalidSeed,
    #[error("a factor labelled {0:?} already exists for this account")]
    AlreadyExists(String),
    #[error("no factor labelled {0:?} for this account")]
    NotFound(String),
    #[error("stored factor document is corrupt or belongs to another account")]
    Corrupt,
}

/// Validates a factor label. The label becomes part of a vault object name, so the
/// alphabet is narrow enough that two labels can never map to the same object.
pub fn validate_label(label: &str) -> Result<(), CodexFactorError> {
    let mut chars = label.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if first_ok && rest_ok && label.len() <= 32 {
        Ok(())
    } else {
        Err(CodexFactorError::InvalidLabel(label.to_string()))
    }
}

/// The vault service name of a labelled seed object.
pub fn seed_service(label: &str) -> String {
    format!("{TOTP_SERVICE_PREFIX}{label}")
}

/// Normalises and validates an operator-supplied Base32 TOTP seed.
///
/// Whitespace is dropped and case is folded, as authenticator apps display seeds in
/// groups. The seed is then checked by the authenticator crate's own decoder, so the
/// validation matches what the code generator will accept. The seed is never echoed.
pub fn validate_seed(raw: &str) -> Result<String, CodexFactorError> {
    let normalised: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if normalised.is_empty() {
        return Err(CodexFactorError::EmptySeed);
    }
    let probe = TwoFactorSeedStore::new(SymmetricKey::generate());
    probe
        .enroll_base32("probe", &normalised)
        .map_err(|_| CodexFactorError::InvalidSeed)?;
    Ok(normalised)
}

/// A sealed seed document. `Debug` redacts the seed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexTotpDoc {
    pub schema: String,
    pub account: String,
    pub label: String,
    pub kind: String,
    pub created_at: DateTime<Utc>,
    seed: String,
}

impl std::fmt::Debug for CodexTotpDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexTotpDoc")
            .field("account", &self.account)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .field("seed", &"<redacted>")
            .finish()
    }
}

impl CodexTotpDoc {
    /// Builds the document for a validated seed.
    pub fn new(account: &str, label: &str, seed: String, created_at: DateTime<Utc>) -> Self {
        Self {
            schema: TOTP_DOC_SCHEMA.to_string(),
            account: account.to_string(),
            label: label.to_string(),
            kind: "totp".to_string(),
            created_at,
            seed,
        }
    }

    /// The seed, for the authenticator to load. Callers must not log it.
    pub fn seed(&self) -> &str {
        &self.seed
    }

    /// Parses a stored document and checks it belongs to the expected account and label.
    pub fn from_bytes(bytes: &[u8], account: &str, label: &str) -> Result<Self, CodexFactorError> {
        let doc: Self = serde_json::from_slice(bytes).map_err(|_| CodexFactorError::Corrupt)?;
        if doc.schema != TOTP_DOC_SCHEMA || doc.account != account || doc.label != label {
            return Err(CodexFactorError::Corrupt);
        }
        Ok(doc)
    }
}

/// One entry of the sealed label index. Holds no seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorEntry {
    pub label: String,
    pub created_at: DateTime<Utc>,
}

/// The sealed index of an account's factor labels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorIndex {
    pub schema: String,
    pub account: String,
    pub entries: Vec<FactorEntry>,
}

impl FactorIndex {
    pub fn new(account: &str) -> Self {
        Self {
            schema: INDEX_SCHEMA.to_string(),
            account: account.to_string(),
            entries: Vec::new(),
        }
    }

    pub fn from_bytes(bytes: &[u8], account: &str) -> Result<Self, CodexFactorError> {
        let index: Self = serde_json::from_slice(bytes).map_err(|_| CodexFactorError::Corrupt)?;
        if index.schema != INDEX_SCHEMA || index.account != account {
            return Err(CodexFactorError::Corrupt);
        }
        Ok(index)
    }

    /// Adds a label, refusing a duplicate so an enrolled factor is never replaced silently.
    pub fn add(&mut self, label: &str, created_at: DateTime<Utc>) -> Result<(), CodexFactorError> {
        if self.entries.iter().any(|e| e.label == label) {
            return Err(CodexFactorError::AlreadyExists(label.to_string()));
        }
        self.entries.push(FactorEntry {
            label: label.to_string(),
            created_at,
        });
        Ok(())
    }

    /// Removes a label, returning whether it was present.
    pub fn remove(&mut self, label: &str) -> Result<(), CodexFactorError> {
        let before = self.entries.len();
        self.entries.retain(|e| e.label != label);
        if self.entries.len() == before {
            return Err(CodexFactorError::NotFound(label.to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn labels_are_narrow_enough_to_be_object_names() {
        assert!(validate_label("totp").is_ok());
        assert!(validate_label("phone-2").is_ok());
        assert!(validate_label("Phone").is_err());
        assert!(validate_label("a_b").is_err());
        assert!(validate_label("a/b").is_err());
        assert!(validate_label("-x").is_err());
        assert!(validate_label("").is_err());
        assert!(validate_label(&"a".repeat(33)).is_err());
    }

    #[test]
    fn a_valid_base32_seed_is_normalised_and_accepted() {
        // A standard RFC 4226 test seed, grouped the way authenticator apps show it.
        assert_eq!(
            validate_seed("gezd gnbv gy3t qojq gezd gnbv gy3t qojq").unwrap(),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
    }

    #[test]
    fn empty_and_malformed_seeds_are_refused_without_echo() {
        assert_eq!(
            validate_seed("   ").unwrap_err(),
            CodexFactorError::EmptySeed
        );
        let err = validate_seed("not base32!!").unwrap_err();
        assert_eq!(err, CodexFactorError::InvalidSeed);
        assert!(!err.to_string().contains("not base32"));
    }

    #[test]
    fn the_seed_document_redacts_its_seed_in_debug_output() {
        let doc = CodexTotpDoc::new(
            "codex-work",
            "totp",
            "GEZDGNBVGY3TQOJQ".into(),
            Utc.with_ymd_and_hms(2026, 10, 27, 0, 0, 0).unwrap(),
        );
        let shown = format!("{doc:?}");
        assert!(!shown.contains("GEZDGNBV"));
        assert!(shown.contains("<redacted>"));
    }

    #[test]
    fn a_document_for_another_account_or_label_is_corrupt() {
        let doc = CodexTotpDoc::new("codex-work", "totp", "GEZDGNBVGY3TQOJQ".into(), Utc::now());
        let bytes = serde_json::to_vec(&doc).unwrap();
        assert!(CodexTotpDoc::from_bytes(&bytes, "codex-work", "totp").is_ok());
        assert_eq!(
            CodexTotpDoc::from_bytes(&bytes, "codex-other", "totp").unwrap_err(),
            CodexFactorError::Corrupt
        );
        assert_eq!(
            CodexTotpDoc::from_bytes(&bytes, "codex-work", "phone").unwrap_err(),
            CodexFactorError::Corrupt
        );
    }

    #[test]
    fn the_index_refuses_duplicates_and_unknown_removals() {
        let mut index = FactorIndex::new("codex-work");
        index.add("totp", Utc::now()).unwrap();
        assert_eq!(
            index.add("totp", Utc::now()).unwrap_err(),
            CodexFactorError::AlreadyExists("totp".into())
        );
        index.remove("totp").unwrap();
        assert_eq!(
            index.remove("totp").unwrap_err(),
            CodexFactorError::NotFound("totp".into())
        );
    }
}
