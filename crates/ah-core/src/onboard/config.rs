// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration persistence for onboarding selections.
//!
//! Writes user's multiplexer and agent selections to the user-scoped
//! configuration file (`~/.config/agent-harbor/config.toml`). Preserves
//! existing configuration keys via read-modify-write.

use super::types::UserSelections;
use std::fmt::Write as FmtWrite;
use std::io;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Read existing selections from the user config if available.
///
/// Returns `None` values when no existing config or when keys are absent.
/// Allows wizard to pre-select previously configured values when re-running.
pub fn read_existing_selections() -> (Option<String>, Vec<String>) {
    let config_path = user_config_path();

    if !config_path.exists() {
        debug!(path = %config_path.display(), "No existing user config found");
        return (None, Vec::new());
    }

    let content = match std::fs::read_to_string(&config_path) {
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

    // Look for [general] section where onboard writes its keys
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

/// Persist onboarding selections to the user-scoped config file.
///
/// Uses read-modify-write strategy:
/// 1. Read and parse existing TOML (if any)
/// 2. Update only `[general].multiplexer` and `[general].agents` keys
/// 3. Write back atomically via temp-file + rename
///
/// This ensures other configuration is not clobbered.
pub fn persist_selections(selections: &UserSelections) -> Result<(), OnboardConfigError> {
    let config_path = user_config_path();

    info!(
        path = %config_path.display(),
        multiplexer = %selections.multiplexer,
        agents = ?selections.agents,
        "Persisting onboard selections to user config"
    );

    // Ensure parent directory exists
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| OnboardConfigError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }

    // Read existing content (or start from empty)
    let mut table: toml::Table = if config_path.exists() {
        let content =
            std::fs::read_to_string(&config_path).map_err(|e| OnboardConfigError::Io {
                path: config_path.clone(),
                source: e,
            })?;
        content.parse().map_err(|e| OnboardConfigError::TomlParse {
            path: config_path.clone(),
            source: Box::new(e),
        })?
    } else {
        toml::Table::new()
    };

    // Ensure [general] section exists
    let general = table
        .entry("general")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| OnboardConfigError::InvalidStructure {
            detail: "[general] key exists but is not a table".to_string(),
        })?;

    // Update onboard-managed keys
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

    // Serialize back to TOML with header
    let serialized =
        toml::to_string_pretty(&table).map_err(|e| OnboardConfigError::TomlSerialize {
            source: Box::new(e),
        })?;

    let mut output = String::new();
    writeln!(&mut output, "# Agent Harbor Configuration").unwrap();
    writeln!(
        &mut output,
        "# Updated by `ah onboard` — feel free to edit manually\n"
    )
    .unwrap();
    output.push_str(&serialized);

    // Atomic write: temp file then rename
    atomic_write(&config_path, &output).map_err(|e| OnboardConfigError::Io {
        path: config_path.clone(),
        source: e,
    })?;

    info!("Onboard selections persisted successfully");
    Ok(())
}

/// Write content to path atomically using temp file + rename.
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

/// Return user-scoped configuration file path.
///
/// For now, uses simple logic. In future, could use config-core if needed.
pub fn user_config_path() -> PathBuf {
    // AH_HOME override for testing
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("config.toml");
    }

    // Standard config path
    if let Some(config_dir) = dirs::config_dir() {
        config_dir.join("agent-harbor").join("config.toml")
    } else {
        // Fallback
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".config")
            .join("agent-harbor")
            .join("config.toml")
    }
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
        source: Box<toml::de::Error>,
    },

    #[error("Failed to serialize TOML: {source}")]
    TomlSerialize { source: Box<toml::ser::Error> },

    #[error("Invalid config structure: {detail}")]
    InvalidStructure { detail: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_persist_creates_new_config() {
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        let selections = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["codex".to_string(), "claude-code".to_string()],
        };

        persist_selections(&selections).expect("persist should succeed");

        let config_path = user_config_path();
        assert!(config_path.exists(), "config file should be created");

        let content = std::fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("[general]"));
        assert!(content.contains("multiplexer = \"tmux\""));
        assert!(content.contains("\"codex\""));
        assert!(content.contains("\"claude-code\""));

        std::env::remove_var("AH_HOME");
    }

    #[test]
    fn test_persist_preserves_existing_keys() {
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        let config_path = user_config_path();
        std::fs::write(
            &config_path,
            "ui = \"tui\"\n\n[general]\ntheme = \"dark\"\n",
        )
        .unwrap();

        let selections = UserSelections {
            multiplexer: "zellij".to_string(),
            agents: vec!["gemini".to_string()],
        };

        persist_selections(&selections).expect("persist should succeed");

        let content = std::fs::read_to_string(&config_path).unwrap();
        assert!(
            content.contains("ui = \"tui\""),
            "existing top-level key should be preserved"
        );
        assert!(
            content.contains("theme = \"dark\""),
            "existing [general] key should be preserved"
        );
        assert!(content.contains("multiplexer = \"zellij\""));
        assert!(content.contains("\"gemini\""));

        std::env::remove_var("AH_HOME");
    }

    #[test]
    fn test_read_existing_selections() {
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        let config_path = user_config_path();
        std::fs::write(
            &config_path,
            "[general]\nmultiplexer = \"zellij\"\nagents = [\"codex\", \"gemini\"]\n",
        )
        .unwrap();

        let (mux, agents) = read_existing_selections();
        assert_eq!(mux.as_deref(), Some("zellij"));
        assert_eq!(agents, vec!["codex", "gemini"]);

        std::env::remove_var("AH_HOME");
    }

    #[test]
    fn test_read_existing_selections_no_config() {
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        // No config file exists
        let (mux, agents) = read_existing_selections();
        assert!(mux.is_none());
        assert!(agents.is_empty());

        std::env::remove_var("AH_HOME");
    }
}
