// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-session prompt snapshot.
//!
//! `specs/Enabled-Practices.md` § "Prompt assembly": assembly happens once per
//! session, at creation, and the session records the expanded prompt text, the
//! resolved Extension set with versions and the configuration origins, so the
//! instructions can be explained and reproduced. A resumed or forked session
//! reuses the snapshot; a sub-session inherits the parent's configuration
//! snapshot and Extension versions and assembles its own role's prompt from
//! them.

use std::collections::BTreeMap;

use ah_domain_types::AgentSoftware;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::role::RolePromptDelivery;

/// The snapshot format this crate writes.
pub const PROMPT_SNAPSHOT_FORMAT: u32 = 1;

/// The configuration subtrees a snapshot keeps for its sub-sessions: what
/// assembly reads (`prompts`), what selects a role's Extension set (`roles`,
/// `review_agents`) and the Extension enablement and options (`extensions`).
pub const SNAPSHOT_CONFIG_SECTIONS: &[&str] = &["extensions", "prompts", "review_agents", "roles"];

/// One Extension, by version identity.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExtensionVersion {
    /// The Extension name.
    pub name: String,
    /// Its declared version.
    pub version: String,
    /// The blake3 content address of its manifest and payload.
    pub content_hash: String,
}

/// One Extension of the session's role set, as assembly used it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotExtension {
    /// Its version identity.
    #[serde(flatten)]
    pub version: ExtensionVersion,
    /// Where its enablement came from (the origin of
    /// `extensions.<name>.enabled`, a launch selection, or inheritance).
    pub origin: String,
    /// The IDs of its fragments that contributed text, in assembly order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fragments: Vec<String>,
}

/// One role's per-role Extension selection on a task request
/// (`extras.roles.<role>`, EX14; `specs/Extensions.md` § "Launch wiring"):
/// what that role adds to and removes from the task's set, and the options its
/// `with` entries carry.
///
/// A snapshot records the selections of every role the request named, not
/// only its own role's, so a sub-session of another role assembles from the
/// selection its task request made for that role.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSelection {
    /// The role's `with` references (`name[@version]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// The role's `without` names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
    /// The options the role's `with` entries carry, by Extension name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, BTreeMap<String, String>>,
}

impl RoleSelection {
    /// The per-task option selections the role's Extensions are loaded with:
    /// the task's (`task`), then the role's own, a role value winning per key —
    /// so an Extension inherited from the task set keeps the task's override in
    /// the role unless the role sets that key itself.
    #[must_use]
    pub fn options_over(
        &self,
        task: &BTreeMap<String, BTreeMap<String, String>>,
    ) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut merged = task.clone();
        for (name, options) in &self.options {
            merged
                .entry(name.clone())
                .or_default()
                .extend(options.iter().map(|(key, value)| (key.clone(), value.clone())));
        }
        merged
    }
}

