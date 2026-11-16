// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract between a Manager launcher and the LLM API proxy for **prefix
//! normalization** (`specs/Active-Proxy.md` § "Prefix normalization (Manager
//! forks)", `specs/Manager-Agent.md` `FM-AREQ37`).
//!
//! A forked agent conversation can differ from its baseline early in its
//! requests, in details that carry no meaning for the Manager's question, and
//! the provider's prompt cache is keyed by the exact prefix. The proxy's
//! prefix-normalization stage rewrites such details back to the baseline's,
//! so the fork reads the baseline's cache. It is off unless the launcher hands
//! the session's capture proxy a [`PrefixNormalizationSpec`], and it applies
//! only the rules the spec names.
//!
//! The rules are a closed list, extended only by measurement. Production holds
//! the two that agy's decided mechanism (its in-process `ForkConversation`
//! fork) needs; the rules measured for Claude Code and Codex stay in the
//! proxy's test-only measurement build until a mechanism needs them.

use serde::{Deserialize, Serialize};

/// One prefix-normalization rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefixRule {
    /// agy's conversation identity: an agy conversation's system instruction
    /// names its own `Conversation ID: <uuid>` (and the artifact directory
    /// named by it), so a fork's system instruction differs from its
    /// parent's. The stage gives a later conversation with the same system
    /// instruction the first id it saw back.
    AgyConversationId,
    /// agy's fork notice: a `ForkConversation` fork sends one more user turn
    /// than its parent, a `<SYSTEM_MESSAGE>` holding a `<fork_notice>`, right
    /// before the fork's own question. The stage drops that turn.
    AgyForkNotice,
}

impl PrefixRule {
    /// The rule's name, as the spec and the proxy's ledger spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgyConversationId => "agy_conversation_id",
            Self::AgyForkNotice => "agy_fork_notice",
        }
    }
}

/// One session's prefix-normalization configuration, resolved by the
/// launcher: which rules the proxy applies to the session's requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrefixNormalizationSpec {
    /// The rules to apply, each at most once. Not empty: a launch that wants
    /// none passes no spec.
    pub rules: Vec<PrefixRule>,
}

/// Why a [`PrefixNormalizationSpec`] is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidPrefixNormalizationSpec {
    /// The spec names no rule.
    #[error("the prefix-normalization spec names no rule")]
    NoRules,
    /// The spec names a rule twice.
    #[error("the prefix-normalization spec names {0} twice")]
    Duplicate(&'static str),
}

impl PrefixNormalizationSpec {
    /// The spec for agy's decided Manager mechanism, the in-process fork
    /// (`FM-AREQ37`): both agy rules.
    pub fn agy_in_process_fork() -> Self {
        Self {
            rules: vec![PrefixRule::AgyConversationId, PrefixRule::AgyForkNotice],
        }
    }

    /// Parse and validate a spec from its JSON text (the launcher option); the
    /// error says what is wrong.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let spec: Self = serde_json::from_str(raw)
            .map_err(|error| format!("not a prefix-normalization spec: {error}"))?;
        spec.validated().map_err(|error| error.to_string())
    }

    /// Check the spec: at least one rule, none twice.
    pub fn validated(self) -> Result<Self, InvalidPrefixNormalizationSpec> {
        if self.rules.is_empty() {
            return Err(InvalidPrefixNormalizationSpec::NoRules);
        }
        for (index, rule) in self.rules.iter().enumerate() {
            if self.rules[..index].contains(rule) {
                return Err(InvalidPrefixNormalizationSpec::Duplicate(rule.as_str()));
            }
        }
        Ok(self)
    }

    /// Whether the spec names `rule`.
    pub fn applies(&self, rule: PrefixRule) -> bool {
        self.rules.contains(&rule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spec_names_its_rules_by_their_ledger_names() {
        let spec = PrefixNormalizationSpec::from_json(
            r#"{"rules":["agy_conversation_id","agy_fork_notice"]}"#,
        )
        .expect("valid");
        assert_eq!(spec, PrefixNormalizationSpec::agy_in_process_fork());
        assert!(spec.applies(PrefixRule::AgyForkNotice));
        let only_notice =
            PrefixNormalizationSpec::from_json(r#"{"rules":["agy_fork_notice"]}"#).expect("valid");
        assert!(!only_notice.applies(PrefixRule::AgyConversationId));
        assert_eq!(
            serde_json::to_string(&PrefixRule::AgyConversationId).expect("serializes"),
            format!("\"{}\"", PrefixRule::AgyConversationId.as_str())
        );
    }

    #[test]
    fn a_spec_without_rules_with_a_rule_twice_or_an_unknown_rule_is_refused() {
        assert!(PrefixNormalizationSpec::from_json(r#"{"rules":[]}"#).is_err());
        assert!(
            PrefixNormalizationSpec::from_json(
                r#"{"rules":["agy_fork_notice","agy_fork_notice"]}"#
            )
            .is_err()
        );
        // The measurement build's other rules are not production rules.
        assert!(
            PrefixNormalizationSpec::from_json(r#"{"rules":["claude_first_request_system"]}"#)
                .is_err()
        );
        assert!(
            PrefixNormalizationSpec::from_json(r#"{"rules":["agy_fork_notice"],"x":1}"#).is_err()
        );
        assert!(PrefixNormalizationSpec::from_json("{").is_err());
    }
}
