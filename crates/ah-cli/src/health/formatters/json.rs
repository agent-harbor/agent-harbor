// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! JSON formatter for structured output

use super::HealthFormatter;
use crate::health::types::{
    AgentHealthStatus, DatabaseHealthStatus, FsSnapshotHealthStatus, ShellInfo,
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
        fs_snapshot: Option<&FsSnapshotHealthStatus>,
        database: Option<&DatabaseHealthStatus>,
        with_credentials: bool,
    ) -> JsonValue {
        let mut report = serde_json::Map::new();

        // Add each agent directly at the top level as per spec
        for agent in agents {
            let agent_key = agent.name.to_lowercase().replace(" ", "_");
            report.insert(agent_key, self.format_agent_json(agent, with_credentials));
        }

        // Add FS snapshot status if available
        if let Some(fs_status) = fs_snapshot {
            report.insert(
                "fs_snapshot".to_string(),
                self.format_fs_snapshot_json(fs_status),
            );
        }

        // Add database status if available
        if let Some(db_status) = database {
            report.insert("database".to_string(), self.format_database_json(db_status));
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

        // Add error if present
        if let Some(error) = &status.error {
            fs_json["error"] = JsonValue::String(error.clone());
        }

        fs_json
    }

    /// Format database status as JSON
    fn format_database_json(&self, status: &DatabaseHealthStatus) -> JsonValue {
        let mut db_json = serde_json::json!({
            "healthy": status.healthy,
            "backend": status.backend,
            "location": status.location,
            "exists": status.exists,
            "valid": status.valid,
            "expected_schema_version": status.expected_schema_version,
            "has_pending_migrations": status.has_pending_migrations,
        });

        // Add schema version if available
        if let Some(version) = status.schema_version {
            db_json["schema_version"] = JsonValue::Number(version.into());
        }

        // Add pending migrations count if there are pending migrations
        if let Some(count) = status.pending_migrations_count {
            db_json["pending_migrations_count"] = JsonValue::Number(count.into());
        }

        // Add latency if available
        if let Some(latency) = status.latency_ms {
            db_json["latency_ms"] = JsonValue::Number(latency.into());
        }

        // Add pool stats if available
        if let Some(pool) = &status.pool_stats {
            db_json["pool_stats"] = serde_json::json!({
                "pool_size": pool.pool_size,
                "idle_connections": pool.idle_connections,
            });
        }

        // Add error if present
        if let Some(error) = &status.error {
            db_json["error"] = JsonValue::String(error.clone());
        }

        // Add notes if any
        if !status.notes.is_empty() {
            db_json["notes"] = JsonValue::Array(
                status.notes.iter().map(|note| JsonValue::String(note.clone())).collect(),
            );
        }

        // Add status level for programmatic use
        db_json["status_level"] = JsonValue::String(status.status_level().as_str().to_string());

        db_json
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

    fn format_database_status(&self, status: &DatabaseHealthStatus) -> String {
        serde_json::to_string_pretty(&self.format_database_json(status))
            .unwrap_or_else(|_| "{}".to_string())
    }
}
