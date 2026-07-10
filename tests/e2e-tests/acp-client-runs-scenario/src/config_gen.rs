// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode configuration file generation for integration testing.
//!
//! This module generates `opencode.jsonc` configuration files that point to the
//! LLM API Proxy running in test-server mode. The configuration uses the
//! `@ai-sdk/openai-compatible` provider to connect to the proxy.
//!
//! # Configuration Structure
//!
//! The generated configuration includes:
//! - Provider configuration pointing to the proxy's base URL
//! - API key with the test session ID for tracking
//! - Model configuration with tool calling enabled
//! - Disabled default providers (anthropic, openai, google)
//!
//! See the OpenCode.md specification for details on configuration precedence
//! and ACP mode requirements.

use ah_domain_types::AcpLaunchCommand;
use anyhow::{Context, Result};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::debug;

/// OpenCode provider ID used by hermetic tests.
pub const OPENCODE_TEST_PROVIDER_ID: &str = "test-proxy";

/// OpenCode model ID under the test provider.
pub const OPENCODE_TEST_MODEL_NAME: &str = "test-model";

/// Fully-qualified OpenCode model ID used by ACP `session/set_model`.
pub const OPENCODE_TEST_MODEL_ID: &str = "test-proxy/test-model";

/// Grok Build model ID accepted by the Grok ACP `session/set_model` request.
pub const GROK_TEST_MODEL_ID: &str = "grok-composer-2.5-fast";

/// Deterministic primary OpenCode mode used by ACP `session/set_mode` tests.
pub const OPENCODE_TEST_MODE_ID: &str = "code";

/// Environment variables that keep OpenCode hermetic in tests.
pub fn opencode_test_env(config_path: &Path) -> Vec<(String, String)> {
    vec![
        (
            "OPENCODE_CONFIG".to_string(),
            config_path.to_string_lossy().to_string(),
        ),
        (
            "OPENCODE_DISABLE_PROJECT_CONFIG".to_string(),
            "true".to_string(),
        ),
        (
            "OPENCODE_DISABLE_MODELS_FETCH".to_string(),
            "true".to_string(),
        ),
        (
            "OPENCODE_DISABLE_DEFAULT_PLUGINS".to_string(),
            "true".to_string(),
        ),
        // Suppress opencode's self-update check so no "Update Available" dialog
        // intercepts the TUI on a fresh HOME (captured first-hand under a PTY: the
        // update dialog parked the composer and dropped the injected prompt). Belt-
        // and-suspenders with the config `autoupdate: false`.
        (
            "OPENCODE_DISABLE_AUTOUPDATE".to_string(),
            "true".to_string(),
        ),
    ]
}

/// Build an OpenCode ACP launch command that carries its hermetic test config.
///
/// REST test paths can only pass an `AcpLaunchCommand`, so the command uses
/// `env KEY=value ... opencode-local acp` to propagate config to the external
/// OpenCode process spawned by the server.
pub fn opencode_acp_launch_command(config_path: &Path) -> AcpLaunchCommand {
    let mut args: Vec<String> = opencode_test_env(config_path)
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    args.extend([
        "opencode-local".to_string(),
        "acp".to_string(),
        "--print-logs".to_string(),
    ]);

    AcpLaunchCommand {
        binary: PathBuf::from("env"),
        args,
    }
}

/// Return true when a launch command ultimately starts OpenCode.
pub fn is_opencode_launch_command(command: &AcpLaunchCommand) -> bool {
    let binary_name = command.binary.file_name().and_then(|name| name.to_str()).unwrap_or("");
    binary_name.contains("opencode")
        || command.args.iter().any(|arg| {
            Path::new(arg)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains("opencode"))
        })
}

