// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform discovery and validation of agent browser profiles.
//!
//! This crate implements the minimal Agent Browser Profiles convention described in
//! `specs/Public/Agent-Browsers/Agent-Browser-Profiles.md`. It provides:
//! - Base directory resolution with environment variable overrides.
//! - Profile name validation and default profile handling.
//! - Metadata loading/parsing (schema v1) with validation of origins and usernames.
//! - Discovery helpers to locate profiles by login expectations (origin + username).

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use thiserror::Error;
use tracing::warn;
use url::Url;

/// Environment variable that overrides the base directory containing all profiles.
pub const ENV_BASE_DIR: &str = "AGENT_BROWSER_PROFILES_DIR";
/// Environment variable that overrides the default profile name.
pub const ENV_DEFAULT_PROFILE: &str = "AGENT_BROWSER_PROFILE";
/// Reserved default profile name used when callers do not specify one.
pub const DEFAULT_PROFILE_NAME: &str = "default";
/// Metadata file name stored inside each profile directory.
pub const METADATA_FILE_NAME: &str = "metadata.json";

const PROFILE_NAME_PATTERN: &str = r"^[a-z0-9][a-z0-9-_]{0,62}$";

#[derive(Debug, Error)]
/// Errors that can occur while resolving or loading agent browser profiles.
pub enum ProfileError {
    /// Provided profile name does not satisfy the slug rules.
    #[error("invalid profile name '{0}' (expected lowercase slug matching {PROFILE_NAME_PATTERN})")]
    InvalidProfileName(String),
    /// Base directory override was set but invalid (non-absolute or empty).
    #[error("invalid {ENV_BASE_DIR} value '{0}' (must be an absolute path)")]
    InvalidBaseDir(String),
    /// Requested profile directory does not exist.
    #[error("profile directory not found: {0}")]
    ProfileDirMissing(PathBuf),
    /// Metadata file is missing for a profile.
    #[error("metadata file missing at {0}")]
    MetadataMissing(PathBuf),
    /// I/O error while reading metadata file.
    #[error("failed to read metadata at {path}: {source}")]
    MetadataIo {
        /// Path where I/O failed.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// JSON parse error while deserializing metadata.
    #[error("failed to parse metadata at {path}: {source}")]
    MetadataParse {
        /// Path of the file that failed to parse.
        path: PathBuf,
        /// Underlying serde error.
        source: serde_json::Error,
    },
    /// Validation error for metadata.
    #[error("metadata validation failed at {path}: {reason}")]
    MetadataInvalid {
        /// Path of the invalid metadata file.
        path: PathBuf,
        /// Human-readable validation failure.
        reason: String,
    },
    /// Generic filesystem error surfaced during discovery.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// A single login expectation entry describing which origin(s) and username a profile satisfies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginExpectation {
    /// Allowed origins (scheme required). Example: `https://chatgpt.com`.
    pub origins: Vec<String>,
    /// Username expected to be logged in for these origins.
    pub username: String,
}

/// Parsed metadata stored in `<profile>/metadata.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileMetadata {
    /// Schema version (must be 1 for this implementation).
    pub schema_version: u8,
    /// Redundant profile name stored for human inspection.
    pub profile_name: String,
    /// Optional human-readable description.
    pub description: Option<String>,
    /// Creation timestamp (RFC3339).
    pub created_at: DateTime<Utc>,
    /// Last update timestamp (RFC3339).
    pub updated_at: DateTime<Utc>,
    /// Application and version that created this profile (e.g., ["app", "v1.2.3"]).
    pub created_by: Vec<String>,
    /// Login expectations used for discovery.
    #[serde(default)]
    pub login_expectations: Vec<LoginExpectation>,
}

impl ProfileMetadata {
    /// Validate the metadata structure against the v1 schema and naming rules.
    pub fn validate(&self, path: impl AsRef<Path>) -> Result<(), ProfileError> {
        if self.schema_version != 1 {
            return Err(ProfileError::MetadataInvalid {
                path: path.as_ref().to_path_buf(),
                reason: "unsupported schemaVersion (expected 1)".into(),
            });
        }

        validate_profile_name(&self.profile_name).map_err(|err| ProfileError::MetadataInvalid {
            path: path.as_ref().to_path_buf(),
            reason: err.to_string(),
        })?;

        for (idx, expectation) in self.login_expectations.iter().enumerate() {
            if expectation.origins.is_empty() {
                return Err(ProfileError::MetadataInvalid {
                    path: path.as_ref().to_path_buf(),
                    reason: format!("loginExpectations[{idx}].origins must not be empty"),
                });
            }

            for origin in &expectation.origins {
                Url::parse(origin).map_err(|parse_err| ProfileError::MetadataInvalid {
                    path: path.as_ref().to_path_buf(),
                    reason: format!(
                        "loginExpectations[{idx}].origins contains invalid URL '{origin}': {parse_err}"
                    ),
                })?;
            }

            if expectation.username.trim().is_empty() {
                return Err(ProfileError::MetadataInvalid {
                    path: path.as_ref().to_path_buf(),
                    reason: format!("loginExpectations[{idx}].username must not be empty"),
                });
            }
        }

        Ok(())
    }

