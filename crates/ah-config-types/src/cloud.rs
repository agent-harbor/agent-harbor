// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[cloud]` section: `ah cloud`, the Claude Code for web integration
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)",
//! "Reaching the hub"; `specs/Configuration.md`).
//!
//! ```toml
//! [cloud]
//! registry-server = ""   # the [servers.<name>] holding the hub's registry; empty = local only
//!
//! [cloud.events]          # the `ah cloud watch` event sinks (CLD-M4)
//! silent-after = "30m"
//! coordinator-command = ["sh", "-c", "ai --record-event --type \"$AH_CLOUD_EVENT_KIND\" --summary \"$AH_CLOUD_EVENT_SUMMARY\""]
//! attention-log = "~/.local/state/fleet-attention/cloud-mgr/events.log"
//! limit-follow-up = true
//!
//! [[cloud.approval.rules]] # what `ah cloud approve` may allow (CLD-M4)
//! repo = "github.com/metacraft-labs/accounting-pm"
//! tools = ["Bash"]
//! commands = ["cargo test", "cargo test *"]
//! auto = false
//! ```
//!
//! The whole section is read from the user configuration only (as
//! `credentials.account-limits.sync-server` is): a repository's
//! `.agents/config.toml` does not choose where this device's session
//! records go, which commands the watcher runs, or what a cloud session of
//! that same repository may be allowed to run. `registry-server` names a
//! `[servers.<name>]` catalog entry, never a URL. Spec:
//! `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: events and waiting
//! states (CLD-M4)".

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The section's top-level key.
pub const SECTION: &str = "cloud";

/// The dotted key of [`CloudConfig::registry_server`].
pub const REGISTRY_SERVER_KEY: &str = "cloud.registry-server";

/// The `[cloud]` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudConfig {
    /// The `[servers.<name>]` whose cloud-session registry this device shares
    /// its records with and reads with `ah cloud list --registry`; empty or
    /// absent is none (the registry is local only).
    ///
    /// Key: `cloud.registry-server`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_server: Option<String>,

    /// The `ah cloud watch` event sinks and timings.
    ///
    /// Key: `cloud.events`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<CloudEventsConfig>,

    /// The repository policy `ah cloud approve` and the watcher's automatic
    /// answers apply.
    ///
    /// Key: `cloud.approval`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<CloudApprovalConfig>,
}

/// `[cloud.events]`: where `ah cloud watch` delivers its events, and its
/// timings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudEventsConfig {
    /// How long a running session may show no new event before it is
    /// published as silent (a duration such as `30m`; default `30m`).
    ///
    /// Key: `cloud.events.silent-after`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_after: Option<String>,

    /// The coordinator sink: an argv list run once per event, with no shell,
    /// the event JSON on stdin and `AH_CLOUD_EVENT_KIND`,
    /// `AH_CLOUD_EVENT_SUMMARY`, `AH_CLOUD_SESSION_ID` and
    /// `AH_CLOUD_BATCH_ID` in its environment. Absent is the default sink,
    /// the fleet's `ai --record-event` when `ai` is on `PATH`; an empty list
    /// turns the sink off.
    ///
    /// Key: `cloud.events.coordinator-command`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_command: Option<Vec<String>>,

    /// The fleet-attention sink: the `events.log` file a fleet-attention
    /// manager reads (a leading `~/` is the home directory). Empty or absent
    /// is none.
    ///
    /// Key: `cloud.events.attention-log`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_log: Option<String>,

    /// Whether a `waiting-limit` session gets the follow-up message once its
    /// reset time passed (default `true`).
    ///
    /// Key: `cloud.events.limit-follow-up`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_follow_up: Option<bool>,
}

/// `[cloud.approval]`: the rules under which a pending tool approval of a
/// cloud session may be allowed. No rule allows nothing; denying is always
/// allowed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudApprovalConfig {
    /// The rules, first match wins.
    ///
    /// Key: `cloud.approval.rules`
    #[serde(default)]
    pub rules: Vec<CloudApprovalRule>,
}

/// One `[[cloud.approval.rules]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudApprovalRule {
    /// The repository as `host/owner/name` (`github.com/org/repo`), or
    /// `host/owner/*` for every repository of the owner.
    pub repo: String,
    /// The tools this rule may approve (`Bash`, `Edit`, …).
    #[serde(default)]
    pub tools: Vec<String>,
    /// For a shell tool: the patterns the whole command must match (`*` is
    /// any run of characters, and never matches a shell control character
    /// unless the pattern is exactly `*`).
    #[serde(default)]
    pub commands: Vec<String>,
    /// Whether `ah cloud watch` answers a matching request itself.
    #[serde(default)]
    pub auto: bool,
}

impl CloudConfig {
    /// The configured registry server: the trimmed name, `None` when unset
    /// or empty.
    pub fn registry_server(&self) -> Option<&str> {
        self.registry_server.as_deref().map(str::trim).filter(|name| !name.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_and_approval_rules_parse_and_refuse_unknown_keys() {
        let config: CloudConfig = toml::from_str(
            r#"
            [events]
            silent-after = "45m"
            coordinator-command = ["true"]
            attention-log = "~/a.log"
            limit-follow-up = false

            [[approval.rules]]
            repo = "github.com/o/r"
            tools = ["Bash"]
            commands = ["cargo test *"]
            auto = true
            "#,
        )
        .unwrap();
        let events = config.events.unwrap();
        assert_eq!(events.silent_after.as_deref(), Some("45m"));
        assert_eq!(events.limit_follow_up, Some(false));
        let rules = config.approval.unwrap().rules;
        assert_eq!(rules.len(), 1);
        assert!(rules[0].auto);
        assert!(toml::from_str::<CloudConfig>("[events]\nsilent = \"1m\"").is_err());
        assert!(
            toml::from_str::<CloudConfig>("[[approval.rules]]\nrepo = \"x\"\nallow = 1").is_err()
        );
    }

    #[test]
    fn an_empty_registry_server_is_local_only() {
        let config: CloudConfig = toml::from_str("registry-server = \"  \"").unwrap();
        assert_eq!(config.registry_server(), None);
        let config: CloudConfig = toml::from_str("registry-server = \" hub \"").unwrap();
        assert_eq!(config.registry_server(), Some("hub"));
        assert!(toml::from_str::<CloudConfig>("registry-servr = \"hub\"").is_err());
    }
}
