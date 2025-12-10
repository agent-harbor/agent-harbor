// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MCP (Model Context Protocol) server configuration utilities
//!
//! This module provides utility functions for parsing, loading, merging, and writing
//! MCP server configurations. The core types are defined in `ah-domain-types::mcp`.

use std::collections::HashMap;
use std::path::Path;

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
        };
        server
            .validate()
            .map_err(|e| format!("Invalid MCP config in file '{}': {}", path.display(), e))?;
        servers.push(server);
    }

    Ok(servers)
}

/// Write MCP servers to a config file
///
/// Writes the servers in the standard JSON format compatible with all major agent CLIs.
pub fn write_mcp_config_file(servers: &[McpServerConfig], path: &Path) -> Result<(), String> {
    let mut mcp_servers = HashMap::new();

    for server in servers {
        mcp_servers.insert(server.name.clone(), server.to_entry());
    }

    let config = McpServersConfig { mcp_servers };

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

    #[test]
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
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("requires 'command' field"));
    }

    #[test]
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
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("requires 'url' field"));
    }

    #[test]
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
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("should not have 'url' field"));
    }

    #[test]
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
        };
        assert!(server.validate().is_err());
        assert!(server.validate().unwrap_err().contains("should not have 'command' field"));
    }

    #[test]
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

    #[test]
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
}