    /// Return true if this metadata declares a login expectation matching the origin (and optional username).
    pub fn matches_login(&self, origin: &Url, username: Option<&str>) -> bool {
        self.login_expectations.iter().any(|expectation| {
            let username_matches =
                username.map(|needle| needle == expectation.username).unwrap_or(true);

            username_matches
                && expectation
                    .origins
                    .iter()
                    .filter_map(|entry| Url::parse(entry).ok())
                    .any(|entry| origin.origin() == entry.origin())
        })
    }
}

/// A discovered profile with its resolved path and parsed metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredProfile {
    /// Profile name (validated).
    pub name: String,
    /// Absolute path to the profile directory.
    pub path: PathBuf,
    /// Parsed metadata.
    pub metadata: ProfileMetadata,
}

/// Validate a profile name against the slug pattern and reserved keywords.
pub fn validate_profile_name(name: &str) -> Result<(), ProfileError> {
    if name == DEFAULT_PROFILE_NAME {
        return Ok(());
    }

    let re = Regex::new(PROFILE_NAME_PATTERN).expect("regex is valid");
    if !re.is_match(name) {
        return Err(ProfileError::InvalidProfileName(name.to_owned()));
    }

    Ok(())
}

/// Resolve the base directory containing all profiles, honoring environment overrides.
pub fn resolve_base_dir() -> Result<PathBuf, ProfileError> {
    if let Some(override_path) = env::var_os(ENV_BASE_DIR) {
        let path = PathBuf::from(override_path);
        if path.is_absolute() {
            return Ok(path);
        }

        return Err(ProfileError::InvalidBaseDir(
            path.to_string_lossy().to_string(),
        ));
    }

    default_base_dir()
}

fn default_base_dir() -> Result<PathBuf, ProfileError> {
    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| ProfileError::InvalidBaseDir("HOME not set".into()))?;
        Ok(home.join("Library/Application Support/agent-browser-profiles"))
    }

    #[cfg(target_os = "windows")]
    {
        let appdata = env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| ProfileError::InvalidBaseDir("APPDATA not set".into()))?;
        Ok(appdata.join("agent-browser-profiles"))
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = env::var_os("XDG_DATA_HOME") {
            Ok(PathBuf::from(xdg).join("agent-browser-profiles"))
        } else {
            let home = env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or_else(|| ProfileError::InvalidBaseDir("HOME not set".into()))?;
            Ok(home.join(".local/share/agent-browser-profiles"))
        }
    }

    // Fallback for other Unix targets.
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| ProfileError::InvalidBaseDir("HOME not set".into()))?;
        Ok(home.join(".local/share/agent-browser-profiles"))
    }
}

/// Resolve the profile name using caller input, environment override, or the reserved default.
pub fn resolve_profile_name(input: Option<&str>) -> Result<String, ProfileError> {
    if let Some(name) = input {
        validate_profile_name(name)?;
        return Ok(name.to_owned());
    }

    if let Some(env_name) = env::var_os(ENV_DEFAULT_PROFILE) {
        let name_str = env_name.to_string_lossy().to_string();
        validate_profile_name(&name_str)?;
        return Ok(name_str);
    }

    Ok(DEFAULT_PROFILE_NAME.to_owned())
}

/// Resolve the absolute path to a profile directory (does not create it).
pub fn resolve_profile_dir(name: Option<&str>) -> Result<PathBuf, ProfileError> {
    let profile_name = resolve_profile_name(name)?;
    let base = resolve_base_dir()?;
    Ok(base.join(&profile_name))
}

/// Load and validate metadata from a profile directory.
pub fn load_profile(profile_dir: impl AsRef<Path>) -> Result<DiscoveredProfile, ProfileError> {
    let dir = profile_dir.as_ref();
    if !dir.is_dir() {
        return Err(ProfileError::ProfileDirMissing(dir.to_path_buf()));
    }

    let metadata_path = dir.join(METADATA_FILE_NAME);
    let metadata = load_metadata(&metadata_path)?;
    Ok(DiscoveredProfile {
        name: metadata.profile_name.clone(),
        path: dir.to_path_buf(),
        metadata,
    })
}

