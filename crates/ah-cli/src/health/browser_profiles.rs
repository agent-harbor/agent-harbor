// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser profile health collection.
//!
//! Scans the agent browser profiles directory and reports which profiles exist
//! and which known chat services have login expectations configured.

use super::types::{BrowserProfileServiceStatus, BrowserProfileStatus, BrowserProfilesHealth};
use std::path::PathBuf;
use tracing::warn;

/// Known chat services and their expected origin domains.
const KNOWN_SERVICES: &[(&str, &str)] = &[
    ("ChatGPT", "https://chatgpt.com"),
    ("Claude", "https://claude.ai"),
    ("Gemini", "https://gemini.google.com"),
    ("Grok", "https://grok.com"),
];

/// Collect health status for all browser profiles.
pub fn collect_browser_profiles_health() -> BrowserProfilesHealth {
    let base_dir = match agent_browser_profiles::resolve_base_dir() {
        Ok(dir) => dir,
        Err(err) => {
            return BrowserProfilesHealth {
                base_dir: PathBuf::new(),
                profiles: Vec::new(),
                error: Some(format!("Failed to resolve base directory: {err}")),
            };
        }
    };

    if !base_dir.exists() {
        return BrowserProfilesHealth {
            base_dir,
            profiles: Vec::new(),
            error: None,
        };
    }

    let entries = match std::fs::read_dir(&base_dir) {
        Ok(entries) => entries,
        Err(err) => {
            return BrowserProfilesHealth {
                base_dir,
                profiles: Vec::new(),
                error: Some(format!("Failed to read profiles directory: {err}")),
            };
        }
    };

    let mut profiles = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                warn!("Failed to read directory entry: {err}");
                continue;
            }
        };

        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let profile_status = match agent_browser_profiles::load_profile(&path) {
            Ok(profile) => {
                let services = build_service_statuses(&profile.metadata);
                BrowserProfileStatus {
                    name: profile.name,
                    path: profile.path,
                    services,
                    error: None,
                }
            }
            Err(err) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                BrowserProfileStatus {
                    name,
                    path,
                    services: Vec::new(),
                    error: Some(err.to_string()),
                }
            }
        };

        profiles.push(profile_status);
    }

    // Sort profiles by name for deterministic output
    profiles.sort_by(|a, b| a.name.cmp(&b.name));

    BrowserProfilesHealth {
        base_dir,
        profiles,
        error: None,
    }
}

/// Build per-service authentication status from profile metadata.
///
/// Only includes services that the profile actually has login expectations for.
fn build_service_statuses(
    metadata: &agent_browser_profiles::ProfileMetadata,
) -> Vec<BrowserProfileServiceStatus> {
    KNOWN_SERVICES
        .iter()
        .filter_map(|(display_name, origin_str)| {
            let origin = url::Url::parse(origin_str).ok()?;

            // Check if any login expectation matches this origin
            let matching_expectation = metadata.login_expectations.iter().find(|expectation| {
                expectation
                    .origins
                    .iter()
                    .filter_map(|o| url::Url::parse(o).ok())
                    .any(|o| o.origin() == origin.origin())
            });

            // Only include services the profile targets
            let expectation = matching_expectation?;

            Some(BrowserProfileServiceStatus {
                service: display_name.to_string(),
                authenticated: true,
                username: expectation.username.clone(),
            })
        })
        .collect()
}
