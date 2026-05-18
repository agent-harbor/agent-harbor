// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader phrase parsing for always-on voice prompts.

/// Configures the spoken prefix accepted by the voice command path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderPhraseConfig {
    /// Required leader token at the start of the utterance.
    pub leader: String,
    /// Required suffix after the leader token.
    pub suffix: String,
}

impl Default for LeaderPhraseConfig {
    fn default() -> Self {
        Self {
            leader: "Harbor".to_string(),
            suffix: "please".to_string(),
        }
    }
}

/// Why an utterance did not match the configured leader phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderPhraseRejectReason {
    /// The utterance did not start with the configured leader token.
    MissingLeader,
    /// The leader token was present but the required suffix was not.
    MissingSuffix,
    /// The leader phrase matched but no command text followed it.
    EmptyCommand,
    /// The leader or suffix config is empty.
    InvalidConfig,
}

/// Result of attempting to strip a leader phrase from an utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderPhraseResult {
    /// Command text after the leader phrase when accepted.
    pub command: Option<String>,
    /// Rejection reason when the utterance is not accepted.
    pub reject_reason: Option<LeaderPhraseRejectReason>,
}

impl LeaderPhraseResult {
    /// Return whether the utterance matched and produced non-empty command text.
    pub fn accepted(&self) -> bool {
        self.command.is_some() && self.reject_reason.is_none()
    }

    fn accepted_command(command: impl Into<String>) -> Self {
        Self {
            command: Some(command.into()),
            reject_reason: None,
        }
    }

    fn rejected(reason: LeaderPhraseRejectReason) -> Self {
        Self {
            command: None,
            reject_reason: Some(reason),
        }
    }
}

/// Strip the configured leader phrase from the start of an utterance.
///
/// The parser is intentionally narrow: it accepts the phrase only at the
/// beginning of the utterance, treats ASCII case as insignificant for the
/// leader and suffix, and tolerates punctuation/whitespace separators around
/// the phrase.
pub fn strip_leader_phrase(input: &str, config: &LeaderPhraseConfig) -> LeaderPhraseResult {
    let leader = config.leader.trim();
    let suffix = config.suffix.trim();
    if leader.is_empty() || suffix.is_empty() {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::InvalidConfig);
    }

    let utterance = input.trim_start();
    let Some(after_leader) = strip_token_prefix_ascii_case(utterance, leader) else {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::MissingLeader);
    };

    let after_leader = trim_phrase_separators(after_leader);
    let Some(after_suffix) = strip_token_prefix_ascii_case(after_leader, suffix) else {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::MissingSuffix);
    };

    let command = trim_phrase_separators(after_suffix).trim();
    if command.is_empty() {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::EmptyCommand);
    }

    LeaderPhraseResult::accepted_command(command)
}

fn strip_token_prefix_ascii_case<'a>(input: &'a str, token: &str) -> Option<&'a str> {
    let prefix = input.get(..token.len())?;
    if !prefix.eq_ignore_ascii_case(token) {
        return None;
    }

    let remainder = &input[token.len()..];
    if remainder.chars().next().is_some_and(is_token_body_char) {
        return None;
    }
    Some(remainder)
}

fn trim_phrase_separators(input: &str) -> &str {
    input.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || is_phrase_punctuation(ch))
}

fn is_phrase_punctuation(ch: char) -> bool {
    matches!(ch, ',' | '.' | ':' | ';' | '!' | '?' | '-')
}

fn is_token_body_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}
