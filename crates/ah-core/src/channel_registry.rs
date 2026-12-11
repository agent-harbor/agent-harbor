// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-memory channel registry snapshot.
//!
//! Pre-M1 this module loaded/saved `.ah/channels.toml` from disk.  As of
//! M1 of the Telegram-Chat initiative, channel registrations live in the
//! database (the `channels` / `channel_secrets` tables, owned by the
//! `ah-bot-manager` crate).  The structs here are retained as a lean
//! in-memory snapshot so the existing `ChannelInboundDispatcher` and
//! `ChannelRouter::from_registry` consumer paths keep working unchanged:
//! callers populate a [`ChannelRegistry`] from the DB at dispatcher
//! startup and hand it to those consumers.
//!
//! The filesystem path helpers and TOML serialization have been removed
//! entirely — there is no longer any on-disk representation.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A registered channel configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelRegistration {
    /// Channel type (slack, telegram, email).
    pub channel_type: String,
    /// Channel-specific configuration (bot tokens, chat ids, etc.).
    ///
    /// When this registration was built from a DB row, the `bot_token` /
    /// secret value is the **plaintext** token decrypted from
    /// `channel_secrets` (it has to be, because the inner channel impl
    /// — `TelegramChannel`, `SlackChannel`, … — talks to the Bot API
    /// directly).  Callers must therefore keep this struct in process
    /// memory only.
    pub config: HashMap<String, String>,
    /// RFC3339 of registration time.
    pub registered_at: String,
}

/// In-memory registry of communication channels.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ChannelRegistry {
    /// One entry per channel type (`telegram`, `slack`, `email`, …).
    pub channels: HashMap<String, ChannelRegistration>,
}

impl ChannelRegistry {
    /// Insert (or overwrite) the registration for `channel_type`.
    pub fn join(&mut self, channel_type: &str, config: HashMap<String, String>) {
        let registration = ChannelRegistration {
            channel_type: channel_type.to_string(),
            config,
            registered_at: chrono::Utc::now().to_rfc3339(),
        };
        self.channels.insert(channel_type.to_string(), registration);
    }

    /// Remove the registration for `channel_type`, returning whether one
    /// existed.
    pub fn leave(&mut self, channel_type: &str) -> bool {
        self.channels.remove(channel_type).is_some()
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

    #[test]
    #[serial_test::parallel(env)]
    fn test_registry_join_and_leave() {
        let mut registry = ChannelRegistry::default();
        let mut config = HashMap::new();
        config.insert(
            "webhook_url".to_string(),
            "https://hooks.slack.com/xxx".to_string(),
        );
        registry.join("slack", config);
        assert_eq!(registry.channels.len(), 1);
        assert!(registry.channels.contains_key("slack"));
        assert_eq!(
            registry.channels["slack"].config["webhook_url"],
            "https://hooks.slack.com/xxx"
        );

        assert!(registry.leave("slack"));
        assert_eq!(registry.channels.len(), 0);
        assert!(!registry.leave("nonexistent"));
    }

    /// A registration's per-channel overrides are its own `config` entries, and one it does not
    /// pin is `None`: the agent ("Returns `None` when the channel registration didn't pin an
    /// agent — the dispatcher then falls back to its global default"), the workspace ("Returns
    /// `None` to defer to the server's default") and the model.
    #[test]
    #[serial_test::parallel(env)]
    fn registration_overrides_are_read_from_their_own_config_keys() {
        /// A registration's `config` entries, and its `[agent, workspace, model]` overrides.
        type Case = (
            &'static [(&'static str, &'static str)],
            [Option<&'static str>; 3],
        );
        let cases: [Case; 3] = [
            (
                &[
                    ("agent", "codex"),
                    ("workspace", "/srv/repo"),
                    ("model", "gpt-5.5"),
                    ("bot_token", "123:abc"),
                ],
                [Some("codex"), Some("/srv/repo"), Some("gpt-5.5")],
            ),
            (
                &[("workspace", "/srv/other")],
                [None, Some("/srv/other"), None],
            ),
            (&[("bot_token", "123:abc")], [None, None, None]),
        ];
        for (entries, expected) in cases {
            let channel = ChannelRegistration {
                channel_type: "telegram".to_string(),
                config: entries
                    .iter()
                    .map(|&(key, value)| (key.to_string(), value.to_string()))
                    .collect(),
                registered_at: "2026-01-01T00:00:00+00:00".to_string(),
            };
            assert_eq!(
                [channel.agent(), channel.workspace(), channel.model()],
                expected,
                "config: {entries:?}"
            );
        }
    }
}