/// Generate an `opencode.jsonc` configuration file pointing to the test proxy
///
/// # Arguments
/// * `working_dir` - Directory where the config file will be created
/// * `proxy_port` - Port where the LLM API Proxy is listening
/// * `session_id` - Unique session ID for this test run
///
/// # Returns
/// The path to the generated configuration file
///
/// # Example
/// ```no_run
/// # use acp_client_runs_scenario::config_gen::generate_opencode_config;
/// # use std::path::PathBuf;
/// # fn example() -> anyhow::Result<()> {
/// let config_path = generate_opencode_config(
///     &PathBuf::from("/tmp"),
///     18081,
///     "test-session-12345",
/// )?;
/// # Ok(())
/// # }
/// ```
pub fn generate_opencode_config(
    working_dir: impl AsRef<Path>,
    proxy_port: u16,
    session_id: &str,
) -> Result<PathBuf> {
    let working_dir = working_dir.as_ref();

    // Ensure working directory exists
    fs::create_dir_all(working_dir).context(format!(
        "Failed to create working directory: {}",
        working_dir.display()
    ))?;

    // Generate unique filename with session ID
    let config_filename = format!("opencode-{}.jsonc", session_id);
    let config_path = working_dir.join(config_filename);

    // See specs/Public/3rd-Party-Agents/OpenCode.md for configuration details.
    let config = json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": {
            OPENCODE_TEST_PROVIDER_ID: {
                "name": "Test LLM Proxy",
                "npm": "@ai-sdk/openai-compatible",
                "options": {
                    "baseURL": format!("http://localhost:{}/v1", proxy_port),
                    "apiKey": format!("test-session-{}", session_id)
                },
                "models": {
                    OPENCODE_TEST_MODEL_NAME: {
                        "id": "gpt-4",
                        "tool_call": true,
                        "limit": {
                            "context": 128000,
                            "output": 4096
                        }
                    }
                }
            }
        },
        "agent": {
            OPENCODE_TEST_MODE_ID: {
                "mode": "primary",
                "model": OPENCODE_TEST_MODEL_ID,
                "description": "Deterministic code mode for Agent Harbor ACP integration tests"
            }
        },
        "model": OPENCODE_TEST_MODEL_ID,
        "small_model": OPENCODE_TEST_MODEL_ID,
        "lsp": false,
        "disabled_providers": ["anthropic", "openai", "google"]
    });

    // Write configuration as pretty-printed JSONC
    // Note: JSONC is JSON with comments, but we don't add comments programmatically
    let config_str =
        serde_json::to_string_pretty(&config).context("Failed to serialize config to JSON")?;

    fs::write(&config_path, config_str).context(format!(
        "Failed to write config file: {}",
        config_path.display()
    ))?;

    debug!("Generated OpenCode config at: {}", config_path.display());

    Ok(config_path)
}

/// API style for OpenCode provider configuration
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApiStyle {
    /// OpenAI-compatible API style (default)
    /// Uses @ai-sdk/openai-compatible with baseURL including /v1
    #[default]
    OpenAi,
    /// Anthropic API style
    /// Uses @ai-sdk/anthropic with baseURL without /v1
    Anthropic,
}

/// Configuration options for OpenCode config generation
#[derive(Debug, Clone)]
pub struct ConfigOptions {
    /// Port where the proxy is listening
    pub proxy_port: u16,

    /// Session ID for tracking
    pub session_id: String,

    /// Model ID to use (default: "gpt-4")
    pub model_id: String,

    /// Whether to enable tool calling (default: true)
    pub tool_call: bool,

    /// Context token limit (default: 128000)
    pub context_limit: u32,

    /// Output token limit (default: 4096)
    pub output_limit: u32,

    /// API style to use (default: OpenAI)
    pub api_style: ApiStyle,

    /// Gate tool execution behind OpenCode's on-screen approval prompt
    /// (`permission: { bash/edit/webfetch: "ask" }`), so opencode renders its
    /// "△ Permission required" dialog before running a gated tool. Default `false`
    /// (ACP paths let the protocol handle permissions). Set `true` for the native-
    /// TUI RA-OpenCode consent round-trip, where the on-screen approval IS the
    /// consent surface AH's recorder pipe must recognize + answer.
    pub gate_permissions: bool,
}

impl Default for ConfigOptions {
    fn default() -> Self {
        Self {
            proxy_port: 18081,
            session_id: uuid::Uuid::new_v4().to_string(),
            model_id: "gpt-4".to_string(),
            tool_call: true,
            context_limit: 128000,
            output_limit: 4096,
            api_style: ApiStyle::default(),
            gate_permissions: false,
        }
    }
}

impl ConfigOptions {
    /// Create new config options with default values
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the proxy port
    pub fn with_proxy_port(mut self, port: u16) -> Self {
        self.proxy_port = port;
        self
    }

