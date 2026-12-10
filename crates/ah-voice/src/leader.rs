// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader phrase parsing for always-on voice prompts.
//!
//! This is a parser, not a gate. An accepted leader phrase says only that an
//! utterance was addressed to Agent Harbor; it never implies a commit. What an
//! always-on listener hears is ambient input, which a call, a visitor, a video
//! or a recording can produce as well as the user, so the command text it
//! yields must not be committed until it has been read back and confirmed
//! through [`crate::ambient_commit`].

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
    ///
    /// Accepted means addressed to Agent Harbor, not confirmed: see
    /// [`strip_leader_phrase`].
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

impl LeaderPhraseConfig {
    /// Split a spoken phrase such as `"Harbor, please"` into its leader
    /// (every word but the last) and suffix (the last word).
    pub fn from_phrase(phrase: &str) -> Option<Self> {
        let words: Vec<&str> = words_of(phrase).collect();
        let (suffix, leader) = words.split_last()?;
        if leader.is_empty() {
            return None;
        }
        Some(Self {
            leader: leader.join(" "),
            suffix: (*suffix).to_owned(),
        })
    }
}

/// Words a transcript may open with before the leader ("Hey Harbor, please").
const FILLER_WORDS: &[&str] = &["hey", "hi", "ok", "okay", "so", "um", "uh", "oh", "and"];
const MAX_FILLER_WORDS: usize = 2;

/// Strip the configured leader phrase from the start of an utterance.
///
/// The phrase must open the utterance, after at most two filler words
/// ("Hey", "OK", "Um"). Words compare case-insensitively with punctuation and
/// whitespace between them ignored, and a word of five or more letters may
/// differ by one edit, so transcription variants such as "Harbour" or a
/// dropped letter still match.
///
/// The command it returns is what the speaker asked for, never permission to
/// do it: this function never implies a commit. A command heard by an
/// always-on listener must go to
/// [`crate::ambient_commit::AmbientCommitGate::propose`], and a task may be
/// created from it only through the
/// [`crate::ambient_commit::ConfirmedAmbientCommit`] that a confirmation of
/// its read-back yields.
pub fn strip_leader_phrase(input: &str, config: &LeaderPhraseConfig) -> LeaderPhraseResult {
    let leader: Vec<&str> = words_of(&config.leader).collect();
    let suffix: Vec<&str> = words_of(&config.suffix).collect();
    if leader.is_empty() || suffix.is_empty() {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::InvalidConfig);
    }

    let mut utterance = trim_phrase_separators(input.trim_start());
    let mut after_leader = match_words(utterance, &leader);
    let mut skipped = 0;
    while after_leader.is_none() && skipped < MAX_FILLER_WORDS {
        let Some((word, rest)) = next_word(utterance) else {
            break;
        };
        if !FILLER_WORDS.contains(&word.to_ascii_lowercase().as_str()) {
            break;
        }
        utterance = trim_phrase_separators(rest);
        skipped += 1;
        after_leader = match_words(utterance, &leader);
    }
    let Some(after_leader) = after_leader else {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::MissingLeader);
    };

    let Some(after_suffix) = match_words(after_leader, &suffix) else {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::MissingSuffix);
    };

    let command = trim_phrase_separators(after_suffix).trim();
    if command.is_empty() {
        return LeaderPhraseResult::rejected(LeaderPhraseRejectReason::EmptyCommand);
    }

    LeaderPhraseResult::accepted_command(command)
}

/// Match `expected` word by word at the start of `input`; returns the text
/// after the last matched word.
fn match_words<'a>(input: &'a str, expected: &[&str]) -> Option<&'a str> {
    let mut rest = input;
    for want in expected {
        let (word, after) = next_word(trim_phrase_separators(rest))?;
        if !words_match(word, want) {
            return None;
        }
        rest = after;
    }
    Some(rest)
}

/// The next word of `input` (which must start at it) and the text after it.
fn next_word(input: &str) -> Option<(&str, &str)> {
    let end = input
        .char_indices()
        .find(|(_, ch)| !is_word_char(*ch))
        .map_or(input.len(), |(index, _)| index);
    (end > 0).then(|| (&input[..end], &input[end..]))
}

fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !is_word_char(ch)).filter(|word| !word.is_empty())
}

fn words_match(heard: &str, want: &str) -> bool {
    let heard = heard.to_lowercase();
    let want = want.to_lowercase();
    if heard == want {
        return true;
    }
    want.chars().count() >= 5 && edit_distance_at_most_one(&heard, &want)
}

fn edit_distance_at_most_one(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    if long.len() - short.len() > 1 {
        return false;
    }
    let mut i = 0;
    let mut j = 0;
    let mut edited = false;
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
            continue;
        }
        if edited {
            return false;
        }
        edited = true;
        if short.len() == long.len() {
            i += 1;
        }
        j += 1;
    }
    true
}

fn trim_phrase_separators(input: &str) -> &str {
    input.trim_start_matches(|ch: char| !is_word_char(ch))
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '\''
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(input: &str) -> Option<String> {
        strip_leader_phrase(input, &LeaderPhraseConfig::default()).command
    }

    #[test]
    fn accepts_the_phrase_however_it_is_transcribed() {
        for heard in [
            "Harbor, please fix the login test.",
            "harbor please fix the login test.",
            "Harbor. Please fix the login test.",
            "Harbour, please, fix the login test.",
            "Hey Harbor, please fix the login test.",
            "Um, okay, Harbor please: fix the login test.",
            "  - Harbor, please fix the login test.",
        ] {
            assert_eq!(
                command(heard).as_deref(),
                Some("fix the login test."),
                "{heard}"
            );
        }
    }

    #[test]
    fn rejects_other_speech() {
        for (heard, reason) in [
            (
                "Please fix the login test.",
                LeaderPhraseRejectReason::MissingLeader,
            ),
            (
                "Could you ask Harbor, please",
                LeaderPhraseRejectReason::MissingLeader,
            ),
            (
                "Harbor fix the login test.",
                LeaderPhraseRejectReason::MissingSuffix,
            ),
            ("Harbor, please.", LeaderPhraseRejectReason::EmptyCommand),
            (
                "Harvard, please fix it.",
                LeaderPhraseRejectReason::MissingLeader,
            ),
            (
                "Hey so um Harbor, please fix it.",
                LeaderPhraseRejectReason::MissingLeader,
            ),
        ] {
            let result = strip_leader_phrase(heard, &LeaderPhraseConfig::default());
            assert_eq!(result.reject_reason, Some(reason), "{heard}");
        }
    }

    #[test]
    fn supports_custom_and_multi_word_leaders() {
        let config = LeaderPhraseConfig::from_phrase("Hey Jarvis, please").expect("phrase");
        assert_eq!(config.leader, "Hey Jarvis");
        assert_eq!(config.suffix, "please");
        assert_eq!(
            strip_leader_phrase("Hey, Jarvis, please open the PR", &config)
                .command
                .as_deref(),
            Some("open the PR")
        );
        assert_eq!(LeaderPhraseConfig::from_phrase("please"), None);
    }
}
