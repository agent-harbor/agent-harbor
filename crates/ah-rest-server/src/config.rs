// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server configuration
//!
//! The REST server can be configured via:
//! 1. Command-line arguments (see main.rs)
//! 2. TOML configuration file (--config path/to/config.toml)
//! 3. Environment variables (planned)
//!
//! Configuration is loaded in that order, with later sources overriding earlier ones.

use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf};

/// Server configuration
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind the server to
    pub bind_addr: SocketAddr,

    /// Path to SQLite database
    pub database_path: String,

    /// Enable CORS headers for development
    pub enable_cors: bool,

    /// JWT secret for token validation
    pub jwt_secret: Option<String>,

    /// API key for authentication
    pub api_key: Option<String>,

    /// Additional configuration file to load
    pub config_file: Option<String>,

    /// Rate limiting configuration
    pub rate_limit: RateLimitConfig,

    /// Agent Client Protocol gateway configuration
    pub acp: AcpConfig,

    /// Execution environment configuration
    pub execution: ExecutionConfig,

    /// Enable serving the WebUI static assets alongside the API.
    ///
    /// When `true`, the server serves the embedded (or `AH_WEBUI_DIR`-overridden)
    /// webui files as a fallback after the API routes. This is activated by
    /// the `ah webui` subcommand.
    pub enable_webui: bool,
}

/// Execution environment configuration
///
/// Controls safety guards and default settings for task execution.
/// These settings help prevent accidental execution in production filesystems
/// during development and testing.
#[derive(Debug, Clone)]
pub struct ExecutionConfig {
    /// Allowed workspace path prefixes for safety validation.
    ///
    /// When set, the REST server will reject any task creation requests where
    /// the workspace path does not start with one of these prefixes. This is
    /// a critical safety measure to prevent accidental damage to production
    /// filesystems during development and testing.
    ///
    /// When `None`, all workspace paths are allowed (backwards compatibility).
    ///
    /// Example prefixes:
    /// - `/AH_test_zfs/` - Test ZFS pool
    /// - `/tmp/` - Temporary directories
    pub allowed_workspace_prefixes: Option<Vec<PathBuf>>,

    /// Default agent to use when not specified in task creation request.
    pub default_agent: Option<String>,

    /// Default model to use when not specified in task creation request.
    pub default_model: Option<String>,

    /// Default working copy mode for task execution.
    /// See `WorkingCopyMode` for available options.
    pub default_working_copy_mode: Option<String>,

    /// Enable sandbox execution (firejail, bubblewrap, etc.)
    pub sandbox_enabled: bool,

    /// Enable filesystem snapshot support (ZFS, Btrfs, etc.)
    pub fs_snapshots_enabled: bool,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            // Default: allow all paths (backwards compatibility)
            allowed_workspace_prefixes: None,
            default_agent: None,
            default_model: None,
            default_working_copy_mode: None,
            sandbox_enabled: true,
            fs_snapshots_enabled: true,
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:3001".parse().unwrap(),
            database_path: ":memory:".to_string(),
            enable_cors: false,
            jwt_secret: None,
            api_key: None,
            config_file: None,
            rate_limit: RateLimitConfig::default(),
            acp: AcpConfig::default(),
            execution: ExecutionConfig::default(),
            enable_webui: false,
        }
    }
}

/// ACP gateway configuration
///
/// The gateway exposes Agent Harbor through the Agent Client Protocol (ACP)
/// JSON-RPC surface described in `resources/acp-specs/docs/overview/architecture.mdx`
/// and `resources/acp-specs/docs/protocol/overview.mdx`. The gateway is
/// feature-gated so that we can roll out the ACP control plane alongside the
/// existing REST API without changing default behavior.
#[derive(Debug, Clone)]
pub struct AcpConfig {
    /// Enable or disable the ACP gateway entirely. When `false`, the server
    /// behaves exactly like today and does not bind the ACP transport.
    pub enabled: bool,

    /// TCP socket used for WebSocket transport (`/acp/v1/connect`). This is
    /// ignored when running in stdio mode.
    pub bind_addr: SocketAddr,

    /// How clients connect to the gateway. ACP supports WebSocket upgrade
    /// over HTTP; stdio serving is available for embedders (e.g. inline `ah acp`).
    pub transport: AcpTransportMode,

    /// Authentication policy for `authenticate` frames. `InheritRestAuth`
    /// reuses the existing API key / JWT validation in `auth.rs`. `Anonymous`
    /// is reserved for local, air-gapped developer setups.
    pub auth_policy: AcpAuthPolicy,

    /// Maximum concurrent ACP connections (applied at handshake time).
    pub connection_limit: usize,

    /// Idle timeout for ACP connections (seconds). If no frames are received in
    /// this window the gateway will close the socket defensively.
    pub idle_timeout_secs: u64,

    /// Optional Unix-domain socket for ACP framing (identical to stdio
    /// framing). When set, the gateway binds this socket **in addition** to
    /// the primary transport so local tools can connect without HTTP upgrade.
    pub uds_path: Option<PathBuf>,
}

