// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scripted-agent scenario format.
//!
//! `E2E-Long-Horizon-Testing-Design.md` defines coordinated scenarios at the
//! LLM-API layer: roles, turns, and `prompt_contains` matching. The generation
//! and refinement loops do not reach an LLM API directly — they shell out to a
//! third-party agent CLI through `ah ask` (`parallel_query::agent_cli_invocation`)
//! — so these scenarios script that seam instead, keeping the same shape.
//!
//! A scenario is a list of rules. Each rule matches on substrings of the prompt
//! the loop sent and supplies the agent's stdout. Rules carry an independent
//! turn counter so one rule can answer differently on later invocations, which
//! is what lets a refinement campaign actually converge instead of looping
//! forever on the same finding.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct Scenario {
    pub meta: Meta,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Meta {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Loop modes this scenario drives, e.g. `spec-new-quick`.
    #[serde(default)]
    pub modes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    /// Stable identity for this rule's turn counter.
    pub id: String,
    /// Every substring here must appear in the prompt for the rule to match.
    #[serde(default)]
    pub prompt_contains: Vec<String>,
    /// None of these may appear. Used to split two prompts that share a header.
    #[serde(default)]
    pub prompt_excludes: Vec<String>,
    /// Responses by invocation number. The last entry repeats once exhausted,
    /// so a rule that must eventually go quiet ends with a clean response.
    pub responses: Vec<String>,
    /// Write the response to the file named by this prompt marker instead of
    /// stdout. The apply step launches an editing agent whose stdout is
    /// ignored — the edit itself is the output.
    #[serde(default)]
    pub write_to_target_after: Option<String>,
}

impl Scenario {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading scenario {}", path.display()))?;
        serde_yaml::from_str(&text).with_context(|| format!("parsing scenario {}", path.display()))
    }

    /// The first rule whose matchers all hold for `prompt`.
    pub fn match_rule(&self, prompt: &str) -> Option<&Rule> {
        self.rules.iter().find(|rule| {
            rule.prompt_contains.iter().all(|needle| prompt.contains(needle.as_str()))
                && !rule.prompt_excludes.iter().any(|needle| prompt.contains(needle.as_str()))
        })
    }
}

impl Rule {
    /// The response for invocation `turn` (1-based), repeating the last one.
    pub fn response_for(&self, turn: usize) -> &str {
        let index = turn.saturating_sub(1).min(self.responses.len().saturating_sub(1));
        self.responses.get(index).map(String::as_str).unwrap_or("")
    }
}

/// Read the line following `marker` in `prompt`.
///
/// The apply prompt names its target file on the line after a heading; the
/// scripted agent edits that file the way a real coding agent would.
pub fn line_after_marker(prompt: &str, marker: &str) -> Option<String> {
    let mut lines = prompt.lines();
    while let Some(line) = lines.next() {
        if line.trim() == marker {
            for candidate in lines.by_ref() {
                let trimmed = candidate.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario() -> Scenario {
        serde_yaml::from_str(
            r##"
meta:
  name: t
rules:
  - id: review-alpha
    prompt_contains: ["# External Design Review", "alpha"]
    responses: ["first", "second", "clean"]
  - id: review-other
    prompt_contains: ["# External Design Review"]
    prompt_excludes: ["alpha"]
    responses: ["clean"]
"##,
        )
        .unwrap()
    }

    #[test]
    fn matches_the_first_rule_whose_matchers_all_hold() {
        let s = scenario();
        assert_eq!(
            s.match_rule("# External Design Review as alpha").unwrap().id,
            "review-alpha"
        );
        assert_eq!(
            s.match_rule("# External Design Review as beta").unwrap().id,
            "review-other"
        );
        assert!(s.match_rule("something else").is_none());
    }

    #[test]
    fn an_exclusion_prevents_a_broader_rule_from_swallowing_a_narrower_prompt() {
        let s = scenario();
        // Without `prompt_excludes`, the beta prompt would also match the alpha
        // rule's header and the two reviewers would never differ.
        assert_eq!(
            s.match_rule("# External Design Review beta").unwrap().id,
            "review-other"
        );
    }

    #[test]
    fn responses_advance_then_repeat_the_last() {
        let s = scenario();
        let rule = s.match_rule("# External Design Review alpha").unwrap();
        assert_eq!(rule.response_for(1), "first");
        assert_eq!(rule.response_for(2), "second");
        assert_eq!(rule.response_for(3), "clean");
        // A campaign that runs longer than the script must keep getting the
        // clean answer, or it would never converge.
        assert_eq!(rule.response_for(9), "clean");
    }

    #[test]
    fn reads_the_line_after_a_marker() {
        let prompt = "## Target File (edit this file in place)\n\nspecs/Architecture.md\n\nrest";
        assert_eq!(
            line_after_marker(prompt, "## Target File (edit this file in place)").as_deref(),
            Some("specs/Architecture.md")
        );
        assert_eq!(line_after_marker(prompt, "## Missing"), None);
    }
}
