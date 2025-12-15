// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MCP (Model Context Protocol) server configuration types and utilities
//!
//! This module provides types and functions for configuring MCP servers across
//! different agent implementations. It supports the standardized JSON format
//! used by major agent CLIs (Claude Code, GitHub Copilot CLI, Gemini CLI).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// MCP transport type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpTransportType {
    /// Standard I/O transport (spawns a local process)
    Stdio,
    /// HTTP transport
    Http,
    /// Server-Sent Events transport
    Sse,
}

/// MCP server configuration with server name
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpServerConfig {
    /// Server name (key in mcpServers object)
    pub name: String,

    /// Transport type: stdio, http, or sse
    #[serde(rename = "type")]
    pub transport_type: McpTransportType,

    /// Command to execute (for stdio transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Arguments for the command (for stdio transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,

    /// URL endpoint (for http/sse transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,

    /// Environment variables for the MCP server
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,

    /// HTTP headers (for http/sse transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,

    /// Timeout in milliseconds (default: 30000)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

/// Container for multiple MCP servers (top-level config file structure)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServersConfig {
    /// Map of server name to server configuration
    #[serde(rename = "mcpServers")]
    pub mcp_servers: HashMap<String, McpServerConfigEntry>,
}

/// MCP server entry without the name (name is the key in HashMap)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfigEntry {
    /// Transport type: stdio, http, or sse
    #[serde(rename = "type")]
    pub transport_type: McpTransportType,

    /// Command to execute (for stdio transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Arguments for the command (for stdio transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,

    /// URL endpoint (for http/sse transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,

    /// Environment variables for the MCP server
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,

    /// HTTP headers (for http/sse transport)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,

    /// Timeout in milliseconds (default: 30000)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

impl McpServerConfig {
    /// Validate the configuration based on transport type
    pub fn validate(&self) -> Result<(), String> {
        match self.transport_type {
            McpTransportType::Stdio => {
                if self.command.is_none() {
                    return Err(format!(
                        "MCP server '{}': stdio transport requires 'command' field",
                        self.name
                    ));
                }
                if self.url.is_some() {
                    return Err(format!(
                        "MCP server '{}': stdio transport should not have 'url' field",
                        self.name
                    ));
                }
            }
            McpTransportType::Http | McpTransportType::Sse => {
                if self.url.is_none() {
                    return Err(format!(
                        "MCP server '{}': http/sse transport requires 'url' field",
                        self.name
                    ));
                }
                if self.command.is_some() {
                    return Err(format!(
                        "MCP server '{}': http/sse transport should not have 'command' field",
                        self.name
                    ));
                }
            }
        }
        Ok(())
    }

    /// Convert to the entry format (without name) for serialization
    pub fn to_entry(&self) -> McpServerConfigEntry {
        McpServerConfigEntry {
            transport_type: self.transport_type.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            url: self.url.clone(),
            env: self.env.clone(),
            headers: self.headers.clone(),
            timeout: self.timeout,
        }
    }
}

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
