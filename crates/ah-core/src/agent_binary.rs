// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent binary representation and utilities

use ah_domain_types::AgentSoftware;
use std::path::{Path, PathBuf};
use which::which;

/// Represents an agent binary that exists on the system PATH
#[derive(Clone, Debug)]
pub struct AgentBinary {
    /// Path to the agent binary
    pub path: std::path::PathBuf,
    /// Type of the agent
    pub agent_type: AgentSoftware,
    /// Version string of the agent
    pub version: String,
}

impl AgentBinary {
    /// Attempts to locate and create an AgentBinary for the given agent type
    /// Returns None if the binary is not found in PATH or version detection fails
    pub fn from_agent_type(agent_type: &AgentSoftware) -> Option<Self> {
        let (binary_name, override_env_var) = match agent_type {
            AgentSoftware::Codex => ("codex", Some("AH_CODEX_BINARY")),
            AgentSoftware::Claude => ("claude", Some("AH_CLAUDE_BINARY")),
            AgentSoftware::Copilot => ("copilot", None),
            AgentSoftware::Gemini => ("gemini", None),
            AgentSoftware::Opencode => ("opencode", None),
            AgentSoftware::Qwen => ("qwen", None),
            AgentSoftware::CursorCli => ("cursor", None),
            AgentSoftware::Goose => ("goose", None),
            AgentSoftware::Grok => ("grok", None),
            AgentSoftware::Amp => ("amp", None),
            AgentSoftware::AntiGravity => ("agy", Some("AH_AGY_BINARY")),
            AgentSoftware::Acp => ("acp-agent", None),
            AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules
            | AgentSoftware::Antigravity
            | AgentSoftware::Cursor => return None,
        };

        let path = resolve_agent_binary_path(binary_name, override_env_var)?;

        // Get version (agent-specific logic)
        //
        // For agents that are shell/Node.js scripts (e.g. `claude` is a Node.js CLI
        // installed by npm), the file may be present and have the executable bit set but
        // the script interpreter (e.g. `node`) may be absent from PATH when running
        // outside the nix dev shell.  In that case the OS returns exit code 127
        // ("Interpreter not found" / "No such file or directory for the shebang").
        //
        // We treat exit 127 or a spawn error as "binary not actually runnable" and
        // return `None` so the agent does NOT appear in the catalog.  Any other
        // non-zero exit (e.g. the binary ran but printed an error) is tolerated because
        // the binary is at least executable.
        let version = match agent_type {
            AgentSoftware::Claude => {
                match std::process::Command::new(&path).arg("--version").output() {
                    Err(_) => {
                        // Could not even spawn the process (missing executable, bad ELF, etc.)
                        return None;
                    }
                    Ok(output) if output.status.code() == Some(127) => {
                        // Exit 127 means the script interpreter (node, python, etc.) was not
                        // found on PATH.  The file exists but cannot actually run here.
                        return None;
                    }
                    Ok(output) => {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let version_output = if !stdout.trim().is_empty() {
                            stdout.to_string()
                        } else {
                            stderr.to_string()
                        };
                        // Extract version using regex (similar to ClaudeAgent::parse_version)
                        regex::Regex::new(r"(\d+\.\d+\.\d+)")
                            .unwrap()
                            .captures(&version_output)
                            .and_then(|caps| caps.get(1))
                            .map(|m| m.as_str().to_string())
                            .unwrap_or_else(|| "unknown".to_string())
                    }
                }
            }
            _ => "unknown".to_string(), // Other agents don't have version detection yet
        };

        Some(AgentBinary {
            path,
            agent_type: *agent_type,
            version,
        })
    }

    /// Returns the tools profile name used by the mock server
    pub fn tools_profile(&self) -> &str {
        match self.agent_type {
            AgentSoftware::Claude => "claude",
            AgentSoftware::Codex => "codex",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Opencode => "opencode",
            AgentSoftware::Qwen => "qwen",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Amp => "amp",
            AgentSoftware::AntiGravity => "agy",
            AgentSoftware::Antigravity => "antigravity",
            AgentSoftware::Acp => "acp",
            AgentSoftware::CloudCodex => "cloud-codex",
            AgentSoftware::CloudCopilot => "cloud-copilot",
            AgentSoftware::CloudCursor => "cloud-cursor",
            AgentSoftware::CloudJules => "cloud-jules",
            AgentSoftware::Cursor => "cursor",
        }
    }
}

fn resolve_agent_binary_path(binary_name: &str, override_env_var: Option<&str>) -> Option<PathBuf> {
    if let Some(env_var) = override_env_var {
        if let Some(path) = resolve_override(env_var) {
            return Some(path);
        }
    }

    if let Some(home) = home_dir() {
        for candidate_dir in preferred_user_bin_dirs(&home) {
            let candidate = candidate_dir.join(binary_name);
            if is_executable_candidate(&candidate) {
                return Some(candidate);
            }

            #[cfg(windows)]
            {
                let candidate_exe = candidate.with_extension("exe");
                if is_executable_candidate(&candidate_exe) {
                    return Some(candidate_exe);
                }
            }
        }
    }

    which(binary_name).ok()
}

fn resolve_override(env_var: &str) -> Option<PathBuf> {
    let value = std::env::var_os(env_var)?;
    let value = value.to_string_lossy();
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let expanded = expand_tilde(trimmed);

    // If the override looks like a path, accept it only if it exists. Otherwise, treat it as
    // a binary name and resolve via PATH.
    if looks_like_path(trimmed) {
        return is_executable_candidate(&expanded).then_some(expanded);
    }

    which(expanded).ok()
}

fn looks_like_path(value: &str) -> bool {
    value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with('~')
        || value.contains(std::path::MAIN_SEPARATOR)
}

fn preferred_user_bin_dirs(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local").join("bin"),
        home.join(".cargo").join("bin"),
        home.join(".npm-global").join("bin"),
        home.join(".local").join("share").join("pnpm"),
        home.join("bin"),
    ]
}

fn expand_tilde(value: &str) -> PathBuf {
    if value == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    }

    if let Some(stripped) = value.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(stripped);
        }
    }

    PathBuf::from(value)
}

/// The home whose `bin` directories this resolver searches.
///
/// Routed through [`crate::resolve_real_user_home`] rather than reading `HOME` /
/// `USERPROFILE` directly, for two reasons that pull the same way:
///
/// * **Isolation.** `resolve_real_user_home` honours `_AH_TEST_HOME`, the single
///   override a test uses to redirect every home this process resolves. Reading
///   the raw variables ignored it, so a test that redirected its home still had
///   this function search the DEVELOPER'S real `~/.local/bin` — and this
///   resolver then SPAWNS what it finds, to probe `--version`
///   (see [`AgentBinary::from_agent_type`]). That is a real agent launch behind
///   an isolated test's back.
/// * **Correctness.** On Windows the raw variables are not authoritative for the
///   real profile, and on unix `HOME` is trivially reassigned; the shared
///   resolver consults the passwd database / known-folder API instead.
///
/// This deliberately matches the sibling resolver in
/// `ah_agents::binary_resolver`, which already used the shared helper.
fn home_dir() -> Option<PathBuf> {
    crate::resolve_real_user_home()
}

fn is_executable_candidate(path: &Path) -> bool {
    if !path.exists() || !path.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            return meta.permissions().mode() & 0o111 != 0;
        }
        false
    }

    #[cfg(not(unix))]
    {
        true
    }
}
