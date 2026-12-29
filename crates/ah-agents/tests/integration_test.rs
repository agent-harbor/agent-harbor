// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/// Integration tests for ah-agents crate
///
/// These tests verify agent launching, credential copying, and session management
/// using the mock LLM API server from tests/tools/mock-agent/
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use std::path::PathBuf;
use tempfile::TempDir;

/// Verifies that the Claude agent can detect its version when installed in PATH.
#[cfg(feature = "claude")]
#[tokio::test]
async fn test_claude_version_detection() {
    let agent = ah_agents::claude();

    // This will fail if claude is not in PATH, which is expected in CI
    // In actual integration tests, we'd mock this or ensure claude is installed
    let result = agent.detect_version().await;

    if let Ok(version) = result {
        tracing::info!(version = %version.version, "detected claude version");
        assert!(!version.version.is_empty());
    } else {
        tracing::warn!("claude not found in PATH (expected in some environments)");
    }
}

/// Verifies that the Codex agent can detect its version when installed in PATH.
#[cfg(feature = "codex")]
#[tokio::test]
async fn test_codex_version_detection() {
    let agent = ah_agents::codex();

    let result = agent.detect_version().await;

    if let Ok(version) = result {
        tracing::info!(version = %version.version, "detected codex version");
        assert!(!version.version.is_empty());
    } else {
        tracing::warn!("codex not found in PATH (expected in some environments)");
    }
}

/// Verifies that Claude's config directory is correctly resolved relative to the home directory.
#[cfg(feature = "claude")]
#[tokio::test]
async fn test_claude_config_dir() {
    let agent = ah_agents::claude();
    let home = PathBuf::from("/tmp/test-home");
    let config_dir = agent.config_dir(&home);

    assert_eq!(config_dir, PathBuf::from("/tmp/test-home/.claude"));
}

/// Verifies that Codex's config directory is correctly resolved relative to the home directory.
#[cfg(feature = "codex")]
#[tokio::test]
async fn test_codex_config_dir() {
    let agent = ah_agents::codex();
    let home = PathBuf::from("/tmp/test-home");
    let config_dir = agent.config_dir(&home);

    assert_eq!(config_dir, PathBuf::from("/tmp/test-home/.config/codex"));
}

/// Verifies that session directories can be exported to tar.gz archives and imported back with content preserved.
// Mutation: skip regular files in the export walk; `config.json` is then
// missing after the import.
#[cfg(unix)]
#[tokio::test]
async fn test_session_export_import() {
    use ah_agents::session::{export_directory, import_directory};
    use std::fs;

    let temp = TempDir::new().unwrap();

    // Create source directory with test content
    let source_dir = temp.path().join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("config.json"), r#"{"key": "value"}"#).unwrap();

    // Export to archive
    let archive_path = temp.path().join("session.tar.gz");
    export_directory(temp.path(), &source_dir, &archive_path).await.unwrap();
    assert!(archive_path.exists());

    // Import to new directory
    let dest_dir = temp.path().join("dest");
    let result = import_directory(&archive_path, temp.path(), &dest_dir).await;
    assert!(result.is_ok());
    assert!(dest_dir.join("config.json").exists());

    let content = fs::read_to_string(dest_dir.join("config.json")).unwrap();
    assert_eq!(content, r#"{"key": "value"}"#);
}

/// Verifies that credential files can be copied between home directories with proper directory structure.
#[tokio::test]
async fn test_credential_copying() {
    use ah_agents::credentials::copy_files;
    use std::fs;

    let temp = TempDir::new().unwrap();
    let src_home = temp.path().join("src");
    let dst_home = temp.path().join("dst");

    // Create source credentials
    fs::create_dir_all(src_home.join(".claude")).unwrap();
    fs::write(src_home.join(".claude/config.json"), "{}").unwrap();

    let files = vec![PathBuf::from(".claude/config.json")];
    let result = copy_files(&files, &src_home, &dst_home).await;

    assert!(result.is_ok());
    assert!(dst_home.join(".claude/config.json").exists());
}

/// Verifies that AgentLaunchConfig builder correctly stores all configuration options including MCP servers and environment variables.
#[tokio::test]
async fn test_launch_config_builder() {
    use ah_agents::mcp_config::{McpServerConfig, McpTransportType};
    use ah_domain_types::{AgentOutputConfig, OutputFormat};

    let output_config = AgentOutputConfig {
        output_format: OutputFormat::Json,
        non_interactive: true,
        ..Default::default()
    };

    let mcp_server = McpServerConfig {
        name: "server1".to_string(),
        transport_type: McpTransportType::Http,
        command: None,
        args: None,
        url: Some("http://localhost:8080".to_string()),
        env: None,
        headers: None,
        timeout: Some(30000),
        tools: None,
    };

    let config = AgentLaunchConfig::new("/tmp/home")
        .prompt("test prompt")
        .interactive(true)
        .output_config(output_config)
        .api_server("http://localhost:18080")
        .mcp_server(mcp_server.clone())
        .env("KEY1", "VALUE1")
        .working_dir("/tmp/work");

    assert_eq!(config.prompt, Some("test prompt".to_string()));
    assert_eq!(config.home_dir, PathBuf::from("/tmp/home"));
    assert!(config.interactive);
    assert_eq!(config.output_config.output_format, OutputFormat::Json);
    assert!(config.output_config.non_interactive);
    assert_eq!(
        config.api_server,
        Some("http://localhost:18080".to_string())
    );
    assert_eq!(config.mcp_servers.len(), 1);
    assert_eq!(config.mcp_servers[0].name, "server1");
    assert_eq!(
        config.env_vars,
        vec![("KEY1".to_string(), "VALUE1".to_string())]
    );
    assert_eq!(config.working_dir, PathBuf::from("/tmp/work"));
}

/// Verifies that the available_agents function returns a non-empty list of supported agents.
#[test]
fn test_available_agents() {
    let agents = ah_agents::available_agents();
    assert!(!agents.is_empty());
    tracing::info!(agents = ?agents, "available agents list");
}

/// Verifies that the Claude agent can be retrieved by name using agent_by_name lookup.
#[cfg(feature = "claude")]
#[test]
fn test_agent_by_name_claude() {
    let agent = ah_agents::agent_by_name("claude");
    assert!(agent.is_some());
    assert_eq!(agent.unwrap().name(), "claude");
}

/// Verifies that the Codex agent can be retrieved by name using agent_by_name lookup.
#[cfg(feature = "codex")]
#[test]
fn test_agent_by_name_codex() {
    let agent = ah_agents::agent_by_name("codex");
    assert!(agent.is_some());
    assert_eq!(agent.unwrap().name(), "codex");
}

/// Verifies that agent_by_name returns None for unknown agent names.
#[test]
fn test_agent_by_name_unknown() {
    let agent = ah_agents::agent_by_name("nonexistent");
    assert!(agent.is_none());
}
