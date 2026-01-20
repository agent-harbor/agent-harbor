// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent launcher for multi-agent test infrastructure.
//!
//! This module provides functionality for:
//! - Detecting which ACP agents are available in the environment
//! - Spawning agents based on AgentType with appropriate configuration
//! - Managing agent-specific environment variables and config files

use crate::agent_handle::AgentHandle;
use crate::agent_types::AgentType;
use crate::config_gen;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;
use tracing::{debug, info};

/// Agent launcher that handles agent detection and spawning
pub struct AgentLauncher {
    /// Working directory for temporary configuration files
    working_dir: std::path::PathBuf,
}

impl AgentLauncher {
    /// Create a new agent launcher
    ///
    /// # Arguments
    /// * `working_dir` - Directory for temporary configuration files
    pub fn new(working_dir: impl AsRef<Path>) -> Self {
        Self {
            working_dir: working_dir.as_ref().to_path_buf(),
        }
    }

    /// Check if an agent binary is available in PATH
    ///
    /// # Arguments
    /// * `agent_type` - The agent type to check
    ///
    /// # Returns
    /// `true` if the agent binary is available, `false` otherwise
    pub fn is_agent_available(&self, agent_type: AgentType) -> bool {
        let binary_name = agent_type.binary_name();
        which::which(binary_name).is_ok()
    }

    /// Get a list of all available agent types
    ///
    /// This checks which agent binaries are present in PATH and returns
    /// a vector of AgentType variants that can be spawned.
    ///
    /// # Returns
    /// Vector of available agent types
    pub fn detect_available_agents(&self) -> Vec<AgentType> {
        let mut available = Vec::new();

        for agent_type in [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::MockAgent,
        ] {
            if self.is_agent_available(agent_type) {
                debug!("Detected available agent: {:?}", agent_type);
                available.push(agent_type);
            } else {
                debug!("Agent not available: {:?}", agent_type);
            }
        }

        info!("Available agents: {:?}", available);
        available
    }

    /// Spawn an agent by type
    ///
    /// This method:
    /// 1. Checks if the agent binary is available
    /// 2. Generates appropriate configuration (config files or env vars)
    /// 3. Spawns the agent process with ACP mode enabled
    /// 4. Returns an AgentHandle for managing the process
    ///
    /// # Arguments
    /// * `agent_type` - The type of agent to spawn
    /// * `proxy_port` - Port where the LLM API Proxy is listening
    /// * `session_id` - Unique session ID for this test run
    ///
    /// # Returns
    /// An `AgentHandle` for the spawned agent process
    pub async fn spawn_agent(
        &self,
        agent_type: AgentType,
        proxy_port: u16,
        session_id: &str,
    ) -> Result<AgentHandle> {
        // Check if agent is available
        if !self.is_agent_available(agent_type) {
            anyhow::bail!(
                "Agent binary not available: {} (type: {:?})",
                agent_type.binary_name(),
                agent_type
            );
        }

        info!(
            "Spawning agent: {:?} (binary: {})",
            agent_type,
            agent_type.binary_name()
        );

        // Spawn based on agent type
        match agent_type {
            AgentType::OpenCode => self.spawn_opencode_agent(proxy_port, session_id).await,
            AgentType::Codex => self.spawn_codex_agent(proxy_port, session_id).await,
            AgentType::ClaudeCode => self.spawn_claude_code_agent(proxy_port, session_id).await,
            AgentType::Goose => self.spawn_goose_agent(proxy_port, session_id).await,
            AgentType::MockAgent => {
                anyhow::bail!(
                    "MockAgent requires scenario path. Use spawn_mock_agent() instead of spawn_agent()"
                )
            }
        }
    }

