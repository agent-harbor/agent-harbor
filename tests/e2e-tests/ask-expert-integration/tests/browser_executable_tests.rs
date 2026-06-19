// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the deprecated browser-executable bypass.
//!
//! Browser automation now uses the Agent Harbor Electron app browser for every
//! ask-expert path. These tests keep the old Cargo target name but assert the
//! modern RPC shape: no request should carry `browserExecutable`.

use ah_cli::cloud_coding::{
    AskExpertArgs, ChatService, build_ask_expert_submit_research_brief_request_for_testing,
    env_vars,
};
use ah_config_types::research::{ResearchConfig, ResearchService};
use ask_expert_integration::mock_server::{MockRpcServer, MockRpcServerConfig};
use ask_expert_integration::{TestHarness, simulate_rpc_session_capturing};
use std::io::Cursor;
use std::path::PathBuf;

struct EnvGuard {
    previous: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn set(vars: &[(&str, Option<&str>)]) -> Self {
        let previous = vars
            .iter()
            .map(|(key, _)| ((*key).to_string(), std::env::var(key).ok()))
            .collect();

        for (key, value) in vars {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }

        Self { previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            match value {
                Some(value) => std::env::set_var(&key, value),
                None => std::env::remove_var(&key),
            }
        }
    }
}

/// Write a test log file for debugging test failures.
fn write_log(test_name: &str) -> std::path::PathBuf {
    let timestamp = chrono::Utc::now().timestamp_nanos_opt().expect("timestamp within range");
    let path = std::env::temp_dir().join(format!(
        "browser-executable-test-{test_name}-{timestamp}.log"
    ));
    let mut file = std::fs::File::create(&path).expect("log file");
    use std::io::Write;
    writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
    path
}

#[test]
#[serial_test::serial]
fn test_submit_research_brief_rpc_params_do_not_include_browser_executable() {
    let _log_path =
        write_log("test_submit_research_brief_rpc_params_do_not_include_browser_executable");
    let _env_guard = EnvGuard::set(&[(
        env_vars::AH_AGENT_BROWSER_EXECUTABLE,
        Some("/env/deprecated/chromium"),
    )]);
    let harness = TestHarness::setup().expect("harness setup");
    let server = MockRpcServer::new(MockRpcServerConfig::success("Test response"));

    let config = ResearchConfig {
        service: Some(ResearchService::Grok),
        browser_profile: Some("config-profile".to_string()),
        timeout: Some(900),
        stream: Some(false),
        browser_executable: Some(PathBuf::from("/config/deprecated/chromium")),
        deep_research: Some(false),
        ..Default::default()
    };
    let args = AskExpertArgs {
        service: Some(ChatService::Claude),
        browser_profile: Some(harness.profile_name().to_string()),
        timeout: Some(300),
        stream: true,
        browser_executable: Some(PathBuf::from("/cli/deprecated/chromium")),
        deep_research: false,
    };
    let resolved = args.resolve_config(Some(&config));
    assert!(
        resolved.browser_executable.is_none(),
        "deprecated executable inputs must be stripped during config resolution"
    );

    let request = build_ask_expert_submit_research_brief_request_for_testing(
        &resolved,
        harness.profile_path(),
        "What is the capital of France?",
        42,
    )
    .expect("request construction should succeed");

    let request_str = serde_json::to_string(&request).expect("serialize request");
    let mut reader = Cursor::new(format!("{}\n", request_str));
    let mut writer = Vec::new();

    let result = simulate_rpc_session_capturing(&server, &mut reader, &mut writer)
        .expect("session should succeed");

    assert_eq!(result.request.method, "submitResearchBrief");
    assert_eq!(result.request.id, 42);

    let params = result.request.params.expect("params should be present");
    assert_eq!(params["provider"], "claude");
    assert_eq!(
        params["profilePath"],
        harness.profile_path().to_string_lossy().as_ref()
    );
    assert_eq!(params["options"]["timeout"], 300);
    assert_eq!(params["options"]["stream"], true);
    assert!(
        params["options"].get("browserExecutable").is_none(),
        "modern submitResearchBrief requests must not include browserExecutable"
    );
}

#[test]
fn test_submit_research_brief_response_still_round_trips_without_browser_executable() {
    let _log_path = write_log(
        "test_submit_research_brief_response_still_round_trips_without_browser_executable",
    );
    let server = MockRpcServer::new(MockRpcServerConfig::success("Browser test response"));

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "submitResearchBrief",
        "params": {
            "provider": "chatgpt",
            "profilePath": "/tmp/test-profile",
            "researchBrief": "Test question",
            "options": {
                "timeout": 300,
                "stream": false
            }
        },
        "id": 1
    });

    let request_str = serde_json::to_string(&request).expect("serialize request");
    let mut reader = Cursor::new(format!("{}\n", request_str));
    let mut writer = Vec::new();

    let result = simulate_rpc_session_capturing(&server, &mut reader, &mut writer)
        .expect("session should succeed");
    let params = result.request.params.expect("params should be present");
    assert!(
        params["options"].get("browserExecutable").is_none(),
        "legacy executable bypass must remain absent"
    );

    let output = String::from_utf8(writer).expect("valid UTF-8");
    let response: serde_json::Value =
        serde_json::from_str(output.lines().last().expect("response line"))
            .expect("valid JSON response");
    assert_eq!(response["id"], 1);
    assert!(response.get("result").is_some());
}
