// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! JSON formatter for structured output

use super::HealthFormatter;
use crate::health::types::{
    AgentHealthStatus, BrowserProfilesHealth, FsSnapshotHealthStatus, ShellInfo,
    TerminalEnvironmentInfo,
};
use serde_json::Value as JsonValue;
use std::collections::HashMap;

/// JSON formatter for structured output
pub struct JsonFormatter;

impl JsonFormatter {
    /// Format full health report as JSON
    #[allow(clippy::too_many_arguments)]
    pub fn format_full_report(
        &self,
        shell: Option<&ShellInfo>,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
        agents: &[AgentHealthStatus],
        browser_profiles: Option<&BrowserProfilesHealth>,
        fs_snapshot: Option<&FsSnapshotHealthStatus>,
        with_credentials: bool,
    ) -> JsonValue {
        let mut report = serde_json::Map::new();

        // Add each agent directly at the top level as per spec
        for agent in agents {
            let agent_key = agent.name.to_lowercase().replace(" ", "_");
            report.insert(agent_key, self.format_agent_json(agent, with_credentials));
        }

        // Add browser profiles status if available
        if let Some(bp_health) = browser_profiles {
            report.insert(
                "browser_profiles".to_string(),
                self.format_browser_profiles_json(bp_health),
            );
        }

        // Add FS snapshot status if available
        if let Some(fs_status) = fs_snapshot {
            report.insert(
                "fs_snapshot".to_string(),
                self.format_fs_snapshot_json(fs_status),
            );
        }

        // Also include terminal environment info (not specified in spec but useful)
        let mut multiplexer_info = serde_json::Map::new();
        for (name, status) in multiplexers {
            // Parse status string - it can be "available:version" or just "available"
            let (base_status, version) = if let Some(colon_pos) = status.find(':') {
                (&status[..colon_pos], Some(&status[colon_pos + 1..]))
            } else {
                (status.as_str(), None)
            };

            let mut mux_status = serde_json::Map::new();
            mux_status.insert(
                "status".to_string(),
                JsonValue::String(base_status.to_string()),
            );
            if let Some(ver) = version {
                mux_status.insert("version".to_string(), JsonValue::String(ver.to_string()));
            }
            multiplexer_info.insert(name.clone(), JsonValue::Object(mux_status));
        }

        let mut terminal_environment = serde_json::Map::new();
        if let Some(shell_info) = shell {
            terminal_environment.insert(
                "current_shell".to_string(),
                serde_json::json!({
                    "name": shell_info.name,
                    "path": shell_info.path,
                    "detected_via": shell_info.detected_via,
                }),
            );
        }

        // Convert environments to structured format for JSON
        let env_json: Vec<JsonValue> = environments
            .iter()
            .map(|env| {
                serde_json::json!({
                    "name": env.name,
                    "version": env.version,
                    "compatibility": env.compatibility
                })
            })
            .collect();

        terminal_environment.insert(
            "detected_environments".to_string(),
            JsonValue::Array(env_json),
        );
        terminal_environment.insert(
            "multiplexer_availability".to_string(),
            JsonValue::Object(multiplexer_info),
        );

        report.insert(
            "terminal_environment".to_string(),
            JsonValue::Object(terminal_environment),
        );

        JsonValue::Object(report)
    }

    /// Format a single agent as JSON
    fn format_agent_json(&self, status: &AgentHealthStatus, with_credentials: bool) -> JsonValue {
        let mut agent_json = serde_json::json!({
            "present": status.available,
            "authenticated": status.authenticated,
        });

        if let Some(version) = &status.version {
            agent_json["version"] = JsonValue::String(version.clone());
        }

        // Create details object for additional information
        let mut details = serde_json::Map::new();
        details.insert(
            "status_level".to_string(),
            JsonValue::String(status.status_level().as_str().to_string()),
        );

        if let Some(auth_method) = &status.auth_method {
            details.insert(
                "auth_method".to_string(),
                JsonValue::String(auth_method.clone()),
            );
        }

        if let Some(auth_source) = &status.auth_source {
            if with_credentials {
                // When --with-credentials is used, include the actual token/source as per spec
                agent_json["token"] = JsonValue::String(auth_source.clone());
                details.insert(
                    "auth_source".to_string(),
                    JsonValue::String(auth_source.clone()),
                );
            } else {
                details.insert("auth_source_available".to_string(), JsonValue::Bool(true));
            }
        }

        if let Some(error) = &status.error {
            details.insert("error".to_string(), JsonValue::String(error.clone()));
        }

        if status.timed_out {
            details.insert("timed_out".to_string(), JsonValue::Bool(true));
        }

        if !status.notes.is_empty() {
            details.insert(
                "notes".to_string(),
                JsonValue::Array(
                    status.notes.iter().map(|note| JsonValue::String(note.clone())).collect(),
                ),
            );
        }

        if !status.metadata.is_empty() {
            let metadata_json: serde_json::Map<String, JsonValue> = status
                .metadata
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect();
            details.insert("metadata".to_string(), JsonValue::Object(metadata_json));
        }

        agent_json["details"] = JsonValue::Object(details);
        agent_json
    }