impl Default for AcpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: "127.0.0.1:3031".parse().expect("valid socket address"),
            transport: AcpTransportMode::WebSocket,
            auth_policy: AcpAuthPolicy::InheritRestAuth,
            connection_limit: 32,
            idle_timeout_secs: 30,
            uds_path: None,
        }
    }
}

/// Supported ACP transport modes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTransportMode {
    /// Serve ACP over WebSocket (JSON-RPC over HTTP upgrade)
    WebSocket,
    /// Serve ACP over stdio pipes (embedded/inline launches only)
    Stdio,
}

impl AcpTransportMode {
    /// Returns true when the transport expects a TCP listener.
    pub fn uses_socket(self) -> bool {
        matches!(self, AcpTransportMode::WebSocket)
    }
}

impl AcpConfig {
    /// List the transport names advertised during `initialize` capability
    /// negotiation based on the current configuration.
    pub fn transports(&self) -> Vec<String> {
        let mut transports = Vec::new();
        if matches!(self.transport, AcpTransportMode::WebSocket) {
            transports.push("websocket".to_string());
        }
        if matches!(self.transport, AcpTransportMode::Stdio) || self.uds_path.is_some() {
            // UDS uses the same framing as the legacy stdio transport; advertise
            // it under the stdio capability for ACP compatibility.
            transports.push("stdio".to_string());
        }
        transports
    }
}

/// Authentication policies for ACP connections
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpAuthPolicy {
    /// Reuse the existing REST auth guardrails (API key and/or JWT)
    InheritRestAuth,
    /// Allow unauthenticated connections (intended only for local dev)
    Anonymous,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{File, metadata},
        io::Write,
        path::PathBuf,
    };
    use uuid::Uuid;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!("ah-rest-server-{}-{}.log", name, Uuid::new_v4()));
            let file = File::create(&path).expect("create log file");
            Self { path, file }
        }

        fn record(&mut self, msg: &str) {
            writeln!(self.file, "{}", msg).expect("write log line");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = metadata(&self.path) {
                    tracing::info!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                } else {
                    tracing::info!("test log available at {}", self.path.display());
                }
            }
        }
    }

    /// Verifies AcpConfig defaults are secure and ACP is opt-in.
    #[test]
    fn acp_config_defaults() {
        let mut log = TestLog::new("acp_config_defaults");
        let config = ServerConfig::default();
        log.record(&format!("defaults: {:?}", config.acp));

        assert!(
            !config.acp.enabled,
            "ACP must be opt-in so REST defaults stay unchanged"
        );
        assert_eq!(
            config.acp.bind_addr,
            "127.0.0.1:3031".parse().unwrap(),
            "default ACP bind address should be local-only"
        );
        assert_eq!(config.acp.transport, AcpTransportMode::WebSocket);
        assert_eq!(config.acp.auth_policy, AcpAuthPolicy::InheritRestAuth);
        assert_eq!(config.acp.connection_limit, 32);
        assert_eq!(config.acp.idle_timeout_secs, 30);
        assert!(config.acp.uds_path.is_none());
    }
}

/// Rate limiting configuration
#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    /// Requests per minute per IP
    pub requests_per_minute: u64,

    /// Burst size
    pub burst_size: u64,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            requests_per_minute: 60,
            burst_size: 10,
        }
    }
}

// ============================================================================
// TOML Configuration File Support
// ============================================================================

/// TOML configuration file structure.
///
/// This structure mirrors the ServerConfig but uses Option<T> for all fields
/// to support partial configuration files where only some values are overridden.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlConfig {
    #[serde(default)]
    pub server: TomlServerConfig,

    #[serde(default)]
    pub execution: TomlExecutionConfig,

    #[serde(default)]
    pub acp: TomlAcpConfig,

    #[serde(default)]
    pub rate_limit: TomlRateLimitConfig,
}

/// Server section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlServerConfig {
    /// Server port (used with localhost binding)
    pub port: Option<u16>,

    /// Full bind address (overrides port if set)
    pub bind_addr: Option<String>,

    /// Database path
    pub database_path: Option<String>,

    /// Enable CORS
    pub cors: Option<bool>,
}

/// Execution section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlExecutionConfig {
    /// Allowed workspace prefixes for safety validation
    pub allowed_workspace_prefixes: Option<Vec<String>>,

    /// Default agent
    pub default_agent: Option<String>,

    /// Default model
    pub default_model: Option<String>,

    /// Default working copy mode
    pub default_working_copy_mode: Option<String>,

    /// Enable sandbox
    pub sandbox_enabled: Option<bool>,

    /// Enable filesystem snapshots
    pub fs_snapshots_enabled: Option<bool>,
}

/// ACP section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlAcpConfig {
    /// Enable ACP gateway
    pub enabled: Option<bool>,

    /// ACP bind address
    pub bind_addr: Option<String>,
}

