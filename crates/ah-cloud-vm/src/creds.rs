// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-credential discovery.
//!
//! Each adapter pulls its API credentials from one of three sources, in
//! priority order:
//!
//! 1. **Environment variables** — `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY`,
//!    `GOOGLE_APPLICATION_CREDENTIALS`, `AZURE_TENANT_ID`/`AZURE_CLIENT_ID`/
//!    `AZURE_CLIENT_SECRET`, `HCLOUD_TOKEN`, `DIGITALOCEAN_TOKEN`, etc.
//! 2. **Credential files** — `~/.aws/credentials`, `~/.config/gcloud/application_default_credentials.json`,
//!    `~/.azure/credentials`, `~/.oci/config`, `~/.config/openstack/clouds.yaml`.
//! 3. **Instance-attached identity** — EC2 IMDSv2 IAM role, GCE metadata
//!    service ADC, Azure IMDS managed identity.
//!
//! The [`CloudCredentials`] trait is implemented by each adapter's
//! per-cloud credential struct. This module provides only the shared
//! infrastructure (priority enum, error type, file-reading helpers).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Where the credentials came from. Used by `ah server start
/// --credentials <flavor>` to let operators force a specific source
/// when multiple are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialSource {
    /// Read from environment variables.
    Env,
    /// Read from a per-cloud credentials file (`~/.aws/credentials`, etc.).
    File,
    /// Read from the cloud's instance metadata service (IMDS).
    InstanceMetadata,
    /// Try each source in priority order.
    Auto,
}

impl CredentialSource {
    /// Parse a CLI string into a [`CredentialSource`]. Accepts both
    /// the canonical kebab-case form (`instance-metadata`) and the
    /// shorter aliases (`env`, `file`, `iam`, `imds`, `auto`).
    pub fn parse(s: &str) -> Result<Self, CredentialsError> {
        match s {
            "env" => Ok(Self::Env),
            "file" | "credentials-file" | "profile" => Ok(Self::File),
            "iam" | "imds" | "instance-metadata" | "instance-profile" | "managed-identity" => {
                Ok(Self::InstanceMetadata)
            }
            "auto" => Ok(Self::Auto),
            other => Err(CredentialsError::UnknownSource(other.to_string())),
        }
    }
}

/// Errors returned by [`CloudCredentials::resolve`].
#[derive(Debug, Error)]
pub enum CredentialsError {
    /// The requested credential source is not recognized.
    #[error("unknown credential source `{0}` (valid: env, file, iam, auto)")]
    UnknownSource(String),

    /// No credentials are available via any source the adapter
    /// supports.
    #[error("no credentials available for cloud `{cloud}` (tried: {tried:?})")]
    Missing {
        /// Cloud identifier (`"aws-ec2"`, `"gcp-compute"`, …).
        cloud: &'static str,
        /// Sources the adapter attempted, in order.
        tried: Vec<CredentialSource>,
    },

    /// A specific source was requested but is not configured.
    #[error("credentials source `{kind:?}` not configured for cloud `{cloud}`: {detail}")]
    SourceNotConfigured {
        /// Cloud identifier.
        cloud: &'static str,
        /// Which source was requested.
        kind: CredentialSource,
        /// Why it failed.
        detail: String,
    },

    /// An I/O error reading a credentials file.
    #[error("io error reading credentials: {0}")]
    Io(#[from] std::io::Error),

    /// A parse error in a credentials file.
    #[error("parse error in credentials file: {0}")]
    Parse(String),

    /// A session could not be minted from the configured credential source
    /// (an STS, Roles Anywhere or vault failure). `detail` names the failing
    /// step and never carries secret material.
    #[error(
        "credential source `{credential_source}` for cloud `{cloud}` could not mint a session: {detail}"
    )]
    Mint {
        /// Cloud identifier.
        cloud: &'static str,
        /// The `credential.source` value that failed (`vault-static-key`, …).
        credential_source: String,
        /// Which step failed and why.
        detail: String,
    },
}

/// Trait implemented by every cloud adapter's credential struct.
///
/// `resolve` walks the priority chain and returns the first source
/// that yields a usable credential, or [`CredentialsError::Missing`]
/// if none do.
pub trait CloudCredentials: Sized {
    /// Stable cloud identifier (returned in [`CredentialsError::Missing`]).
    fn cloud_id() -> &'static str;

    /// Try to resolve credentials. When `source == Auto` walks the
    /// priority chain `Env → File → InstanceMetadata`; otherwise tries
    /// only the requested source.
    fn resolve(source: CredentialSource) -> Result<Self, CredentialsError>;

    /// Resolve from environment variables. Default: not configured.
    fn resolve_env() -> Result<Self, CredentialsError> {
        Err(CredentialsError::SourceNotConfigured {
            cloud: Self::cloud_id(),
            kind: CredentialSource::Env,
            detail: "env-var credential source not implemented".to_string(),
        })
    }

    /// Resolve from per-cloud credentials file. Default: not configured.
    fn resolve_file() -> Result<Self, CredentialsError> {
        Err(CredentialsError::SourceNotConfigured {
            cloud: Self::cloud_id(),
            kind: CredentialSource::File,
            detail: "file credential source not implemented".to_string(),
        })
    }

