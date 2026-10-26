// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CAs Agent Harbor added to the system trust settings
//! (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody: "Agent
//! Harbor tracks what it trusted").
//!
//! `trusted-cas.json` in the LLM proxy state directory lists, for every CA
//! the repair command (or the installer through it) trusted, its role,
//! fingerprint and certificate. The repair command removes the trust of a
//! listed CA that is no longer current, and never touches a certificate that
//! is not listed. The file holds certificates only (public data); it is
//! still written owner-only, like everything in the state directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::CaRole;

/// The record's file name in the LLM proxy state directory.
pub const TRUST_RECORD_FILE: &str = "trusted-cas.json";

/// One CA Agent Harbor trusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedCa {
    /// Its role when it was trusted.
    pub role: CaRole,
    /// Its fingerprint.
    pub sha256: String,
    /// Its certificate, PEM (needed to remove the trust later).
    pub cert_pem: String,
    /// When it was trusted (RFC 3339).
    pub trusted_at: String,
}

/// The record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustRecord {
    /// Format version.
    #[serde(default = "version_one")]
    version: u32,
    /// The trusted CAs.
    #[serde(default)]
    cas: Vec<TrustedCa>,
}

const fn version_one() -> u32 {
    1
}

impl TrustRecord {
    /// The record's path under the LLM proxy state directory.
    pub fn path_in(state_dir: &Path) -> PathBuf {
        state_dir.join(TRUST_RECORD_FILE)
    }

    /// Read the record; a missing file is an empty record.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(serde_json::from_str(&text)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                version: 1,
                cas: Vec::new(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// The trusted CAs.
    pub fn entries(&self) -> &[TrustedCa] {
        &self.cas
    }

    /// Whether `sha256` is listed.
    pub fn contains(&self, sha256: &str) -> bool {
        self.cas.iter().any(|entry| entry.sha256 == sha256)
    }

    /// List a CA (replacing an entry with the same fingerprint).
    pub fn add(&mut self, role: CaRole, sha256: &str, cert_pem: &str) {
        self.remove(sha256);
        self.cas.push(TrustedCa {
            role,
            sha256: sha256.to_string(),
            cert_pem: cert_pem.to_string(),
            trusted_at: chrono::Utc::now().to_rfc3339(),
        });
    }

    /// Drop a CA from the list.
    pub fn remove(&mut self, sha256: &str) {
        self.cas.retain(|entry| entry.sha256 != sha256);
    }

    /// Write the record atomically, owner-only.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut record = self.clone();
        record.version = 1;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut temp, &record)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            temp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}
