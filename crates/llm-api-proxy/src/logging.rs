// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request/response logging with runtime-configurable settings.
//!
//! Extracted from `scenario::mod.rs` to be shared across all proxy modes
//! (live, scenario, backend-routed). Configuration can be changed at runtime
//! via the `/_admin/logging` control API.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::converters::ApiFormat;
use crate::proxy::{ProxyRequest, ProxyResponse};

/// Runtime-mutable logging configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// Master switch — when false, nothing is logged.
    pub enabled: bool,

    /// Where to write log entries.
    /// Supports template variables: `{scenario}`, `{key}`.
    /// Special value `"stdout"` writes to stdout.
    /// `None` means logging is disabled (same as `enabled: false`).
    pub log_path: Option<String>,

    /// Include request headers in log entries.
    pub log_headers: bool,

    /// Include request body in log entries.
    pub log_body: bool,

    /// Include responses in log entries.
    pub log_responses: bool,

    /// Emit compact JSON instead of pretty-printed.
    pub minimize: bool,

    /// Optional model name filter — when non-empty, only log requests
    /// whose `model` field matches one of these patterns.
    #[serde(default)]
    pub model_filter: Vec<String>,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            log_path: None,
            log_headers: true,
            log_body: true,
            log_responses: false,
            minimize: false,
            model_filter: Vec::new(),
        }
    }
}

/// Shared, runtime-configurable request logger.
pub struct RequestLogger {
    config: Arc<RwLock<LoggingConfig>>,
}

impl RequestLogger {
    /// Create a new logger with the given initial configuration.
    pub fn new(config: LoggingConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
        }
    }

    /// Get a clone of the inner `Arc<RwLock<LoggingConfig>>` for sharing.
    pub fn config_handle(&self) -> Arc<RwLock<LoggingConfig>> {
        self.config.clone()
    }

    /// Read current configuration snapshot.
    pub async fn config(&self) -> LoggingConfig {
        self.config.read().await.clone()
    }

    /// Replace the entire logging configuration.
    pub async fn set_config(&self, new_config: LoggingConfig) {
        *self.config.write().await = new_config;
    }

    /// Log an incoming request.
    pub async fn log_request(&self, request: &ProxyRequest, context: &LogContext) {
        let cfg = self.config.read().await.clone();
        if !cfg.enabled {
            return;
        }
        let log_path = match &cfg.log_path {
            Some(p) if p != "none" => p.clone(),
            _ => return,
        };
        if !cfg.log_headers && !cfg.log_body {
            return;
        }
        if !self.matches_model_filter(request, &cfg) {
            return;
        }

        let resolved_path = Self::resolve_path(&log_path, context);

        let mut entry = JsonMap::new();
        entry.insert("timestamp".into(), json!(Utc::now().to_rfc3339()));
        entry.insert("type".into(), json!("request"));
        entry.insert("method".into(), json!("POST"));
        entry.insert("path".into(), json!(api_path(request.client_format)));
        entry.insert("request_id".into(), json!(request.request_id.clone()));
        entry.insert("client_format".into(), json!(request.client_format));

        if let Some(scenario) = &context.scenario {
            entry.insert("scenario".into(), json!(scenario));
        }
        if let Some(key) = &context.api_key {
            entry.insert("api_key".into(), json!(key));
        }
        if let Some(backend) = &context.backend_name {
            entry.insert("backend".into(), json!(backend));
        }

        if cfg.log_headers {
            entry.insert("headers".into(), json!(request.headers.clone()));
        }
        if cfg.log_body {
            entry.insert("body".into(), request.payload.clone());
        }

        let _ = write_log_entry(&resolved_path, JsonValue::Object(entry), cfg.minimize);
    }

    /// Log a response.
    pub async fn log_response(
        &self,
        request: &ProxyRequest,
        response: &ProxyResponse,
        context: &LogContext,
    ) {
        let cfg = self.config.read().await.clone();
        if !cfg.enabled || !cfg.log_responses {
            return;
        }
        let log_path = match &cfg.log_path {
            Some(p) if p != "none" => p.clone(),
            _ => return,
        };
        if !self.matches_model_filter(request, &cfg) {
            return;
        }

        let resolved_path = Self::resolve_path(&log_path, context);

        let mut entry = JsonMap::new();
        entry.insert("timestamp".into(), json!(Utc::now().to_rfc3339()));
        entry.insert("type".into(), json!("response"));
        entry.insert("method".into(), json!("POST"));
        entry.insert("path".into(), json!(api_path(request.client_format)));
        entry.insert("request_id".into(), json!(request.request_id.clone()));
        entry.insert("client_format".into(), json!(request.client_format));

        if let Some(scenario) = &context.scenario {
            entry.insert("scenario".into(), json!(scenario));
        }
        if let Some(key) = &context.api_key {
            entry.insert("api_key".into(), json!(key));
        }
        if let Some(backend) = &context.backend_name {
            entry.insert("backend".into(), json!(backend));
        }

        entry.insert("status".into(), json!(response.status));
        entry.insert("response".into(), response.payload.clone());
        entry.insert("response_headers".into(), json!(response.headers.clone()));

        let _ = write_log_entry(&resolved_path, JsonValue::Object(entry), cfg.minimize);
    }

    fn matches_model_filter(&self, request: &ProxyRequest, cfg: &LoggingConfig) -> bool {
        if cfg.model_filter.is_empty() {
            return true;
        }
        let model = request.payload.get("model").and_then(|m| m.as_str()).unwrap_or("");
        cfg.model_filter.iter().any(|pattern| {
            if pattern.ends_with('*') {
                model.starts_with(&pattern[..pattern.len() - 1])
            } else {
                model == pattern
            }
        })
    }

    fn resolve_path(template: &str, context: &LogContext) -> String {
        let mut path = template.to_string();
        if let Some(scenario) = &context.scenario {
            path = path.replace("{scenario}", scenario);
        }
        if let Some(key) = &context.api_key {
            path = path.replace("{key}", key);
        }
        path
    }
}

