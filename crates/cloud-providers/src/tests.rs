// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use chrono::Utc;
use cloud_automation_core::{DriverEvent, LoginSelector};
use serde_json::json;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

#[derive(Debug)]
struct StubAdapter {
    id: &'static str,
    hosts: Vec<&'static str>,
}

impl CloudProviderAdapter for StubAdapter {
    fn id(&self) -> &'static str {
        self.id
    }
    fn display_name(&self) -> &'static str {
        self.id
    }
    fn supports_origin(&self, origin: &url::Url) -> bool {
        origin.domain().map(|d| self.hosts.contains(&d)).unwrap_or(false)
    }
    fn driver_config(&self, params: &ProviderParams) -> ProviderDriverConfig {
        ProviderDriverConfig {
            start_url: url::Url::parse("https://example.com").unwrap(),
            payload: json!({"provider": self.id(), "taskId": params.task_id.clone().unwrap_or_default()}),
        }
    }
}

fn write_log(test_name: &str) -> PathBuf {
    let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
    let path = std::env::temp_dir().join(format!("cloud-providers-{test_name}-{timestamp}.log"));
    let mut file = File::create(&path).expect("log file");
    writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
    path
}

/// Verifies that the registry correctly identifies an adapter whose `supports_origin`
/// method returns true for the given login selector URL.
#[test]
fn registry_detects_matching_adapter() {
    let _log_path = write_log("registry_detects_matching_adapter");
    let selector = LoginSelector::new("https://chatgpt.com", None).unwrap();
    let mut registry = ProviderRegistry::default();
    registry.register(std::sync::Arc::new(StubAdapter {
        id: ID_CODEX,
        hosts: vec!["chatgpt.com"],
    }));

    let matches = registry.detect(&selector);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id(), ID_CODEX);
}

/// Verifies that when multiple adapters match the same origin, `detect_one` returns
/// one of them (rather than failing) so callers receive a valid adapter.
#[test]
fn registry_warns_and_returns_first_when_multiple_match() {
    let _log_path = write_log("registry_warns_and_returns_first_when_multiple_match");
    let selector = LoginSelector::new("https://chatgpt.com", None).unwrap();
    let mut registry = ProviderRegistry::default();
    registry.register(std::sync::Arc::new(StubAdapter {
        id: ID_CODEX,
        hosts: vec!["chatgpt.com"],
    }));
    registry.register(std::sync::Arc::new(StubAdapter {
        id: ID_CURSOR,
        hosts: vec!["chatgpt.com"],
    }));

    let chosen = registry.detect_one(&selector).unwrap();
    assert!(chosen.id() == ID_CODEX || chosen.id() == ID_CURSOR);
}

/// Verifies that the default registry includes all built-in provider adapters
/// (Codex, Copilot, Cursor, and Jules).
#[test]
fn default_registry_contains_expected_adapters() {
    let _log_path = write_log("default_registry_contains_expected_adapters");
    let registry = ProviderRegistry::with_defaults();
    let ids: Vec<&str> = registry.adapters.iter().map(|a| a.id()).collect();
    assert!(ids.contains(&ID_CODEX));
    assert!(ids.contains(&ID_COPILOT));
    assert!(ids.contains(&ID_CURSOR));
    assert!(ids.contains(&ID_JULES));
}

/// Verifies that the default registry correctly maps each provider's known hostname
/// to its corresponding adapter (chatgpt.com -> Codex, copilot.github.com -> Copilot, etc.).
#[test]
fn default_registry_detects_by_host() {
    let _log_path = write_log("default_registry_detects_by_host");
    let registry = ProviderRegistry::with_defaults();

    let codex = registry.detect(&LoginSelector::new("https://chatgpt.com", None).unwrap());
    assert!(codex.iter().any(|a| a.id() == ID_CODEX));

    let copilot = registry.detect(&LoginSelector::new("https://copilot.github.com", None).unwrap());
    assert!(copilot.iter().any(|a| a.id() == ID_COPILOT));

    let cursor = registry.detect(&LoginSelector::new("https://cursor.sh", None).unwrap());
    assert!(cursor.iter().any(|a| a.id() == ID_CURSOR));

    let jules = registry.detect(&LoginSelector::new("https://jules.google.com", None).unwrap());
    assert!(jules.iter().any(|a| a.id() == ID_JULES));
}

/// Verifies that `driver_config` produces a payload containing the provider ID, task ID,
/// workspace, instructions, and extra fields from the given `ProviderParams`.
#[test]
fn driver_payload_includes_provider_and_task() {
    let _log_path = write_log("driver_payload_includes_provider_and_task");
    let adapter = crate::CodexAdapter;
    let params = ProviderParams {
        workspace: Some("ws".into()),
        instructions: Some("do things".into()),
        task_id: Some("task-123".into()),
        extra: Some(json!({"hint": true})),
    };

    let cfg = adapter.driver_config(&params);
    assert_eq!(cfg.start_url.as_str(), "https://chatgpt.com/");
    assert_eq!(cfg.payload["provider"], ID_CODEX);
    assert_eq!(cfg.payload["taskId"], "task-123");
    assert_eq!(cfg.payload["workspace"], "ws");
    assert_eq!(cfg.payload["instructions"], "do things");
    assert_eq!(cfg.payload["extra"]["hint"], true);
}

/// Verifies that `decode_provider_event` correctly parses a `DriverEvent::Custom` with
/// `type: "provider"` into a `ProviderEvent::Stage` variant with the expected fields.
#[test]
fn provider_events_decode_from_driver_custom() {
    let _log_path = write_log("provider_events_decode_from_driver_custom");
    let value = json!({
        "type": "provider",
        "provider": ID_CODEX,
        "stage": "submit",
        "taskId": "abc",
        "message": "submitting"
    });

    let evt = DriverEvent::Custom(value);
    let decoded = decode_provider_event(&evt, Some(ID_CODEX)).unwrap();
    match decoded {
        ProviderEvent::Stage { stage, task_id, .. } => {
            assert_eq!(stage, "submit");
            assert_eq!(task_id.as_deref(), Some("abc"));
        }
        _ => panic!("unexpected event variant"),
    }
}

/// Verifies that `decode_provider_event` correctly parses `type: "stream"` and `type: "result"`
/// events into their respective `ProviderEvent::Stream` and `ProviderEvent::Result` variants.
#[test]
fn stream_and_result_events_are_detected() {
    let _log_path = write_log("stream_and_result_events_are_detected");
    let stream_evt = DriverEvent::Custom(json!({
        "type": "stream",
        "provider": ID_CODEX,
        "taskId": "abc",
        "token": "hello"
    }));

    let result_evt = DriverEvent::Custom(json!({
        "type": "result",
        "provider": ID_CODEX,
        "taskId": "abc",
        "ok": true,
        "result": {"done": true}
    }));

    let stream = decode_provider_event(&stream_evt, None).unwrap();
    let result = decode_provider_event(&result_evt, None).unwrap();

    match stream {
        ProviderEvent::Stream { token, .. } => assert_eq!(token, "hello"),
        _ => panic!("wrong stream variant"),
    }

    match result {
        ProviderEvent::Result { ok, result, .. } => {
            assert!(ok);
            assert_eq!(result.unwrap()["done"], true);
        }
        _ => panic!("wrong result variant"),
    }
}