    /// Format FS snapshot status as JSON
    fn format_fs_snapshot_json(&self, status: &FsSnapshotHealthStatus) -> JsonValue {
        let mut fs_json = serde_json::json!({
            "path": status.path,
            "provider": status.provider,
            "healthy": status.healthy,
        });

        if let Some(mount_point) = &status.mount_point {
            fs_json["mount_point"] = JsonValue::String(mount_point.clone());
        }

        if let Some(fs_type) = &status.filesystem_type {
            fs_json["filesystem_type"] = JsonValue::String(fs_type.clone());
        }

        // Add capabilities
        fs_json["capabilities"] = serde_json::json!({
            "score": status.score,
            "supports_cow_overlay": status.supports_cow_overlay,
        });

        // Add provider_data if not empty
        if !status.provider_data.is_empty() {
            let provider_data_json: serde_json::Map<String, JsonValue> = status
                .provider_data
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect();
            fs_json["provider_data"] = JsonValue::Object(provider_data_json);
        }

        // Add detection notes if any
        if !status.detection_notes.is_empty() {
            fs_json["detection_notes"] = JsonValue::Array(
                status
                    .detection_notes
                    .iter()
                    .map(|note| JsonValue::String(note.clone()))
                    .collect(),
            );
        }

        // Providers probed but not selected, with the notes explaining why
        if !status.other_providers.is_empty() {
            fs_json["other_providers"] = JsonValue::Array(
                status
                    .other_providers
                    .iter()
                    .map(|other| {
                        serde_json::json!({
                            "provider": other.provider,
                            "score": other.score,
                            "supports_cow_overlay": other.supports_cow_overlay,
                            "notes": other.notes,
                        })
                    })
                    .collect(),
            );
        }

        // Add error if present
        if let Some(error) = &status.error {
            fs_json["error"] = JsonValue::String(error.clone());
        }

        fs_json
    }

    /// Format browser profiles health as JSON
    fn format_browser_profiles_json(&self, health: &BrowserProfilesHealth) -> JsonValue {
        let mut bp_json = serde_json::Map::new();

        bp_json.insert(
            "base_dir".to_string(),
            JsonValue::String(health.base_dir.display().to_string()),
        );

        if let Some(error) = &health.error {
            bp_json.insert("error".to_string(), JsonValue::String(error.clone()));
        }

        let profiles_json: Vec<JsonValue> = health
            .profiles
            .iter()
            .map(|profile| {
                let mut p = serde_json::Map::new();
                p.insert("name".to_string(), JsonValue::String(profile.name.clone()));
                p.insert(
                    "path".to_string(),
                    JsonValue::String(profile.path.display().to_string()),
                );

                if let Some(error) = &profile.error {
                    p.insert("error".to_string(), JsonValue::String(error.clone()));
                }

                let mut services = serde_json::Map::new();
                for svc in &profile.services {
                    let key = svc.service.to_lowercase();
                    let mut svc_json = serde_json::Map::new();
                    svc_json.insert(
                        "authenticated".to_string(),
                        JsonValue::Bool(svc.authenticated),
                    );
                    svc_json.insert(
                        "cookie_status".to_string(),
                        JsonValue::String(svc.cookie_status.to_string()),
                    );
                    if let Some(username) = &svc.username {
                        svc_json
                            .insert("username".to_string(), JsonValue::String(username.clone()));
                    }
                    services.insert(key, JsonValue::Object(svc_json));
                }
                p.insert("services".to_string(), JsonValue::Object(services));

                JsonValue::Object(p)
            })
            .collect();

        bp_json.insert("profiles".to_string(), JsonValue::Array(profiles_json));

        JsonValue::Object(bp_json)
    }
}

impl HealthFormatter for JsonFormatter {
    fn format_agent_status(&self, status: &AgentHealthStatus, with_credentials: bool) -> String {
        serde_json::to_string_pretty(&self.format_agent_json(status, with_credentials))
            .unwrap_or_else(|_| "{}".to_string())
    }

    fn format_agents_summary(
        &self,
        agents: &[AgentHealthStatus],
        with_credentials: bool,
    ) -> String {
        let agents_json: Vec<JsonValue> =
            agents.iter().map(|a| self.format_agent_json(a, with_credentials)).collect();
        serde_json::to_string_pretty(&agents_json).unwrap_or_else(|_| "[]".to_string())
    }

    fn format_terminal_info(
        &self,
        shell: Option<&ShellInfo>,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
    ) -> String {
        let json = serde_json::json!({
            "shell": shell.map(|info| serde_json::json!({
                "name": info.name,
                "path": info.path,
                "detected_via": info.detected_via,
            })),
            "environments": environments,
            "multiplexers": multiplexers,
        });
        serde_json::to_string_pretty(&json).unwrap_or_else(|_| "{}".to_string())
    }

    fn format_fs_snapshot_status(&self, status: &FsSnapshotHealthStatus) -> String {
        serde_json::to_string_pretty(&self.format_fs_snapshot_json(status))
            .unwrap_or_else(|_| "{}".to_string())
    }

    fn format_browser_profiles(&self, health: &BrowserProfilesHealth) -> String {
        serde_json::to_string_pretty(&self.format_browser_profiles_json(health))
            .unwrap_or_else(|_| "{}".to_string())
    }
}
