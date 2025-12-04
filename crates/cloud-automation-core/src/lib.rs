// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core primitives shared by cloud automation workers and provider adapters.
//!
//! M0 scope: safe wrappers around agent browser profile discovery and selection.
//! Later milestones (M1+) will extend this crate with browser/session lifecycles,
//! streaming, and provider-neutral automation state.

use agent_browser_profiles::{
    DiscoveredProfile, ProfileError, discover_profiles, load_profile, resolve_profile_dir,
};
use thiserror::Error;
use url::Url;

/// Errors surfaced by cloud automation core utilities.
#[derive(Debug, Error)]
pub enum AutomationError {
    /// Error while resolving or loading an agent browser profile.
    #[error("profile resolution failed: {0}")]
    Profile(#[from] ProfileError),
    /// Origin provided by caller was invalid.
    #[error("invalid origin URL: {0}")]
    InvalidOrigin(url::ParseError),
}

/// Selector for a profile based on desired login expectations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSelector {
    /// Target origin (scheme + host) the worker should be authenticated against.
    pub origin: Url,
    /// Optional username hint to disambiguate multiple profiles for the same origin.
    pub username: Option<String>,
}

impl LoginSelector {
    /// Build a selector from raw strings, validating the origin eagerly.
    pub fn new(origin: &str, username: Option<&str>) -> Result<Self, AutomationError> {
        let parsed = Url::parse(origin).map_err(AutomationError::InvalidOrigin)?;
        Ok(Self {
            origin: parsed,
            username: username.map(|s| s.to_string()),
        })
    }
}

/// Resolve an explicit profile name to its on-disk representation.
pub fn load_named_profile(name: Option<&str>) -> Result<DiscoveredProfile, AutomationError> {
    let dir = resolve_profile_dir(name)?;
    load_profile(dir).map_err(AutomationError::from)
}

/// Discover profiles matching the desired login selector (origin + optional username).
pub fn discover_matching_profiles(
    selector: &LoginSelector,
) -> Result<Vec<DiscoveredProfile>, AutomationError> {
    let username = selector.username.as_deref();
    let matches = discover_profiles(&selector.origin, username)?;
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_browser_profiles::{LoginExpectation, METADATA_FILE_NAME, ProfileMetadata};
    use chrono::Utc;
    use std::fs;
    use std::fs::File;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct EnvGuard {
        base_dir: Option<String>,
        default_profile: Option<String>,
    }

    impl EnvGuard {
        fn set(base_dir: Option<&str>, default_profile: Option<&str>) -> Self {
            let prev_base = std::env::var(agent_browser_profiles::ENV_BASE_DIR).ok();
            let prev_default = std::env::var(agent_browser_profiles::ENV_DEFAULT_PROFILE).ok();

            match base_dir {
                Some(path) => std::env::set_var(agent_browser_profiles::ENV_BASE_DIR, path),
                None => std::env::remove_var(agent_browser_profiles::ENV_BASE_DIR),
            }

            match default_profile {
                Some(name) => std::env::set_var(agent_browser_profiles::ENV_DEFAULT_PROFILE, name),
                None => std::env::remove_var(agent_browser_profiles::ENV_DEFAULT_PROFILE),
            }

            Self {
                base_dir: prev_base,
                default_profile: prev_default,
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.base_dir.take() {
                Some(val) => std::env::set_var(agent_browser_profiles::ENV_BASE_DIR, val),
                None => std::env::remove_var(agent_browser_profiles::ENV_BASE_DIR),
            }

            match self.default_profile.take() {
                Some(val) => std::env::set_var(agent_browser_profiles::ENV_DEFAULT_PROFILE, val),
                None => std::env::remove_var(agent_browser_profiles::ENV_DEFAULT_PROFILE),
            }
        }
    }

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path =
            std::env::temp_dir().join(format!("cloud-automation-core-{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    fn sample_metadata(name: &str, origin: &str, username: &str) -> ProfileMetadata {
        ProfileMetadata {
            schema_version: 1,
            profile_name: name.to_string(),
            description: Some("Sample".into()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["cloud-automation-core-tests".into()],
            login_expectations: vec![LoginExpectation {
                origins: vec![origin.to_string()],
                username: username.to_string(),
            }],
        }
    }

    fn write_profile(dir: &PathBuf, metadata: &ProfileMetadata) {
        fs::create_dir_all(dir).unwrap();
        let metadata_path = dir.join(METADATA_FILE_NAME);
        fs::write(
            &metadata_path,
            serde_json::to_string_pretty(metadata).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn selector_rejects_invalid_origin() {
        let _log_path = write_log("selector_rejects_invalid_origin");
        let err = LoginSelector::new("not a url", None).unwrap_err();
        assert!(matches!(err, AutomationError::InvalidOrigin(_)));
    }

    #[test]
    fn discover_profiles_delegates_to_agent_profiles() {
        let _log_path = write_log("discover_profiles_delegates_to_agent_profiles");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let target_dir = base.join("primary");
        write_profile(
            &target_dir,
            &sample_metadata("primary", "https://chatgpt.com", "alice@example.com"),
        );

        let selector =
            LoginSelector::new("https://chatgpt.com", Some("alice@example.com")).unwrap();
        let matches = discover_matching_profiles(&selector).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "primary");
    }

    #[test]
    fn load_named_profile_reads_metadata() {
        let _log_path = write_log("load_named_profile_reads_metadata");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let profile_dir = base.join("default");
        write_profile(
            &profile_dir,
            &sample_metadata("default", "https://chatgpt.com", "alice@example.com"),
        );

        let loaded = load_named_profile(Some("default")).unwrap();
        assert_eq!(loaded.name, "default");
    }
}
