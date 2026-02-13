// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration persistence for the onboarding wizard.
//!
//! Writes the user's multiplexer and agent selections into the user-scoped
//! configuration file (`~/.config/agent-harbor/config.toml`). Existing keys
//! that are not managed by onboarding are preserved via a read-modify-write
//! cycle with TOML's `toml` crate.

use config_core::paths;
use std::fmt::Write;
use std::io;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Selections made by the user during the onboarding wizard.
#[derive(Debug, Clone)]
pub struct OnboardSelections {
    /// The chosen terminal multiplexer identifier (e.g. "tmux").
    pub multiplexer: String,
    /// The chosen agent identifiers (e.g. ["codex", "claude-code"]).
    pub agents: Vec<String>,
}

/// Read existing selections from the user config if available.
///
/// Returns `None` values when no existing config or when the keys are absent.
/// This allows the wizard to pre-select previously configured values when
/// re-running `ah onboard`.
pub fn read_existing_selections() -> (Option<String>, Vec<String>) {
    let paths = paths::discover_paths(None);
    let config_path = &paths.user;

    if !config_path.exists() {
        debug!(path = %config_path.display(), "No existing user config found");
        return (None, Vec::new());
    }

    let content = match std::fs::read_to_string(config_path) {
        Ok(c) => c,
        Err(e) => {
            debug!(error = %e, "Failed to read existing user config");
            return (None, Vec::new());
        }
    };

    let table: toml::Table = match content.parse() {
        Ok(t) => t,
        Err(e) => {
            debug!(error = %e, "Failed to parse existing user config as TOML");
            return (None, Vec::new());
        }
    };

    // Look for the [general] section where onboard writes its keys.
    let general = table.get("general").and_then(|v| v.as_table());

    let multiplexer = general
        .and_then(|g| g.get("multiplexer"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let agents = general
        .and_then(|g| g.get("agents"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect::<Vec<_>>())
        .unwrap_or_default();

    debug!(
        multiplexer = ?multiplexer,
        agents = ?agents,
        "Read existing onboard selections from config"
    );

    (multiplexer, agents)
}

/// Persist the onboarding selections to the user-scoped config file.
///
/// Uses a read-modify-write strategy:
/// 1. Read and parse the existing TOML (if any).
/// 2. Update only the `[general].multiplexer` and `[general].agents` keys.
/// 3. Write back atomically via temp-file + rename.
///
/// This ensures we do not clobber other configuration that may already exist
/// in the file.
pub fn persist_selections(selections: &OnboardSelections) -> Result<(), OnboardConfigError> {
    let paths = paths::discover_paths(None);
    let config_path = &paths.user;

    info!(
        path = %config_path.display(),
        multiplexer = %selections.multiplexer,
        agents = ?selections.agents,
        "Persisting onboard selections to user config"
    );

    // Ensure parent directory exists.
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| OnboardConfigError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }

    // Read existing content (or start from empty).
    let mut table: toml::Table = if config_path.exists() {
        let content = std::fs::read_to_string(config_path).map_err(|e| OnboardConfigError::Io {
            path: config_path.clone(),
            source: e,
        })?;
        content.parse().map_err(|e| OnboardConfigError::TomlParse {
            path: config_path.clone(),
            source: e,
        })?
    } else {
        toml::Table::new()
    };

    // Ensure the [general] section exists.
    let general = table
        .entry("general")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| OnboardConfigError::InvalidStructure {
            detail: "[general] key exists but is not a table".to_string(),
        })?;

    // Update the onboard-managed keys.
    general.insert(
        "multiplexer".to_string(),
        toml::Value::String(selections.multiplexer.clone()),
    );
    general.insert(
        "agents".to_string(),
        toml::Value::Array(
            selections.agents.iter().map(|a| toml::Value::String(a.clone())).collect(),
        ),
    );

    // Serialize back to TOML with a descriptive header.
    let serialized = toml::to_string_pretty(&table)
        .map_err(|e| OnboardConfigError::TomlSerialize { source: e })?;

    let mut output = String::new();
    writeln!(&mut output, "# Agent Harbor Configuration").unwrap();
    writeln!(
        &mut output,
        "# Updated by `ah onboard` — feel free to edit manually\n"
    )
    .unwrap();
    output.push_str(&serialized);

    // Atomic write: temp file in the same directory then rename.
    atomic_write(config_path, &output).map_err(|e| OnboardConfigError::Io {
        path: config_path.clone(),
        source: e,
    })?;

    info!("Onboard selections persisted successfully");
    Ok(())
}

/// Write `content` to `path` atomically using a temporary file + rename.
fn atomic_write(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write as IoWrite;

    let temp_path = path.with_extension("toml.tmp");
    let mut file = std::fs::File::create(&temp_path)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp_path, path)?;
    Ok(())
}