/// A session's assembled prompt and everything needed to explain and reproduce
/// it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSnapshot {
    /// [`PROMPT_SNAPSHOT_FORMAT`].
    pub format: u32,
    /// The session's role; empty for a launch without one (ANC-AREQ4), whose
    /// system text is the base prompt and the fragments that name no role.
    pub role: String,
    /// The delivery tier (`lite` or `full`).
    pub tier: String,
    /// The channel the system text travels on (`append`, `replace`,
    /// `assembly`).
    pub delivery: String,
    /// The system text: base prompt, `target = "base"` fragments, role prompt,
    /// `target = "role"` fragments.
    pub system_text: String,
    /// SHA-256 of [`system_text`](Self::system_text), hex.
    pub system_sha256: String,
    /// The `target = "task"` fragments, which go into the task turn.
    #[serde(default)]
    pub task_text: String,
    /// The base prompt reference that was loaded.
    pub base_reference: String,
    /// The role prompt reference that was loaded; empty for a launch without
    /// a role.
    pub role_reference: String,
    /// The role's resolved Extension set, with versions and origins.
    #[serde(default)]
    pub extensions: Vec<SnapshotExtension>,
    /// The task's Extension set, with versions — what a sub-session of another
    /// role resolves its own set from.
    #[serde(default)]
    pub task_extensions: Vec<ExtensionVersion>,
    /// The configuration subtrees ([`SNAPSHOT_CONFIG_SECTIONS`]) the prompt
    /// was assembled from, inherited by sub-sessions.
    #[serde(default)]
    pub config: serde_json::Value,
    /// The origin of each configuration key that shaped the prompt.
    #[serde(default)]
    pub config_origins: BTreeMap<String, String>,
    /// The per-task option selections the session was launched with, by
    /// Extension name (`--with name:key=value`, a task request's
    /// `with[].options`). They are not part of [`config`](Self::config), which
    /// holds only the stored per-scope values, so a sub-session that inherits
    /// this snapshot applies them from here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extension_options: BTreeMap<String, BTreeMap<String, String>>,
    /// The content of each admin `ah-db://` virtual file a fragment of the
    /// session's Extensions names, by reference, as the server read it at
    /// assembly. A sub-session inherits it, as it inherits the configuration,
    /// so a virtual file edited after the parent started does not reach it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub virtual_files: BTreeMap<String, String>,
    /// The task request's per-role selections, by role (`extras.roles`). Like
    /// [`extension_options`](Self::extension_options) they are task input no
    /// configuration section holds, so a sub-session of role `Y` applies
    /// `role_selections[Y]` from here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_selections: BTreeMap<String, RoleSelection>,
}

impl PromptSnapshot {
    /// The channel the system text travels on.
    ///
    /// # Errors
    ///
    /// Refuses a snapshot whose delivery token is unknown, rather than guess a
    /// channel for text that would then be delivered wrongly.
    pub fn delivery(&self) -> anyhow::Result<RolePromptDelivery> {
        RolePromptDelivery::from_token(&self.delivery).ok_or_else(|| {
            anyhow::anyhow!("prompt snapshot names unknown delivery '{}'", self.delivery)
        })
    }

    /// The channel the system text travels on for `agent`: the recorded one
    /// when the agent has it, else `assembly`.
    ///
    /// A server-assembled snapshot records the channel of the agent the server
    /// expected. If the agent that actually runs lacks it (a bridge with no
    /// system-prompt flag, say), handing the text to a flag the agent does not
    /// pass would deliver nothing; the universal fallback, the first user turn,
    /// still delivers it.
    ///
    /// # Errors
    ///
    /// As [`Self::delivery`].
    pub fn delivery_for(&self, agent: AgentSoftware) -> anyhow::Result<RolePromptDelivery> {
        Ok(match self.delivery()? {
            RolePromptDelivery::Append if agent.supports_append_system_prompt() => {
                RolePromptDelivery::Append
            }
            RolePromptDelivery::Replace if agent.supports_replace_system_prompt() => {
                RolePromptDelivery::Replace
            }
            _ => RolePromptDelivery::Assembly,
        })
    }

    /// The system prompt for `agent`'s own channel, with whether it is
    /// appended (`true`) or replaces the agent's own (`false`); `None` when the
    /// text rides the first user turn instead.
    ///
    /// # Errors
    ///
    /// As [`Self::delivery`].
    pub fn system_prompt_for(
        &self,
        agent: AgentSoftware,
    ) -> anyhow::Result<Option<(String, bool)>> {
        Ok(match self.delivery_for(agent)? {
            RolePromptDelivery::Append => Some((self.system_text.clone(), true)),
            RolePromptDelivery::Replace => Some((self.system_text.clone(), false)),
            RolePromptDelivery::Assembly => None,
        })
    }

    /// The text that goes in front of `agent`'s first user turn: the system
    /// text when it has no channel of its own, then the task fragments. `None`
    /// when there is none.
    ///
    /// # Errors
    ///
    /// As [`Self::delivery`].
    pub fn first_turn_preamble_for(&self, agent: AgentSoftware) -> anyhow::Result<Option<String>> {
        let mut parts: Vec<&str> = Vec::new();
        if self.delivery_for(agent)? == RolePromptDelivery::Assembly {
            parts.push(self.system_text.trim_end());
        }
        if !self.task_text.trim().is_empty() {
            parts.push(self.task_text.trim_end());
        }
        Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
    }