/// Contextual information passed alongside a request for logging.
#[derive(Debug, Default, Clone)]
pub struct LogContext {
    /// Scenario name (from `x-scenario-name` header), if any.
    pub scenario: Option<String>,
    /// API key / session identifier.
    pub api_key: Option<String>,
    /// Name of the backend the request was routed to, if any.
    pub backend_name: Option<String>,
}

/// Build a `LoggingConfig` from CLI flags (used during startup).
pub fn config_from_cli(
    log_path: Option<String>,
    log_headers: bool,
    log_body: bool,
    log_responses: bool,
    minimize: bool,
) -> LoggingConfig {
    let enabled = log_path.is_some();
    LoggingConfig {
        enabled,
        log_path,
        log_headers,
        log_body,
        log_responses,
        minimize,
        model_filter: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn api_path(format: ApiFormat) -> &'static str {
    match format {
        ApiFormat::OpenAI => "/v1/chat/completions",
        ApiFormat::OpenAIResponses => "/v1/responses",
        ApiFormat::Anthropic => "/v1/messages",
    }
}

/// Write a single JSON log entry to file or stdout.
fn write_log_entry(
    log_path: &str,
    entry: JsonValue,
    minimize: bool,
) -> std::result::Result<(), String> {
    let json_string = if minimize {
        serde_json::to_string(&entry).unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string_pretty(&entry).unwrap_or_else(|_| "{}".to_string())
    };

    if log_path == "stdout" {
        use std::io::{self, Write};
        let _ = writeln!(io::stdout(), "{}", json_string);
        return Ok(());
    }

    if let Some(parent) = Path::new(log_path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create log directory: {}", e))?;
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|e| format!("Failed to open log file {}: {}", log_path, e))?;

    use std::io::Write;
    writeln!(file, "{}", json_string)
        .map_err(|e| format!("Failed to write to log file {}: {}", log_path, e))?;

    Ok(())
}
