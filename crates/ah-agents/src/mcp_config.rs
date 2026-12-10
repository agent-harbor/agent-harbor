// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MCP (Model Context Protocol) server configuration utilities
//!
//! This module provides utility functions for parsing, loading, merging, and writing
//! MCP server configurations. The core types are defined in `ah-domain-types::mcp`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

// Re-export MCP types from ah-domain-types
pub use ah_domain_types::{
    McpServerConfig, McpServerConfigEntry, McpServersConfig, McpTransportType,
};

/// Load MCP servers from a config file
///
/// The file must be in JSON format with the standard `mcpServers` structure:
///
/// ```json
/// {
///   "mcpServers": {
///     "server-name": {
///       "type": "stdio|http|sse",
///       "command": "string (for stdio)",
///       "args": ["array", "of", "args"],
///       "url": "string (for http/sse)"
///     }
///   }
/// }
/// ```
pub fn load_mcp_config_file(path: &Path) -> Result<Vec<McpServerConfig>, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read MCP config file '{}': {}", path.display(), e))?;

    let config: McpServersConfig = serde_json::from_str(&content).map_err(|e| {
        format!(
            "Failed to parse MCP config file '{}': {}",
            path.display(),
            e
        )
    })?;

    let mut servers = Vec::new();
    for (name, entry) in config.mcp_servers {
        let server = McpServerConfig {
            name,
            transport_type: entry.transport_type,
            command: entry.command,
            args: entry.args,
            url: entry.url,
            env: entry.env,
            headers: entry.headers,
            timeout: entry.timeout,
            tools: entry.tools,
        };
        server
            .validate()
            .map_err(|e| format!("Invalid MCP config in file '{}': {}", path.display(), e))?;
        servers.push(server);
    }

    Ok(servers)
}

/// The file a launch writes its MCP servers into and names on the agent's
/// command line (Claude Code `--mcp-config <file>`, GitHub Copilot CLI
/// `--additional-mcp-config @<file>`), relative to the launch home.
pub const LAUNCH_MCP_CONFIG_FILE: &str = "mcp-config.json";

/// `servers` as the standard `mcpServers` JSON document, compatible with all
/// major agent CLIs.
fn render_mcp_config(servers: &[McpServerConfig]) -> Result<String, String> {
    let mcp_servers: HashMap<_, _> =
        servers.iter().map(|server| (server.name.clone(), server.to_entry())).collect();
    serde_json::to_string_pretty(&McpServersConfig { mcp_servers })
        .map_err(|e| format!("Failed to serialize MCP config: {}", e))
}

/// Write MCP servers to a config file
///
/// Writes the servers in the standard JSON format compatible with all major agent CLIs.
pub fn write_mcp_config_file(servers: &[McpServerConfig], path: &Path) -> Result<(), String> {
    let content = render_mcp_config(servers)?;

    std::fs::write(path, content).map_err(|e| {
        format!(
            "Failed to write MCP config file '{}': {}",
            path.display(),
            e
        )
    })?;

    Ok(())
}

/// Write `servers` as the launch's [`LAUNCH_MCP_CONFIG_FILE`] in `home`, and
/// return the path the agent's command line names.
///
/// `managed_home` is [`crate::traits::AgentLaunchConfig::uses_isolated_home`].
/// An Agent Harbor-managed home is shared by the agent's sessions and written
/// by the agent, while the launcher runs outside the agent's sandbox with the
/// operator's rights, so the file goes through [`crate::managed_home_files`]:
/// a symbolic link on the way or at the file is refused rather than followed,
/// and the file is owner-only (`0600`), since a server definition can carry
/// header and environment values.
///
/// A launch in the caller's own home still writes `<home>/mcp-config.json`
/// with a plain write. That home offers no session-private location for a
/// file the launch names: Shared Agent Configuration's rule 1 puts such a
/// file in the session's own directory (`$AH_HOME/agent-config/sessions/…`,
/// `specs/Shared-Agent-Configuration/README.md` § "Delivery: where translated
/// artifacts go"), which the launch configuration does not carry. Nor can the
/// file be left out: Claude Code's carries the safety-prompt relay that
/// `--permission-prompt-tool` names. Where it goes instead is still open.
pub fn write_launch_mcp_config(
    servers: &[McpServerConfig],
    home: &Path,
    managed_home: bool,
) -> Result<PathBuf, String> {
    let path = home.join(LAUNCH_MCP_CONFIG_FILE);
    if managed_home {
        let content = render_mcp_config(servers)?;
        crate::managed_home_files::write_with_mode(
            home,
            Path::new(LAUNCH_MCP_CONFIG_FILE),
            content.as_bytes(),
            0o600,
        )
        .map_err(|e| e.to_string())?;
    } else {
        write_mcp_config_file(servers, &path)?;
    }
    Ok(path)
}