    /// Spawn a mock agent with a scenario file
    ///
    /// Unlike production agents, MockAgent doesn't need the LLM API Proxy
    /// because it replays scenarios directly from the scenario file.
    ///
    /// # Arguments
    /// * `scenario_path` - Path to the scenario file or directory
    /// * `session_id` - Unique session ID for this test run (for logging)
    ///
    /// # Returns
    /// An `AgentHandle` for the spawned mock agent process
    pub async fn spawn_mock_agent(
        &self,
        scenario_path: &Path,
        session_id: &str,
    ) -> Result<AgentHandle> {
        // Check if mock-agent is available
        if !self.is_agent_available(AgentType::MockAgent) {
            anyhow::bail!(
                "Mock agent binary not available: {} (type: {:?})",
                AgentType::MockAgent.binary_name(),
                AgentType::MockAgent
            );
        }

        info!(
            "Spawning mock agent with scenario: {}",
            scenario_path.display()
        );

        // Build command with scenario path
        let mut cmd = Command::new(AgentType::MockAgent.binary_name());
        cmd.arg("--scenario").arg(scenario_path);

        // Set working directory
        cmd.current_dir(&self.working_dir);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path (for logging reference)
        let config_path = self.working_dir.join(format!("mock-agent-{}.log", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn OpenCode agent with custom configuration
    ///
    /// OpenCode requires a configuration file (opencode.jsonc) that points
    /// to the proxy. This is generated using the config_gen module.
    async fn spawn_opencode_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        // Generate OpenCode configuration
        let api_style = AgentType::OpenCode.preferred_api_style();
        let config_options = config_gen::ConfigOptions::new()
            .with_proxy_port(proxy_port)
            .with_session_id(session_id)
            .with_api_style(api_style);

        let config_path =
            config_gen::generate_opencode_config_with_options(&self.working_dir, &config_options)
                .context("Failed to generate OpenCode config")?;

        debug!("Generated OpenCode config at: {}", config_path.display());

        // Build command with config environment variable
        let mut cmd = Command::new(AgentType::OpenCode.binary_name());
        cmd.arg("acp").env("OPENCODE_CONFIG", &config_path);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Codex agent with environment variables
    ///
    /// Codex uses environment variables for configuration:
    /// - CODEX_API_KEY: Set to provide API key authentication (bypasses OAuth)
    /// - OPENAI_BASE_URL: Set to the proxy URL to override the default endpoint
    /// - HOME: Set to working directory to avoid using cached auth tokens
    ///
    /// Note: Codex's `load_auth()` function in codex-core checks CODEX_API_KEY
    /// (not OPENAI_API_KEY) from environment variables for API key mode.
    /// OPENAI_BASE_URL is read in model_provider_info.rs to override the endpoint.
    /// See: vendor/codex-acp and vendor/codex for implementation details.
    async fn spawn_codex_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        let base_url = format!("http://localhost:{}/v1", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Codex with OPENAI_BASE_URL={}, CODEX_API_KEY={}, HOME={}",
            base_url,
            api_key,
            self.working_dir.display()
        );

        // Build command with environment variables
        let mut cmd = Command::new(AgentType::Codex.binary_name());

        // codex-acp launches directly in ACP mode (no subcommand needed)
        // Add any args from acp_args()
        for arg in AgentType::Codex.acp_args() {
            cmd.arg(arg);
        }

        // Set environment variables
        // - CODEX_API_KEY: Enables API key mode (checked by load_auth() in codex-core)
        // - OPENAI_BASE_URL: Overrides OpenAI endpoint to point to our proxy
        // - HOME: Prevents Codex from using cached auth tokens from ~/.codex/auth.json
        cmd.env("OPENAI_BASE_URL", &base_url)
            .env("CODEX_API_KEY", &api_key)
            .env("HOME", &self.working_dir);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path (not used for Codex, but required by AgentHandle)
        let config_path = self.working_dir.join(format!("codex-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Claude Code agent with environment variables
    ///
    /// Claude Code uses environment variables for configuration:
    /// - ANTHROPIC_API_KEY: Set to the session ID for tracking
    /// - ANTHROPIC_BASE_URL: Set to the proxy URL (without /v1 suffix)
    async fn spawn_claude_code_agent(
        &self,
        proxy_port: u16,
        session_id: &str,
    ) -> Result<AgentHandle> {
        // Anthropic API does not use /v1 suffix
        let base_url = format!("http://localhost:{}", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Claude Code with ANTHROPIC_BASE_URL={}, ANTHROPIC_API_KEY={}",
            base_url, api_key
        );

        // Build command with environment variables
        let mut cmd = Command::new(AgentType::ClaudeCode.binary_name());

        // claude-code-acp launches directly in ACP mode (no subcommand needed)
        // Add any args from acp_args()
        for arg in AgentType::ClaudeCode.acp_args() {
            cmd.arg(arg);
        }

        // Set environment variables
        cmd.env("ANTHROPIC_BASE_URL", &base_url).env("ANTHROPIC_API_KEY", &api_key);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path (not used for Claude Code, but required by AgentHandle)
        let config_path = self.working_dir.join(format!("claude-code-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }

    /// Spawn Goose agent with configuration
    ///
    /// Goose uses specific environment variables for OpenAI provider configuration:
    /// - OPENAI_HOST: The base URL for the API (e.g., "http://localhost:12345")
    /// - OPENAI_API_KEY: The API key for authentication
    ///
    /// Note: Goose uses OPENAI_HOST (not OPENAI_BASE_URL) for the host URL.
    /// The path defaults to "v1/chat/completions" via OPENAI_BASE_PATH.
    /// See: vendor/goose/crates/goose/src/providers/openai.rs lines 72-77
    async fn spawn_goose_agent(&self, proxy_port: u16, session_id: &str) -> Result<AgentHandle> {
        // Goose uses OPENAI_HOST for the host URL (without /v1 suffix)
        // The path is set via OPENAI_BASE_PATH which defaults to "v1/chat/completions"
        let host = format!("http://localhost:{}", proxy_port);
        let api_key = format!("test-session-{}", session_id);

        debug!(
            "Spawning Goose with GOOSE_PROVIDER=openai, GOOSE_MODEL=gpt-4o, OPENAI_HOST={}, OPENAI_API_KEY={}",
            host, api_key
        );

        // Build command
        let mut cmd = Command::new(AgentType::Goose.binary_name());

        // Goose uses 'goose acp' subcommand
        for arg in AgentType::Goose.acp_args() {
            cmd.arg(arg);
        }

        // Set environment variables for Goose's OpenAI provider
        // GOOSE_PROVIDER: Provider selection (required by goose-acp)
        // GOOSE_MODEL: Model selection (required by goose-acp)
        // OPENAI_HOST: Base URL for the API (Goose-specific, not OPENAI_BASE_URL)
        // OPENAI_API_KEY: API key for authentication
        // See: vendor/goose/crates/goose/src/providers/openai.rs for config keys
        cmd.env("GOOSE_PROVIDER", "openai")
            .env("GOOSE_MODEL", "gpt-4o")
            .env("OPENAI_HOST", &host)
            .env("OPENAI_API_KEY", &api_key);

        // Set stdio for ACP communication
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        // Create a placeholder config path
        let config_path = self.working_dir.join(format!("goose-{}.env", session_id));

        // Spawn the agent
        AgentHandle::spawn(cmd, config_path).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies AgentLauncher stores working directory correctly.
    #[test]
    fn test_agent_launcher_creation() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());
        assert_eq!(launcher.working_dir, temp_dir.path());
    }

    /// Tests detect_available_agents returns valid list without panicking.
    #[test]
    fn test_detect_available_agents() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());

        // This test will detect whatever agents are actually available
        // in the test environment
        let available = launcher.detect_available_agents();

        // We can't assert specific agents are available, but we verify
        // the method returns a valid list (even if empty)
        // No assertion needed - if we got here without panicking, it works
        let _available = available; // Suppress unused variable warning
    }

    /// Verifies is_agent_available works for all agent types without panicking.
    #[test]
    fn test_is_agent_available() {
        let temp_dir = TempDir::new().unwrap();
        let launcher = AgentLauncher::new(temp_dir.path());

        // Test for each agent type
        for agent_type in [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
        ] {
            let _available = launcher.is_agent_available(agent_type);
            // Don't assert - just verify the check doesn't panic
        }
    }
}