    /// Resolve from instance metadata. Default: not configured.
    fn resolve_imds() -> Result<Self, CredentialsError> {
        Err(CredentialsError::SourceNotConfigured {
            cloud: Self::cloud_id(),
            kind: CredentialSource::InstanceMetadata,
            detail: "imds credential source not implemented".to_string(),
        })
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Return `$HOME` as a [`PathBuf`], if set. Used by all the file-based
/// credential loaders.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Which shared file a profile section is read from. The two AWS files spell
/// a named profile differently
/// (<https://docs.aws.amazon.com/cli/v1/userguide/cli-configure-files.html>):
/// the credentials file uses `[name]`, the config file uses `[profile name]`
/// (and `[default]` for the default profile).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileFile {
    /// `~/.aws/credentials`: `[name]`.
    Credentials,
    /// `~/.aws/config`: `[profile name]`, `[default]`.
    Config,
}

/// The section header text under which `file` keeps `profile`.
pub fn profile_section_name(file: ProfileFile, profile: &str) -> String {
    match (file, profile) {
        (ProfileFile::Config, "default") => "default".to_string(),
        (ProfileFile::Config, name) => format!("profile {name}"),
        (ProfileFile::Credentials, name) => name.to_string(),
    }
}

/// Read a profile's key-value section from `file`, applying that file's
/// section-naming rule ([`profile_section_name`]). Before this existed,
/// callers handed a bare profile name to [`read_ini_section`], which found
/// nothing in a config file whose sections are `[profile name]`.
pub fn read_profile_section(
    path: &std::path::Path,
    file: ProfileFile,
    profile: &str,
) -> Result<std::collections::BTreeMap<String, String>, CredentialsError> {
    let mut section = read_ini_section(path, &profile_section_name(file, profile))?;
    // The config file also accepts `[profile default]`.
    if section.is_empty() && file == ProfileFile::Config && profile == "default" {
        section = read_ini_section(path, "profile default")?;
    }
    Ok(section)
}

/// Read a key-value INI section (e.g. `~/.aws/credentials`'s `[default]`
/// or named profile) into a flat map. Only handles the subset of INI we
/// care about (no nested sections, no list values). `section` is the exact
/// header text with inner whitespace collapsed, so `[profile   dev]` is
/// `profile dev`; use [`read_profile_section`] to look up a profile.
pub fn read_ini_section(
    path: &std::path::Path,
    section: &str,
) -> Result<std::collections::BTreeMap<String, String>, CredentialsError> {
    let text = std::fs::read_to_string(path)?;
    let mut out = std::collections::BTreeMap::new();
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            in_section = name == section;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn credential_source_parse_accepts_aliases() {
        assert_eq!(
            CredentialSource::parse("env").unwrap(),
            CredentialSource::Env
        );
        assert_eq!(
            CredentialSource::parse("profile").unwrap(),
            CredentialSource::File
        );
        assert_eq!(
            CredentialSource::parse("imds").unwrap(),
            CredentialSource::InstanceMetadata
        );
        assert_eq!(
            CredentialSource::parse("iam").unwrap(),
            CredentialSource::InstanceMetadata
        );
        assert_eq!(
            CredentialSource::parse("managed-identity").unwrap(),
            CredentialSource::InstanceMetadata
        );
        assert_eq!(
            CredentialSource::parse("auto").unwrap(),
            CredentialSource::Auto
        );
    }

    #[test]
    fn credential_source_parse_rejects_unknown() {
        match CredentialSource::parse("foo") {
            Err(CredentialsError::UnknownSource(s)) => assert_eq!(s, "foo"),
            other => panic!("expected UnknownSource, got {:?}", other),
        }
    }

    #[test]
    fn read_ini_section_parses_default() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let mut f = std::fs::File::create(tmp.path()).unwrap();
        writeln!(
            f,
            "[default]\nkey_id = AKIA\nsecret = xxx\n[profile-a]\nkey_id = bbb"
        )
        .unwrap();
        let m = read_ini_section(tmp.path(), "default").unwrap();
        assert_eq!(m.get("key_id"), Some(&"AKIA".to_string()));
        assert_eq!(m.get("secret"), Some(&"xxx".to_string()));
        assert!(!m.contains_key("bbb"));
    }

    #[test]
    fn read_profile_section_applies_each_files_section_naming() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let credentials = dir.path().join("credentials");
        std::fs::write(
            &config,
            "[default]\nregion = eu-west-1\n[profile   dev]\nregion = sa-east-1\n[ops]\nregion = nowhere\n",
        )
        .unwrap();
        std::fs::write(&credentials, "[dev]\naws_access_key_id = AKIADEV\n").unwrap();
        let region = |file, name: &str, path: &std::path::Path| {
            read_profile_section(path, file, name).unwrap().get("region").cloned()
        };
        // The config file names a profile `[profile dev]`, never `[dev]`.
        assert_eq!(
            region(ProfileFile::Config, "dev", &config).as_deref(),
            Some("sa-east-1")
        );
        assert_eq!(
            region(ProfileFile::Config, "default", &config).as_deref(),
            Some("eu-west-1")
        );
        assert_eq!(region(ProfileFile::Config, "ops", &config), None);
        // The credentials file names it `[dev]`.
        let creds = read_profile_section(&credentials, ProfileFile::Credentials, "dev").unwrap();
        assert_eq!(
            creds.get("aws_access_key_id").map(String::as_str),
            Some("AKIADEV")
        );
        assert!(
            read_profile_section(&credentials, ProfileFile::Credentials, "profile dev")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn read_profile_section_accepts_profile_default_in_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::write(&config, "[profile default]\nregion = ap-south-1\n").unwrap();
        let section = read_profile_section(&config, ProfileFile::Config, "default").unwrap();
        assert_eq!(
            section.get("region").map(String::as_str),
            Some("ap-south-1")
        );
    }

    #[test]
    fn read_ini_section_handles_missing_section() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let mut f = std::fs::File::create(tmp.path()).unwrap();
        writeln!(f, "[default]\nk = v").unwrap();
        let m = read_ini_section(tmp.path(), "nope").unwrap();
        assert!(m.is_empty());
    }
}
