// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MCP (Model Context Protocol) server configuration types
//!
//! This module provides types for configuring MCP servers across
//! different agent implementations. It supports the standardized JSON format
//! used by major agent CLIs (Claude Code, GitHub Copilot CLI, Gemini CLI).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// MCP transport type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpTransportType {
    /// Standard I/O transport (spawns a local process)
    /// Standard format name
    Stdio,
    /// Local process transport (GitHub Copilot CLI naming)
    /// This is equivalent to Stdio but uses Copilot's terminology
    Local,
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

    /// Tool allowlist (GitHub Copilot CLI extension)
    /// ["*"] means all tools are allowed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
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

    /// Tool allowlist (GitHub Copilot CLI extension)
    /// ["*"] means all tools are allowed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
}

impl McpServerConfig {
    /// Validate the configuration based on transport type
    pub fn validate(&self) -> Result<(), String> {
        match self.transport_type {
            McpTransportType::Stdio | McpTransportType::Local => {
                if self.command.is_none() {
                    return Err(format!(
                        "MCP server '{}': stdio/local transport requires 'command' field",
                        self.name
                    ));
                }
                if self.url.is_some() {
                    return Err(format!(
                        "MCP server '{}': stdio/local transport should not have 'url' field",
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
            tools: self.tools.clone(),
        }
    }
}
