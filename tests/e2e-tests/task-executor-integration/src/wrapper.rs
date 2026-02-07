// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent wrapper script generation and installation.
//!
//! Agent wrapper scripts intercept agent invocations and redirect them to use
//! the LLM API Proxy for deterministic E2E testing. When the test environment
//! prepends the wrapper directory to PATH, any invocation of an agent binary
//! (e.g., `claude-code-acp`) will hit the wrapper script instead.
//!
//! The wrapper scripts:
//! 1. Set environment variables to point the agent at the test proxy
//! 2. Configure the agent role for multi-role scenario coordination
//! 3. Execute the real agent binary with modified configuration
//!
//! # Wrapper Script Template
//!
//! ```bash
//! #!/bin/bash
//! # Agent wrapper for E2E testing
//! set -euo pipefail
//!
//! PROXY_URL="${AH_E2E_PROXY_URL:-http://localhost:18080}"
//! ROLE="${AH_E2E_AGENT_ROLE:-implementation}"
//!
//! export ANTHROPIC_API_URL="${PROXY_URL}"
//! export ANTHROPIC_API_KEY="${AH_E2E_API_KEY:-test-key}"
//!
//! exec "${AH_E2E_REAL_BINARY:-/usr/local/bin/claude-code-acp}" "$@"
//! ```

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::{Result, TestError};

/// Known agent binaries that may need wrappers.
pub const KNOWN_AGENTS: &[&str] = &[
    "claude-code-acp",
    "codex-acp",
    "opencode-local",
    "mock-agent",
];

/// Generate a wrapper script for the given agent.
///
/// The wrapper script redirects the agent's LLM API calls to the test proxy
/// while preserving all command-line arguments.
///
/// # Arguments
///
/// * `agent_name` - Name of the agent binary (e.g., "claude-code-acp")
/// * `proxy_url` - URL of the LLM API Proxy
/// * `real_binary_path` - Optional path to the real agent binary. If None,
///   the wrapper will look for the binary in PATH.
///
/// # Returns
///
/// The shell script content as a string.
pub fn generate_wrapper_script(
    agent_name: &str,
    proxy_url: &str,
    real_binary_path: Option<&Path>,
) -> String {
    let real_path = real_binary_path.map(|p| p.display().to_string()).unwrap_or_else(|| {
        format!(
            "$(which {} 2>/dev/null || echo /usr/local/bin/{})",
            agent_name, agent_name
        )
    });

    // Determine API environment variables based on agent type
    let (api_url_var, api_key_var) = match agent_name {
        "claude-code-acp" => ("ANTHROPIC_API_URL", "ANTHROPIC_API_KEY"),
        "codex-acp" => ("OPENAI_API_BASE", "OPENAI_API_KEY"),
        "opencode-local" => ("OPENAI_API_BASE", "OPENAI_API_KEY"),
        _ => ("LLM_API_URL", "LLM_API_KEY"),
    };

    format!(
        r#"#!/bin/bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent wrapper for E2E testing: {agent_name}
#
# This wrapper intercepts invocations of {agent_name} and redirects
# LLM API calls to the test proxy for deterministic scenario playback.

set -euo pipefail

# Test configuration (set by test orchestrator)
PROXY_URL="${{AH_E2E_PROXY_URL:-{proxy_url}}}"
ROLE="${{AH_E2E_AGENT_ROLE:-implementation}}"
REAL_BINARY="${{AH_E2E_REAL_{upper_name}:-{real_path}}}"

# Configure agent to use proxy
export {api_url_var}="${{PROXY_URL}}"
export {api_key_var}="${{AH_E2E_API_KEY:-test-key}}"

# Pass role to proxy via custom header (for multi-role coordination)
export AH_E2E_ROLE="${{ROLE}}"

# Log wrapper invocation for debugging
if [[ -n "${{AH_E2E_DEBUG:-}}" ]]; then
    echo "[wrapper] {agent_name} role=${{ROLE}} proxy=${{PROXY_URL}}" >&2
    echo "[wrapper] args: $*" >&2
    echo "[wrapper] real_binary: ${{REAL_BINARY}}" >&2
fi

# Execute real agent with modified environment
exec "${{REAL_BINARY}}" "$@"
"#,
        agent_name = agent_name,
        proxy_url = proxy_url,
        upper_name = agent_name.to_uppercase().replace('-', "_"),
        real_path = real_path,
        api_url_var = api_url_var,
        api_key_var = api_key_var,
    )
}

/// Install wrapper scripts for all known agents in the given directory.
///
/// Creates executable wrapper scripts for each known agent binary.
/// These scripts should be placed in a directory that is prepended to PATH.
///
/// # Arguments
///
/// * `wrapper_dir` - Directory to install wrapper scripts
/// * `proxy_url` - URL of the LLM API Proxy
pub fn install_wrappers(wrapper_dir: &Path, proxy_url: &str) -> Result<()> {
    // Ensure directory exists
    fs::create_dir_all(wrapper_dir).map_err(|e| {
        TestError::Io(std::io::Error::new(
            e.kind(),
            format!("Failed to create wrapper directory: {}", e),
        ))
    })?;

    for agent_name in KNOWN_AGENTS {
        let script_content = generate_wrapper_script(agent_name, proxy_url, None);
        let script_path = wrapper_dir.join(agent_name);

        fs::write(&script_path, &script_content).map_err(|e| {
            TestError::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "Failed to write wrapper script {}: {}",
                    script_path.display(),
                    e
                ),
            ))
        })?;

        // Make script executable (Unix only)
        #[cfg(unix)]
        {
            let mut perms = fs::metadata(&script_path).map_err(TestError::Io)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&script_path, perms).map_err(TestError::Io)?;
        }

        tracing::debug!("Installed wrapper script: {}", script_path.display());
    }

    Ok(())
}