/// Rate limit section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlRateLimitConfig {
    /// Requests per second (converted from per_minute)
    pub requests_per_second: Option<u64>,

    /// Burst size
    pub burst_size: Option<u64>,
}

impl ServerConfig {
    /// Load configuration from a TOML file and merge with the current config.
    ///
    /// Values from the TOML file override the current configuration.
    /// Fields not present in the TOML file retain their current values.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the TOML configuration file
    ///
    /// # Returns
    ///
    /// A new ServerConfig with values from the file merged in.
    pub fn load_toml_file(&self, path: &str) -> Result<Self, ConfigError> {
        let contents = std::fs::read_to_string(path).map_err(|e| ConfigError::IoError {
            path: path.to_string(),
            source: e,
        })?;

        let toml_config: TomlConfig =
            toml::from_str(&contents).map_err(|e| ConfigError::ParseError {
                path: path.to_string(),
                source: e,
            })?;

        Ok(self.merge_toml(&toml_config))
    }

    /// Merge TOML configuration into this config, returning a new config.
    fn merge_toml(&self, toml: &TomlConfig) -> Self {
        let mut config = self.clone();

        // Merge server config
        if let Some(addr) = &toml.server.bind_addr {
            if let Ok(parsed) = addr.parse() {
                config.bind_addr = parsed;
            }
        } else if let Some(port) = toml.server.port {
            config.bind_addr = format!("127.0.0.1:{}", port).parse().unwrap_or(config.bind_addr);
        }

        if let Some(db_path) = &toml.server.database_path {
            config.database_path = db_path.clone();
        }

        if let Some(cors) = toml.server.cors {
            config.enable_cors = cors;
        }

        // Merge execution config
        if let Some(prefixes) = &toml.execution.allowed_workspace_prefixes {
            config.execution.allowed_workspace_prefixes =
                Some(prefixes.iter().map(PathBuf::from).collect());
        }

        if let Some(agent) = &toml.execution.default_agent {
            config.execution.default_agent = Some(agent.clone());
        }

        if let Some(model) = &toml.execution.default_model {
            config.execution.default_model = Some(model.clone());
        }

        if let Some(mode) = &toml.execution.default_working_copy_mode {
            config.execution.default_working_copy_mode = Some(mode.clone());
        }

        if let Some(sandbox) = toml.execution.sandbox_enabled {
            config.execution.sandbox_enabled = sandbox;
        }

        if let Some(snapshots) = toml.execution.fs_snapshots_enabled {
            config.execution.fs_snapshots_enabled = snapshots;
        }

        // Merge ACP config
        if let Some(enabled) = toml.acp.enabled {
            config.acp.enabled = enabled;
        }

        if let Some(addr) = &toml.acp.bind_addr {
            if let Ok(parsed) = addr.parse() {
                config.acp.bind_addr = parsed;
            }
        }

        // Merge rate limit config
        if let Some(rps) = toml.rate_limit.requests_per_second {
            // Convert requests per second to requests per minute
            config.rate_limit.requests_per_minute = rps * 60;
        }

        if let Some(burst) = toml.rate_limit.burst_size {
            config.rate_limit.burst_size = burst;
        }

        config
    }
}

/// Configuration loading errors
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Failed to read config file '{path}': {source}")]
    IoError {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to parse config file '{path}': {source}")]
    ParseError {
        path: String,
        #[source]
        source: toml::de::Error,
    },
}

#[cfg(test)]
mod toml_tests {
    use super::*;

    #[test]
    fn test_load_toml_execution_config() {
        let toml_str = r#"
            [execution]
            allowed_workspace_prefixes = ["/tmp/", "/AH_test_zfs/"]
            sandbox_enabled = false
            fs_snapshots_enabled = false
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert_eq!(
            merged.execution.allowed_workspace_prefixes,
            Some(vec![PathBuf::from("/tmp/"), PathBuf::from("/AH_test_zfs/")])
        );
        assert!(!merged.execution.sandbox_enabled);
        assert!(!merged.execution.fs_snapshots_enabled);
    }

    #[test]
    fn test_load_toml_server_config() {
        let toml_str = r#"
            [server]
            port = 8080
            database_path = "/var/lib/ah/db.sqlite"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert_eq!(merged.bind_addr.port(), 8080);
        assert_eq!(merged.database_path, "/var/lib/ah/db.sqlite");
    }

    #[test]
    fn test_load_toml_acp_config() {
        let toml_str = r#"
            [acp]
            enabled = true
            bind_addr = "127.0.0.1:9000"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert!(merged.acp.enabled);
        assert_eq!(merged.acp.bind_addr.port(), 9000);
    }

    #[test]
    fn test_partial_toml_config() {
        // Test that unspecified fields retain their defaults
        let toml_str = r#"
            [execution]
            sandbox_enabled = false
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        // sandbox_enabled should be overridden
        assert!(!merged.execution.sandbox_enabled);
        // Other fields should retain defaults
        assert!(merged.execution.allowed_workspace_prefixes.is_none());
        assert!(merged.execution.fs_snapshots_enabled); // default is true
    }
}