/// Discover profiles whose login expectations match the provided origin (and optional username).
pub fn discover_profiles(
    origin: &Url,
    username: Option<&str>,
) -> Result<Vec<DiscoveredProfile>, ProfileError> {
    let base_dir = resolve_base_dir()?;
    let mut matches = Vec::new();

    if !base_dir.exists() {
        // Nothing to discover yet; return empty set rather than error.
        return Ok(matches);
    }

    for entry in fs::read_dir(&base_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }

        let profile_dir = entry.path();
        let metadata_path = profile_dir.join(METADATA_FILE_NAME);
        match load_metadata(&metadata_path) {
            Ok(metadata) => {
                if metadata.matches_login(origin, username) {
                    matches.push(DiscoveredProfile {
                        name: metadata.profile_name.clone(),
                        path: profile_dir.clone(),
                        metadata,
                    });
                }
            }
            Err(err) => {
                // Invalid metadata should not prevent discovery of other profiles.
                warn!("Skipping profile at {}: {}", profile_dir.display(), err);
            }
        }
    }

    Ok(matches)
}

fn load_metadata(path: impl AsRef<Path>) -> Result<ProfileMetadata, ProfileError> {
    let path = path.as_ref();
    if !path.exists() {
        return Err(ProfileError::MetadataMissing(path.to_path_buf()));
    }

    let mut file = fs::File::open(path).map_err(|source| ProfileError::MetadataIo {
        path: path.to_path_buf(),
        source,
    })?;

    let mut contents = String::new();
    file.read_to_string(&mut contents).map_err(|source| ProfileError::MetadataIo {
        path: path.to_path_buf(),
        source,
    })?;

    let metadata: ProfileMetadata =
        serde_json::from_str(&contents).map_err(|source| ProfileError::MetadataParse {
            path: path.to_path_buf(),
            source,
        })?;

    metadata.validate(path)?;
    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;

    struct EnvGuard {
        previous: Vec<(String, Option<String>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&str, Option<&str>)]) -> Self {
            let mut previous = Vec::with_capacity(vars.len());
            for (key, value) in vars {
                previous.push((key.to_string(), env::var(key).ok()));
                match value {
                    Some(val) => env::set_var(key, val),
                    None => env::remove_var(key),
                }
            }
            Self { previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.previous.drain(..) {
                match value {
                    Some(v) => env::set_var(&key, v),
                    None => env::remove_var(&key),
                }
            }
        }
    }

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path = env::temp_dir().join(format!(
            "agent-browser-profiles-{test_name}-{timestamp}.log"
        ));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    fn sample_metadata(name: &str, origin: &str, username: &str) -> ProfileMetadata {
        ProfileMetadata {
            schema_version: 1,
            profile_name: name.to_string(),
            description: Some("Sample profile".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["test-suite".to_string(), "v0".to_string()],
            login_expectations: vec![LoginExpectation {
                origins: vec![origin.to_string()],
                username: username.to_string(),
            }],
        }
    }

    fn write_profile(dir: &Path, metadata: &ProfileMetadata) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(METADATA_FILE_NAME);
        fs::write(&path, serde_json::to_string_pretty(metadata).unwrap()).unwrap();
        path
    }

    /// Verifies that AH_BROWSER_PROFILES_BASE_DIR env var overrides default base dir.
    #[test]
    fn env_override_base_dir_is_used_when_absolute() {
        let _log_path = write_log("env_override_base_dir_is_used_when_absolute");
        let temp = TempDir::new().unwrap();
        let custom = temp.path().join("profiles-root");
        fs::create_dir_all(&custom).unwrap();
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, Some(custom.to_str().unwrap()))]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, custom);
    }

    /// Verifies that relative paths in AH_BROWSER_PROFILES_BASE_DIR are rejected.
    #[test]
    fn relative_env_override_is_rejected() {
        let _log_path = write_log("relative_env_override_is_rejected");
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, Some("relative/path"))]);

        let err = resolve_base_dir().unwrap_err();
        assert!(matches!(err, ProfileError::InvalidBaseDir(_)));
    }

    /// Verifies that Linux defaults to XDG_DATA_HOME for base directory.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_defaults_to_xdg_data_home() {
        let _log_path = write_log("linux_defaults_to_xdg_data_home");
        let temp = TempDir::new().unwrap();
        let xdg = temp.path().join("xdg-data");
        fs::create_dir_all(&xdg).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, None),
            ("XDG_DATA_HOME", Some(xdg.to_str().unwrap())),
            ("HOME", Some(temp.path().to_str().unwrap())),
        ]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, xdg.join("agent-browser-profiles"));
    }

    /// Verifies that macOS defaults to ~/Library/Application Support for base directory.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_defaults_to_library_application_support() {
        let _log_path = write_log("macos_defaults_to_library_application_support");
        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, None), ("HOME", Some(home.to_str().unwrap()))]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(
            resolved,
            home.join("Library/Application Support/agent-browser-profiles")
        );
    }

    /// Verifies that Windows defaults to %APPDATA% for base directory.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_defaults_to_appdata() {
        let _log_path = write_log("windows_defaults_to_appdata");
        let temp = TempDir::new().unwrap();
        let appdata = temp.path().join("AppData");
        fs::create_dir_all(&appdata).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, None),
            ("APPDATA", Some(appdata.to_str().unwrap())),
        ]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, appdata.join("agent-browser-profiles"));
    }

    /// Verifies that profile names must be lowercase slugs without spaces.
    #[test]
    fn profile_name_validation_enforces_slug_rules() {
        let _log_path = write_log("profile_name_validation_enforces_slug_rules");
        assert!(validate_profile_name("default").is_ok());
        assert!(validate_profile_name("profile-1").is_ok());
        assert!(validate_profile_name("UPPER").is_err());
        assert!(validate_profile_name("has space").is_err());
    }

    /// Verifies that AH_DEFAULT_PROFILE env var overrides default profile name.
    #[test]
    fn resolve_profile_name_prefers_env_override() {
        let _log_path = write_log("resolve_profile_name_prefers_env_override");
        let _guard = EnvGuard::set(&[(ENV_DEFAULT_PROFILE, Some("custom-profile"))]);

        let name = resolve_profile_name(None).unwrap();
        assert_eq!(name, "custom-profile");
    }

    /// Verifies that profile directory is base_dir joined with profile name.
    #[test]
    fn resolve_profile_dir_combines_base_and_name() {
        let _log_path = write_log("resolve_profile_dir_combines_base_and_name");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles-root");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, Some(base.to_str().unwrap()))]);

        let dir = resolve_profile_dir(Some("my-profile")).unwrap();
        assert_eq!(dir, base.join("my-profile"));
    }

    /// Verifies that profile name defaults to DEFAULT_PROFILE_NAME when unset.
    #[test]
    fn resolve_profile_name_defaults_to_reserved() {
        let _log_path = write_log("resolve_profile_name_defaults_to_reserved");
        let _guard = EnvGuard::set(&[(ENV_DEFAULT_PROFILE, None)]);

        let name = resolve_profile_name(None).unwrap();
        assert_eq!(name, DEFAULT_PROFILE_NAME);
    }

    /// Verifies that Linux falls back to ~/.local/share when XDG_DATA_HOME is unset.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_defaults_to_home_when_xdg_missing() {
        let _log_path = write_log("linux_defaults_to_home_when_xdg_missing");
        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, None),
            ("XDG_DATA_HOME", None),
            ("HOME", Some(home.to_str().unwrap())),
        ]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, home.join(".local/share/agent-browser-profiles"));
    }

    /// Verifies that metadata validation rejects invalid origin URLs.
    #[test]
    fn metadata_validation_rejects_bad_origin() {
        let _log_path = write_log("metadata_validation_rejects_bad_origin");
        let meta = sample_metadata("default", "not-a-url", "alice@example.com");
        let path = PathBuf::from("/tmp/invalid/metadata.json");
        let err = meta.validate(&path).unwrap_err();
        match err {
            ProfileError::MetadataInvalid { reason, .. } => {
                assert!(reason.contains("invalid URL"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    /// Verifies that profile discovery filters by origin URL and username.
    #[test]
    fn discovery_matches_profile_by_origin_and_username() {
        let _log_path = write_log("discovery_matches_profile_by_origin_and_username");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        let profile_a_dir = base.join("primary");
        let profile_b_dir = base.join("secondary");

        write_profile(
            &profile_a_dir,
            &sample_metadata("primary", "https://chatgpt.com", "alice@example.com"),
        );
        write_profile(
            &profile_b_dir,
            &sample_metadata("secondary", "https://chatgpt.com", "bob@example.com"),
        );

        let origin = Url::parse("https://chatgpt.com").unwrap();
        let matches = discover_profiles(&origin, Some("alice@example.com")).unwrap();

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "primary");
    }

    /// Verifies that load_profile reads metadata.json and validates content.
    #[test]
    fn load_profile_reads_and_validates_metadata() {
        let _log_path = write_log("load_profile_reads_and_validates_metadata");
        let temp = TempDir::new().unwrap();
        let profile_dir = temp.path().join("default");
        let metadata = sample_metadata("default", "https://chatgpt.com", "alice@example.com");
        write_profile(&profile_dir, &metadata);

        let loaded = load_profile(&profile_dir).unwrap();
        assert_eq!(loaded.name, "default");
        assert_eq!(loaded.metadata.profile_name, "default");
    }
}