/// Install a specific wrapper script with custom configuration.
///
/// # Arguments
///
/// * `wrapper_dir` - Directory to install wrapper script
/// * `agent_name` - Name of the agent binary
/// * `proxy_url` - URL of the LLM API Proxy
/// * `real_binary_path` - Optional path to the real agent binary
pub fn install_wrapper(
    wrapper_dir: &Path,
    agent_name: &str,
    proxy_url: &str,
    real_binary_path: Option<&Path>,
) -> Result<()> {
    fs::create_dir_all(wrapper_dir).map_err(TestError::Io)?;

    let script_content = generate_wrapper_script(agent_name, proxy_url, real_binary_path);
    let script_path = wrapper_dir.join(agent_name);

    fs::write(&script_path, &script_content).map_err(TestError::Io)?;

    #[cfg(unix)]
    {
        let mut perms = fs::metadata(&script_path).map_err(TestError::Io)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).map_err(TestError::Io)?;
    }

    Ok(())
}

/// Check if an agent wrapper would shadow a real binary.
///
/// Returns true if a real binary exists in PATH that would be shadowed
/// by the wrapper.
pub fn would_shadow_binary(agent_name: &str, wrapper_dir: &Path) -> bool {
    // Check if agent is in PATH (excluding wrapper directory)
    let current_path = std::env::var("PATH").unwrap_or_default();

    for path_component in current_path.split(':') {
        let path = Path::new(path_component);
        if path == wrapper_dir {
            continue;
        }
        if path.join(agent_name).exists() {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Verifies wrapper script generation includes proxy URL and agent name.
    #[test]
    fn test_generate_wrapper_script() {
        let script = generate_wrapper_script("claude-code-acp", "http://localhost:18080", None);

        // Verify script contains expected elements
        assert!(script.contains("#!/bin/bash"));
        assert!(script.contains("claude-code-acp"));
        assert!(script.contains("http://localhost:18080"));
        assert!(script.contains("ANTHROPIC_API_URL"));
        assert!(script.contains("AH_E2E_PROXY_URL"));
        assert!(script.contains("exec"));
    }

    /// Verifies wrapper script uses correct API variables for different agents.
    #[test]
    fn test_wrapper_script_api_variables() {
        let claude_script = generate_wrapper_script("claude-code-acp", "http://test", None);
        assert!(claude_script.contains("ANTHROPIC_API_URL"));
        assert!(claude_script.contains("ANTHROPIC_API_KEY"));

        let codex_script = generate_wrapper_script("codex-acp", "http://test", None);
        assert!(codex_script.contains("OPENAI_API_BASE"));
        assert!(codex_script.contains("OPENAI_API_KEY"));
    }

    /// Verifies wrapper installation creates executable scripts.
    #[test]
    fn test_install_wrappers() {
        let temp = tempdir().expect("temp dir");
        let wrapper_dir = temp.path().join("wrappers");

        install_wrappers(&wrapper_dir, "http://localhost:18080").expect("install wrappers");

        // Verify wrapper scripts were created
        for agent_name in KNOWN_AGENTS {
            let script_path = wrapper_dir.join(agent_name);
            assert!(script_path.exists(), "Script should exist: {}", agent_name);

            // Verify script is executable on Unix
            #[cfg(unix)]
            {
                let metadata = fs::metadata(&script_path).expect("metadata");
                let mode = metadata.permissions().mode();
                assert!(mode & 0o111 != 0, "Script should be executable");
            }

            // Verify script content
            let content = fs::read_to_string(&script_path).expect("read script");
            assert!(content.contains("#!/bin/bash"));
            assert!(content.contains(agent_name));
        }
    }

    /// Verifies custom wrapper installation with real binary path.
    #[test]
    fn test_install_wrapper_with_real_path() {
        let temp = tempdir().expect("temp dir");
        let wrapper_dir = temp.path().join("wrappers");
        let real_binary = Path::new("/opt/agents/claude-code-acp");

        install_wrapper(
            &wrapper_dir,
            "claude-code-acp",
            "http://localhost:18080",
            Some(real_binary),
        )
        .expect("install wrapper");

        let script_path = wrapper_dir.join("claude-code-acp");
        let content = fs::read_to_string(&script_path).expect("read script");

        assert!(content.contains("/opt/agents/claude-code-acp"));
    }

    /// Verifies KNOWN_AGENTS contains expected agent names.
    #[test]
    fn test_known_agents() {
        assert!(KNOWN_AGENTS.contains(&"claude-code-acp"));
        assert!(KNOWN_AGENTS.contains(&"codex-acp"));
        assert!(KNOWN_AGENTS.contains(&"mock-agent"));
    }
}