/// Merge MCP servers into an existing config file (or create it if it doesn't exist)
pub fn merge_and_write_mcp_config(servers: &[McpServerConfig], path: &Path) -> Result<(), String> {
    let mut config = if path.exists() {
        let content =
            std::fs::read_to_string(path).map_err(|e| format!("Failed to read MCP config: {e}"))?;
        serde_json::from_str::<McpServersConfig>(&content).unwrap_or_else(|_| McpServersConfig {
            mcp_servers: HashMap::new(),
        })
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent directories: {e}"))?;
        }
        McpServersConfig {
            mcp_servers: HashMap::new(),
        }
    };

    for server in servers {
        config.mcp_servers.insert(server.name.clone(), server.to_entry());
    }

    let content = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize MCP config: {}", e))?;

    std::fs::write(path, content).map_err(|e| {
        format!(
            "Failed to write MCP config file '{}': {}",
            path.display(),
            e
        )
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    /// Verifies stdio transport requires command field.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_stdio_requires_command() {
        let server = McpServerConfig {
            name: "test".to_string(),
            transport_type: McpTransportType::Stdio,
            command: None,
            args: None,
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("requires 'command' field"));
    }

    /// Verifies HTTP transport requires url field.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_http_requires_url() {
        let server = McpServerConfig {
            name: "test".to_string(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("requires 'url' field"));
    }

    /// Verifies stdio transport rejects url field.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_stdio_no_url() {
        let server = McpServerConfig {
            name: "test".to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some("cmd".to_string()),
            args: None,
            url: Some("http://localhost".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("should not have 'url' field"));
    }

    /// Verifies HTTP transport rejects command field.
    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_http_no_command() {
        let server = McpServerConfig {
            name: "test".to_string(),
            transport_type: McpTransportType::Http,
            command: Some("cmd".to_string()),
            args: None,
            url: Some("http://localhost".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("should not have 'command' field"));
    }

    /// Verifies MCP config file load and write operations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_and_write_config_file() {
        // Create a config file
        let mut temp_file = NamedTempFile::new().unwrap();
        let config_json = r#"{
            "mcpServers": {
                "weather": {
                    "type": "http",
                    "url": "http://localhost:8080",
                    "timeout": 30000
                },
                "filesystem": {
                    "type": "stdio",
                    "command": "node",
                    "args": ["server.js", "--port", "3000"]
                }
            }
        }"#;
        temp_file.write_all(config_json.as_bytes()).unwrap();
        temp_file.flush().unwrap();

        // Load the config
        let servers = load_mcp_config_file(temp_file.path()).unwrap();
        assert_eq!(servers.len(), 2);

        // Verify servers were loaded correctly
        let weather = servers.iter().find(|s| s.name == "weather").unwrap();
        assert_eq!(weather.transport_type, McpTransportType::Http);
        assert_eq!(weather.url, Some("http://localhost:8080".to_string()));

        let filesystem = servers.iter().find(|s| s.name == "filesystem").unwrap();
        assert_eq!(filesystem.transport_type, McpTransportType::Stdio);
        assert_eq!(filesystem.command, Some("node".to_string()));
        assert_eq!(
            filesystem.args,
            Some(vec![
                "server.js".to_string(),
                "--port".to_string(),
                "3000".to_string()
            ])
        );

        // Write servers to a new file
        let temp_out = NamedTempFile::new().unwrap();
        write_mcp_config_file(&servers, temp_out.path()).unwrap();

        // Load the written file and verify
        let reloaded = load_mcp_config_file(temp_out.path()).unwrap();
        assert_eq!(reloaded.len(), 2);
    }

    /// Verifies config preserves all fields through save/load cycle.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_roundtrip() {
        let servers = vec![
            McpServerConfig {
                name: "test1".to_string(),
                transport_type: McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://localhost:8080".to_string()),
                env: Some(
                    [("API_KEY".to_string(), "${API_KEY}".to_string())].iter().cloned().collect(),
                ),
                headers: Some(
                    [("Authorization".to_string(), "Bearer token".to_string())]
                        .iter()
                        .cloned()
                        .collect(),
                ),
                timeout: Some(60000),
                tools: None,
            },
            McpServerConfig {
                name: "test2".to_string(),
                transport_type: McpTransportType::Stdio,
                command: Some("python".to_string()),
                args: Some(vec!["server.py".to_string()]),
                url: None,
                env: None,
                headers: None,
                timeout: Some(30000),
                tools: None,
            },
        ];

        let temp_file = NamedTempFile::new().unwrap();
        write_mcp_config_file(&servers, temp_file.path()).unwrap();
        let loaded = load_mcp_config_file(temp_file.path()).unwrap();

        assert_eq!(loaded.len(), 2);

        let test1 = loaded.iter().find(|s| s.name == "test1").unwrap();
        assert_eq!(test1.url, Some("http://localhost:8080".to_string()));
        assert!(test1.env.is_some());
        assert!(test1.headers.is_some());
        assert_eq!(test1.timeout, Some(60000));

        let test2 = loaded.iter().find(|s| s.name == "test2").unwrap();
        assert_eq!(test2.command, Some("python".to_string()));
        assert_eq!(test2.args, Some(vec!["server.py".to_string()]));
    }

    /// Verifies "local" transport type works like stdio for Copilot CLI.
    #[test]
    #[serial_test::parallel(env)]
    fn test_local_transport_type() {
        // Test that "local" transport type (Copilot CLI naming) works like "stdio"
        let server = McpServerConfig {
            name: "test".to_string(),
            transport_type: McpTransportType::Local,
            command: Some("node".to_string()),
            args: Some(vec!["server.js".to_string()]),
            url: None,
            env: None,
            headers: None,
            timeout: Some(30000),
            tools: Some(vec!["*".to_string()]),
        };

        // Should validate successfully
        assert!(server.validate().is_ok());

        // Should serialize with "local" type
        let entry = server.to_entry();
        let json = serde_json::to_string(&entry).unwrap();
        assert!(json.contains(r#""type":"local"#));
    }

    /// Verifies tools field preserved through serialization.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tools_field_preserved() {
        // Test that the tools field (GitHub Copilot CLI extension) is preserved
        let mut temp_file = NamedTempFile::new().unwrap();
        let config_json = r#"{
            "mcpServers": {
                "github": {
                    "type": "stdio",
                    "command": "docker",
                    "args": ["run", "--rm", "-i"],
                    "tools": ["*"]
                }
            }
        }"#;
        temp_file.write_all(config_json.as_bytes()).unwrap();
        temp_file.flush().unwrap();

        // Load the config
        let servers = load_mcp_config_file(temp_file.path()).unwrap();
        assert_eq!(servers.len(), 1);

        let github = &servers[0];
        assert_eq!(github.name, "github");
        assert_eq!(github.tools, Some(vec!["*".to_string()]));

        // Write it back to a new file
        let temp_out = NamedTempFile::new().unwrap();
        write_mcp_config_file(&servers, temp_out.path()).unwrap();

        // Load again to verify tools field was preserved
        let reloaded = load_mcp_config_file(temp_out.path()).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].tools, Some(vec!["*".to_string()]));

        // Also verify JSON contains the tools field
        let content = std::fs::read_to_string(temp_out.path()).unwrap();
        assert!(
            content.contains("\"tools\""),
            "JSON should contain 'tools' field"
        );
        // The tools field should be an array with "*"
        assert!(
            content.contains("*"),
            "JSON should contain '*' in tools array"
        );
    }

    /// Verifies merge_and_write_mcp_config preserves existing and adds new servers.
    #[test]
    #[serial_test::parallel(env)]
    fn test_merge_and_write_config_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let config_json = r#"{
            "mcpServers": {
                "weather": {
                    "type": "http",
                    "url": "http://localhost:8080"
                }
            }
        }"#;
        std::fs::write(temp_file.path(), config_json).unwrap();

        let new_servers = vec![McpServerConfig {
            name: "filesystem".to_string(),
            transport_type: McpTransportType::Stdio,
            command: Some("node".to_string()),
            args: Some(vec!["server.js".to_string()]),
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }];

        merge_and_write_mcp_config(&new_servers, temp_file.path()).unwrap();

        let loaded = load_mcp_config_file(temp_file.path()).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().any(|s| s.name == "weather"));
        assert!(loaded.iter().any(|s| s.name == "filesystem"));
    }
}