    /// `agent`'s first user turn for `prompt`:
    /// [`Self::first_turn_preamble_for`], then the prompt.
    ///
    /// # Errors
    ///
    /// As [`Self::delivery`].
    pub fn compose_first_turn_for(
        &self,
        agent: AgentSoftware,
        prompt: &str,
    ) -> anyhow::Result<String> {
        Ok(match self.first_turn_preamble_for(agent)? {
            Some(preamble) => format!("{preamble}\n\n{prompt}"),
            None => prompt.to_string(),
        })
    }

    /// Every Extension version this snapshot recorded (the task set and the
    /// role set), by name. A sub-session pins the Extensions it loads to these.
    #[must_use]
    pub fn recorded_versions(&self) -> BTreeMap<String, ExtensionVersion> {
        let mut versions: BTreeMap<String, ExtensionVersion> = self
            .task_extensions
            .iter()
            .map(|version| (version.name.clone(), version.clone()))
            .collect();
        for extension in &self.extensions {
            versions.insert(extension.version.name.clone(), extension.version.clone());
        }
        versions
    }

    /// Serialize to the JSON document a session records.
    ///
    /// # Errors
    ///
    /// Only when serialization fails, which a well-formed snapshot never does.
    pub fn to_json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    /// Parse a recorded snapshot, refusing a format this crate does not write
    /// and one whose text no longer matches its recorded hash.
    ///
    /// # Errors
    ///
    /// On malformed JSON, an unknown format, or a hash mismatch.
    pub fn from_json(json: &str) -> anyhow::Result<Self> {
        let snapshot: Self = serde_json::from_str(json)
            .map_err(|error| anyhow::anyhow!("malformed prompt snapshot: {error}"))?;
        anyhow::ensure!(
            snapshot.format == PROMPT_SNAPSHOT_FORMAT,
            "prompt snapshot format {} is not supported (expected {PROMPT_SNAPSHOT_FORMAT})",
            snapshot.format
        );
        anyhow::ensure!(
            sha256_hex(&snapshot.system_text) == snapshot.system_sha256,
            "prompt snapshot system text does not match its recorded hash"
        );
        snapshot.delivery()?;
        Ok(snapshot)
    }
}