    /// Set the session ID
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = session_id.into();
        self
    }

    /// Set the model ID
    pub fn with_model_id(mut self, model_id: impl Into<String>) -> Self {
        self.model_id = model_id.into();
        self
    }

    /// Enable or disable tool calling
    pub fn with_tool_call(mut self, enabled: bool) -> Self {
        self.tool_call = enabled;
        self
    }

    /// Set the context token limit
    pub fn with_context_limit(mut self, limit: u32) -> Self {
        self.context_limit = limit;
        self
    }

    /// Set the output token limit
    pub fn with_output_limit(mut self, limit: u32) -> Self {
        self.output_limit = limit;
        self
    }

    /// Set the API style (OpenAI or Anthropic)
    pub fn with_api_style(mut self, api_style: ApiStyle) -> Self {
        self.api_style = api_style;
        self
    }

    /// Gate tool execution behind OpenCode's on-screen approval prompt (used by the
    /// RA-OpenCode native-TUI consent round-trip).
    pub fn with_gate_permissions(mut self, gate: bool) -> Self {
        self.gate_permissions = gate;
        self
    }
}

/// Generate an OpenCode configuration file with custom options
///
/// This is a more flexible version of `generate_opencode_config` that allows
/// customization of model settings, token limits, etc.
///
/// # Example
/// ```no_run
/// # use acp_client_runs_scenario::config_gen::{generate_opencode_config_with_options, ConfigOptions};
/// # use std::path::PathBuf;
/// # fn example() -> anyhow::Result<()> {
/// let options = ConfigOptions::new()
///     .with_proxy_port(18081)
///     .with_session_id("test-session-12345")
///     .with_model_id("gpt-4-turbo");
///
/// let config_path = generate_opencode_config_with_options(
///     &PathBuf::from("/tmp"),
///     &options,
/// )?;
/// # Ok(())
/// # }
/// ```
pub fn generate_opencode_config_with_options(
    working_dir: impl AsRef<Path>,
    options: &ConfigOptions,
) -> Result<PathBuf> {
    let working_dir = working_dir.as_ref();

    // Ensure working directory exists
    fs::create_dir_all(working_dir).context(format!(
        "Failed to create working directory: {}",
        working_dir.display()
    ))?;

    // Generate unique filename with session ID
    let config_filename = format!("opencode-{}.jsonc", options.session_id);
    let config_path = working_dir.join(config_filename);

    // Determine npm package and baseURL based on API style
    // See specs/Public/3rd-Party-Agents/OpenCode.md § API Style Configuration
    let (npm_package, base_url) = match options.api_style {
        ApiStyle::OpenAi => (
            "@ai-sdk/openai-compatible",
            format!("http://localhost:{}/v1", options.proxy_port),
        ),
        ApiStyle::Anthropic => (
            "@ai-sdk/anthropic",
            format!("http://localhost:{}", options.proxy_port), // No /v1 for Anthropic
        ),
    };

    let mut config = json!({
        "$schema": "https://opencode.ai/config.json",
        // Disable opencode's self-update check so no "Update Available" dialog
        // intercepts the TUI/prompt on a fresh HOME (captured first-hand: the update
        // dialog parked the composer and dropped the injected prompt). Harmless for
        // ACP paths.
        "autoupdate": false,
        "provider": {
            OPENCODE_TEST_PROVIDER_ID: {
                "name": "Test LLM Proxy",
                "npm": npm_package,
                "options": {
                    "baseURL": base_url,
                    "apiKey": format!("test-session-{}", options.session_id)
                },
                "models": {
                    OPENCODE_TEST_MODEL_NAME: {
                        "id": options.model_id,
                        "tool_call": options.tool_call,
                        "limit": {
                            "context": options.context_limit,
                            "output": options.output_limit
                        }
                    }
                }
            }
        },
        "agent": {
            OPENCODE_TEST_MODE_ID: {
                "mode": "primary",
                "model": OPENCODE_TEST_MODEL_ID,
                "description": "Deterministic code mode for Agent Harbor ACP integration tests"
            }
        },
        "model": OPENCODE_TEST_MODEL_ID,
        "small_model": OPENCODE_TEST_MODEL_ID,
        "lsp": false,
        "disabled_providers": ["anthropic", "openai", "google"]
    });

    // RA-OpenCode consent round-trip: gate tool execution so opencode renders its
    // "△ Permission required" approval dialog before running the mock-scripted
    // tool. `ask` = prompt the user; the recorder pipe recognizes + answers it.
    if options.gate_permissions {
        config["permission"] = json!({
            "bash": "ask",
            "edit": "ask",
            "webfetch": "ask",
        });
    }

    // Write configuration as pretty-printed JSONC
    let config_str =
        serde_json::to_string_pretty(&config).context("Failed to serialize config to JSON")?;

    fs::write(&config_path, config_str).context(format!(
        "Failed to write config file: {}",
        config_path.display()
    ))?;

    debug!(
        "Generated OpenCode config at: {} with options: {:?}",
        config_path.display(),
        options
    );

    Ok(config_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn assert_opencode_lsp_disabled(parsed: &serde_json::Value) {
        assert_eq!(
            parsed.get("lsp").and_then(serde_json::Value::as_bool),
            Some(false),
            "hermetic OpenCode configs must disable LSP so write/edit tools do not wait on workspace diagnostics"
        );
    }

    fn assert_opencode_code_mode_configured(parsed: &serde_json::Value) {
        let code_mode = &parsed["agent"][OPENCODE_TEST_MODE_ID];
        assert_eq!(
            code_mode["mode"], "primary",
            "OpenCode ACP tests must configure `{OPENCODE_TEST_MODE_ID}` as a primary mode"
        );
        assert_eq!(
            code_mode["model"], OPENCODE_TEST_MODEL_ID,
            "OpenCode test mode must use the hermetic proxy-backed model"
        );
    }

    /// Tests generating basic opencode config with port and session ID.
    #[test]
    fn test_generate_opencode_config() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let config_path = generate_opencode_config(temp_dir.path(), 18081, "test-session-12345")?;

        // Verify file was created
        assert!(config_path.exists());

        // Verify content is valid JSON
        let content = fs::read_to_string(&config_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        // Verify structure
        assert_eq!(parsed["model"], OPENCODE_TEST_MODEL_ID);
        assert_eq!(parsed["small_model"], OPENCODE_TEST_MODEL_ID);
        assert_opencode_lsp_disabled(&parsed);
        assert_opencode_code_mode_configured(&parsed);
        assert_eq!(
            parsed["provider"]["test-proxy"]["options"]["baseURL"],
            "http://localhost:18081/v1"
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["options"]["apiKey"],
            "test-session-test-session-12345"
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["models"]["test-model"]["id"],
            "gpt-4"
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["models"]["test-model"]["tool_call"],
            true
        );

        Ok(())
    }

    /// Tests OpenCode launch command carries config and hermetic env flags.
    #[test]
    fn test_opencode_acp_launch_command_uses_hermetic_config() {
        let config_path = PathBuf::from("/tmp/opencode-test.jsonc");
        let command = opencode_acp_launch_command(&config_path);

        assert_eq!(command.binary, PathBuf::from("env"));
        assert!(command.args.contains(&"OPENCODE_CONFIG=/tmp/opencode-test.jsonc".to_string()));
        assert!(command.args.contains(&"OPENCODE_DISABLE_PROJECT_CONFIG=true".to_string()));
        assert!(command.args.contains(&"OPENCODE_DISABLE_MODELS_FETCH=true".to_string()));
        assert!(command.args.contains(&"OPENCODE_DISABLE_DEFAULT_PLUGINS=true".to_string()));
        assert!(command.args.windows(2).any(|pair| pair == ["opencode-local", "acp"]));
        assert!(is_opencode_launch_command(&command));
    }

    /// Tests config generation with custom model, limits, and tool settings.
    #[test]
    fn test_generate_opencode_config_with_options() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let options = ConfigOptions::new()
            .with_proxy_port(19999)
            .with_session_id("custom-session")
            .with_model_id("gpt-4-turbo")
            .with_tool_call(false)
            .with_context_limit(200000)
            .with_output_limit(8192);

        let config_path = generate_opencode_config_with_options(temp_dir.path(), &options)?;

        // Verify file was created
        assert!(config_path.exists());

        // Verify content
        let content = fs::read_to_string(&config_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        assert_opencode_lsp_disabled(&parsed);
        assert_opencode_code_mode_configured(&parsed);
        assert_eq!(
            parsed["provider"]["test-proxy"]["options"]["baseURL"],
            "http://localhost:19999/v1"
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["models"]["test-model"]["id"],
            "gpt-4-turbo"
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["models"]["test-model"]["tool_call"],
            false
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["models"]["test-model"]["limit"]["context"],
            200000
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["models"]["test-model"]["limit"]["output"],
            8192
        );

        Ok(())
    }

    /// Verifies ConfigOptions builder pattern sets all fields correctly.
    #[test]
    fn test_config_options_builder() {
        let options = ConfigOptions::new()
            .with_proxy_port(18081)
            .with_session_id("test-123")
            .with_model_id("gpt-4")
            .with_tool_call(true)
            .with_context_limit(128000)
            .with_output_limit(4096);

        assert_eq!(options.proxy_port, 18081);
        assert_eq!(options.session_id, "test-123");
        assert_eq!(options.model_id, "gpt-4");
        assert!(options.tool_call);
        assert_eq!(options.context_limit, 128000);
        assert_eq!(options.output_limit, 4096);
        assert_eq!(options.api_style, ApiStyle::OpenAi); // Default
        assert!(!options.gate_permissions); // Default: ungated (ACP handles perms)
    }

    /// RA-OpenCode: `gate_permissions` emits a `permission` block so opencode
    /// renders its on-screen approval dialog before running a gated tool, and every
    /// config disables the self-update check (autoupdate off).
    #[test]
    fn test_generate_opencode_config_gate_permissions() -> Result<()> {
        let temp_dir = TempDir::new()?;

        // Default (ungated): no `permission` block, autoupdate still disabled.
        let ungated = generate_opencode_config_with_options(
            temp_dir.path(),
            &ConfigOptions::new().with_session_id("ungated"),
        )?;
        let ungated: serde_json::Value = serde_json::from_str(&fs::read_to_string(&ungated)?)?;
        assert!(
            ungated.get("permission").is_none(),
            "ungated config must not gate tools (ACP handles permissions)"
        );
        assert_eq!(
            ungated.get("autoupdate").and_then(serde_json::Value::as_bool),
            Some(false),
            "every hermetic config disables opencode's self-update check"
        );

        // Gated: `permission.bash == ask` so the approval dialog renders.
        let gated = generate_opencode_config_with_options(
            temp_dir.path(),
            &ConfigOptions::new().with_session_id("gated").with_gate_permissions(true),
        )?;
        let gated: serde_json::Value = serde_json::from_str(&fs::read_to_string(&gated)?)?;
        assert_eq!(
            gated["permission"]["bash"], "ask",
            "gated config must set bash permission to `ask` so opencode prompts"
        );
        Ok(())
    }

    /// Tests OpenAI API style uses correct npm package and /v1 suffix.
    #[test]
    fn test_api_style_openai() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let options = ConfigOptions::new()
            .with_proxy_port(18081)
            .with_session_id("openai-test")
            .with_api_style(ApiStyle::OpenAi);

        let config_path = generate_opencode_config_with_options(temp_dir.path(), &options)?;

        // Verify file was created
        assert!(config_path.exists());

        // Verify OpenAI-style configuration
        let content = fs::read_to_string(&config_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        assert_eq!(
            parsed["provider"]["test-proxy"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(
            parsed["provider"]["test-proxy"]["options"]["baseURL"],
            "http://localhost:18081/v1" // OpenAI includes /v1
        );

        Ok(())
    }

    /// Tests Anthropic API style uses correct npm package without /v1 suffix.
    #[test]
    fn test_api_style_anthropic() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let options = ConfigOptions::new()
            .with_proxy_port(18081)
            .with_session_id("anthropic-test")
            .with_api_style(ApiStyle::Anthropic);

        let config_path = generate_opencode_config_with_options(temp_dir.path(), &options)?;

        // Verify file was created
        assert!(config_path.exists());

        // Verify Anthropic-style configuration
        let content = fs::read_to_string(&config_path)?;
        let parsed: serde_json::Value = serde_json::from_str(&content)?;

        assert_eq!(parsed["provider"]["test-proxy"]["npm"], "@ai-sdk/anthropic");
        assert_eq!(
            parsed["provider"]["test-proxy"]["options"]["baseURL"],
            "http://localhost:18081" // Anthropic does NOT include /v1
        );

        Ok(())
    }
}