/// Return the user-scoped configuration file path.
///
/// Exposed for display purposes (e.g. telling the user where config was saved).
pub fn user_config_path() -> PathBuf {
    let paths = paths::discover_paths(None);
    paths.user
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Errors that can occur while persisting onboard configuration.
#[derive(Debug, thiserror::Error)]
pub enum OnboardConfigError {
    #[error("I/O error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },

    #[error("Failed to parse existing TOML config at {path}: {source}")]
    TomlParse {
        path: PathBuf,
        source: toml::de::Error,
    },

    #[error("Failed to serialize TOML: {source}")]
    TomlSerialize { source: toml::ser::Error },

    #[error("Invalid config structure: {detail}")]
    InvalidStructure { detail: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Helper: set `AH_HOME` to a temp dir so tests don't touch real config.
    fn with_temp_ah_home(f: impl FnOnce(&Path)) {
        let dir = TempDir::new().unwrap();
        // AH_HOME overrides user config path in config_core::paths.
        unsafe { std::env::set_var("AH_HOME", dir.path()) };
        f(dir.path());
        unsafe { std::env::remove_var("AH_HOME") };
    }

    #[test]
    fn test_persist_creates_new_config() {
        with_temp_ah_home(|dir| {
            let selections = OnboardSelections {
                multiplexer: "tmux".to_string(),
                agents: vec!["codex".to_string(), "claude-code".to_string()],
            };

            persist_selections(&selections).expect("persist should succeed");

            let config_path = dir.join("config.toml");
            assert!(config_path.exists(), "config file should be created");

            let content = std::fs::read_to_string(&config_path).unwrap();
            assert!(content.contains("[general]"));
            assert!(content.contains("multiplexer = \"tmux\""));
            assert!(content.contains("\"codex\""));
            assert!(content.contains("\"claude-code\""));
        });
    }

    #[test]
    fn test_persist_preserves_existing_keys() {
        with_temp_ah_home(|dir| {
            let config_path = dir.join("config.toml");
            std::fs::write(
                &config_path,
                "ui = \"tui\"\n\n[general]\ntheme = \"dark\"\n",
            )
            .unwrap();

            let selections = OnboardSelections {
                multiplexer: "zellij".to_string(),
                agents: vec!["gemini".to_string()],
            };

            persist_selections(&selections).expect("persist should succeed");

            let content = std::fs::read_to_string(&config_path).unwrap();
            // Existing key should be preserved.
            assert!(
                content.contains("ui = \"tui\""),
                "existing top-level key should be preserved"
            );
            assert!(
                content.contains("theme = \"dark\""),
                "existing [general] key should be preserved"
            );
            // New keys should be present.
            assert!(content.contains("multiplexer = \"zellij\""));
            assert!(content.contains("\"gemini\""));
        });
    }

    #[test]
    fn test_persist_updates_existing_onboard_keys() {
        with_temp_ah_home(|dir| {
            let config_path = dir.join("config.toml");
            std::fs::write(
                &config_path,
                "[general]\nmultiplexer = \"tmux\"\nagents = [\"codex\"]\n",
            )
            .unwrap();

            let selections = OnboardSelections {
                multiplexer: "screen".to_string(),
                agents: vec!["gemini".to_string(), "copilot".to_string()],
            };

            persist_selections(&selections).expect("persist should succeed");

            let content = std::fs::read_to_string(&config_path).unwrap();
            assert!(content.contains("multiplexer = \"screen\""));
            assert!(content.contains("\"gemini\""));
            assert!(content.contains("\"copilot\""));
            // Old values should be gone.
            assert!(!content.contains("multiplexer = \"tmux\""));
        });
    }

    #[test]
    fn test_read_existing_selections_from_config() {
        with_temp_ah_home(|dir| {
            let config_path = dir.join("config.toml");
            std::fs::write(
                &config_path,
                "[general]\nmultiplexer = \"zellij\"\nagents = [\"codex\", \"gemini\"]\n",
            )
            .unwrap();

            let (mux, agents) = read_existing_selections();
            assert_eq!(mux.as_deref(), Some("zellij"));
            assert_eq!(agents, vec!["codex", "gemini"]);
        });
    }

    #[test]
    fn test_read_existing_selections_no_config() {
        with_temp_ah_home(|_dir| {
            // No config file exists.
            let (mux, agents) = read_existing_selections();
            assert!(mux.is_none());
            assert!(agents.is_empty());
        });
    }
}