/// SHA-256 of `text`, lowercase hex.
#[must_use]
pub fn sha256_hex(text: &str) -> String {
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

/// The [`SNAPSHOT_CONFIG_SECTIONS`] of a merged configuration document.
#[must_use]
pub fn config_sections(config: &serde_json::Value) -> serde_json::Value {
    let mut sections = serde_json::Map::new();
    for section in SNAPSHOT_CONFIG_SECTIONS {
        if let Some(value) = config.get(*section) {
            sections.insert((*section).to_string(), value.clone());
        }
    }
    serde_json::Value::Object(sections)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(delivery: &str) -> PromptSnapshot {
        let system_text = "BASE\n\nROLE\n".to_string();
        PromptSnapshot {
            format: PROMPT_SNAPSHOT_FORMAT,
            role: "reviewer".to_string(),
            tier: "lite".to_string(),
            delivery: delivery.to_string(),
            system_sha256: sha256_hex(&system_text),
            system_text,
            task_text: "TASK".to_string(),
            base_reference: "ah-lib://AH-lite-system-prompt.md".to_string(),
            role_reference: "ah-lib://roles/reviewer/lite-prompt.md".to_string(),
            extensions: Vec::new(),
            task_extensions: Vec::new(),
            config: serde_json::json!({}),
            config_origins: BTreeMap::new(),
            extension_options: BTreeMap::new(),
            virtual_files: BTreeMap::new(),
            role_selections: BTreeMap::from([(
                "implementation".to_string(),
                RoleSelection {
                    with: vec!["checklist@1.0.0".to_string()],
                    without: vec!["branch-rules".to_string()],
                    options: BTreeMap::from([(
                        "checklist".to_string(),
                        BTreeMap::from([("depth".to_string(), "deep".to_string())]),
                    )]),
                },
            )]),
        }
    }

    /// A role's options layer over the task's per Extension and per key: the
    /// role wins a key both set, and a key or Extension only one sets is kept.
    ///
    /// @tag ah-prompt-assembly
    /// @tag unit
    #[test]
    fn test_role_selection_options_layer_over_the_task() {
        let options = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect()
        };
        let task = BTreeMap::from([
            (
                "branch-rules".to_string(),
                options(&[("landing-branch", "task"), ("remote", "origin")]),
            ),
            ("lint".to_string(), options(&[("level", "strict")])),
        ]);
        let role = RoleSelection {
            with: vec!["branch-rules".to_string(), "checklist".to_string()],
            without: Vec::new(),
            options: BTreeMap::from([
                (
                    "branch-rules".to_string(),
                    options(&[("landing-branch", "role")]),
                ),
                ("checklist".to_string(), options(&[("depth", "deep")])),
            ]),
        };
        assert_eq!(
            role.options_over(&task),
            BTreeMap::from([
                (
                    "branch-rules".to_string(),
                    options(&[("landing-branch", "role"), ("remote", "origin")]),
                ),
                ("checklist".to_string(), options(&[("depth", "deep")])),
                ("lint".to_string(), options(&[("level", "strict")])),
            ])
        );
        assert_eq!(RoleSelection::default().options_over(&task), task);
    }

    /// A recorded snapshot round-trips, and one whose text no longer matches
    /// its hash, or whose format or delivery is unknown, is refused rather than
    /// delivered.
    ///
    /// @tag ah-prompt-assembly
    /// @tag unit
    #[test]
    fn test_snapshot_round_trips_and_refuses_tampering() {
        let original = snapshot("append");
        let json = original.to_json().expect("serialize");
        assert_eq!(PromptSnapshot::from_json(&json).expect("parse"), original);

        let mut tampered = original.clone();
        tampered.system_text.push_str("injected");
        let error = PromptSnapshot::from_json(&tampered.to_json().expect("serialize"))
            .expect_err("a hash mismatch is refused");
        assert!(error.to_string().contains("does not match"), "{error}");

        let mut future = original.clone();
        future.format = PROMPT_SNAPSHOT_FORMAT + 1;
        assert!(PromptSnapshot::from_json(&future.to_json().expect("json")).is_err());
        assert!(PromptSnapshot::from_json(&snapshot("sideways").to_json().expect("json")).is_err());
    }

    /// The recorded channel is used when the agent has it; otherwise the
    /// system text rides the first user turn, ahead of the task fragments.
    ///
    /// @tag ah-prompt-assembly
    /// @tag unit
    #[test]
    fn test_delivery_falls_back_to_the_first_turn_for_an_agent_without_the_channel() {
        let append = snapshot("append");
        assert_eq!(
            append.system_prompt_for(AgentSoftware::Claude).expect("delivery"),
            Some((append.system_text.clone(), true))
        );
        assert_eq!(
            append.compose_first_turn_for(AgentSoftware::Claude, "PROMPT").expect("turn"),
            "TASK\n\nPROMPT"
        );
        assert!(!AgentSoftware::Gemini.supports_append_system_prompt());
        assert_eq!(
            append.system_prompt_for(AgentSoftware::Gemini).expect("delivery"),
            None
        );
        assert_eq!(
            append.compose_first_turn_for(AgentSoftware::Gemini, "PROMPT").expect("turn"),
            "BASE\n\nROLE\n\nTASK\n\nPROMPT"
        );
        let replace = snapshot("replace");
        assert_eq!(
            replace.system_prompt_for(AgentSoftware::Claude).expect("delivery"),
            Some((replace.system_text.clone(), false))
        );
    }
}
