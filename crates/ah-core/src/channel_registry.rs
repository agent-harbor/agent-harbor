// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel registry: persists communication channel configurations.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A registered channel configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelRegistration {
    /// Channel type (slack, telegram, email)
    pub channel_type: String,
    /// Channel-specific configuration
    pub config: HashMap<String, String>,
    /// When the channel was registered
    pub registered_at: String,
}

/// Registry of communication channels for a workspace.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ChannelRegistry {
    pub channels: HashMap<String, ChannelRegistration>,
}

impl ChannelRegistry {
    /// Load the registry from a workspace path.
    pub fn load(workspace_root: &Path) -> Self {
        let path = Self::registry_path(workspace_root);
        if path.exists() {
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            toml::from_str(&content).unwrap_or_default()
        } else {
            Self::default()
        }
    }

    /// Save the registry to disk.
    pub fn save(&self, workspace_root: &Path) -> std::io::Result<()> {
        let path = Self::registry_path(workspace_root);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content =
            toml::to_string_pretty(self).map_err(|e| std::io::Error::other(e.to_string()))?;
        std::fs::write(&path, content)
    }

    /// Register a channel.
    pub fn join(&mut self, channel_type: &str, config: HashMap<String, String>) {
        let registration = ChannelRegistration {
            channel_type: channel_type.to_string(),
            config,
            registered_at: chrono::Utc::now().to_rfc3339(),
        };
        self.channels.insert(channel_type.to_string(), registration);
    }

    /// Unregister a channel.
    pub fn leave(&mut self, channel_type: &str) -> bool {
        self.channels.remove(channel_type).is_some()
    }

    fn registry_path(workspace_root: &Path) -> PathBuf {
        workspace_root.join(".ah/channels.toml")
    }
}

impl ChannelRegistration {
    /// Agent identifier (e.g. `"claude"`, `"codex"`, `"mock-agent"`) that the
    /// inbound chat dispatcher should spawn when this channel receives a
    /// message.  Returns `None` when the channel registration didn't pin an
    /// agent — the dispatcher then falls back to its global default.
    pub fn agent(&self) -> Option<&str> {
        self.config.get("agent").map(String::as_str)
    }

    /// Workspace path the dispatcher should run the agent in.  Returns
    /// `None` to defer to the server's default.
    pub fn workspace(&self) -> Option<&str> {
        self.config.get("workspace").map(String::as_str)
    }

    /// Model override passed to the agent at spawn time.
    pub fn model(&self) -> Option<&str> {
        self.config.get("model").map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_registry_save_load_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".ah")).unwrap();

        let mut registry = ChannelRegistry::default();
        let mut config = HashMap::new();
        config.insert(
            "webhook_url".to_string(),
            "https://hooks.slack.com/xxx".to_string(),
        );
        registry.join("slack", config);

        registry.save(root).unwrap();

        let loaded = ChannelRegistry::load(root);
        assert_eq!(loaded.channels.len(), 1);
        assert!(loaded.channels.contains_key("slack"));
        assert_eq!(
            loaded.channels["slack"].config["webhook_url"],
            "https://hooks.slack.com/xxx"
        );
    }

    #[test]
    fn test_registry_leave() {
        let mut registry = ChannelRegistry::default();
        registry.join("slack", HashMap::new());
        assert_eq!(registry.channels.len(), 1);

        assert!(registry.leave("slack"));
        assert_eq!(registry.channels.len(), 0);

        assert!(!registry.leave("nonexistent"));
    }

    #[test]
    fn test_registry_load_missing_file() {
        let tmp = TempDir::new().unwrap();
        let registry = ChannelRegistry::load(tmp.path());
        assert!(registry.channels.is_empty());
    }
}
