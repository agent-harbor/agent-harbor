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
use std::collections::HashMap;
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
    /// Treat the response as a set of `<<<FILE …>>>` blocks and write each one,
    /// instead of printing it.
    ///
    /// An EDITING agent's output is the edit, and which files it edits is its
    /// own decision — an ah-lib apply prompt names a findings document and
    /// leaves the agent to resolve the paths from it, so there is no single
    /// "target file" line to anchor on. A scripted editing agent therefore has
    /// to be able to name the files it writes, which is what a block does.
    #[serde(default)]
    pub write_files: bool,
    /// Values lifted out of the prompt and substituted into the response as
    /// `{{NAME}}` before it is printed or written.
    ///
    /// Several loop phases tell the agent to write a report at a path the LOOP
    /// chose — `review-1.json`, `supervision.json`, `consolidation.json` — under
    /// a per-round directory inside a temporary workspace. A scenario cannot
    /// spell that path out, so it reads it back off the prompt that carries it.
    #[serde(default)]
    pub capture: HashMap<String, Capture>,
}

/// A substring of the prompt, delimited by two literals.
///
/// Literal delimiters rather than a regex: every prompt that names an output
/// path names it the same way (`Write `…`:`), and a scenario is easier to read —
/// and to keep honest against a prompt that changes — when the anchor is the
/// prompt's own words.
#[derive(Debug, Clone, Deserialize)]
pub struct Capture {
    /// The literal the value follows. The FIRST occurrence wins.
    pub after: String,
    /// The literal that ends the value.
    pub before: String,
}

impl Capture {
    /// The captured value, or `None` when the prompt does not carry it.
    pub fn find(&self, prompt: &str) -> Option<String> {
        let start = prompt.find(&self.after)? + self.after.len();
        let rest = &prompt[start..];
        let end = rest.find(&self.before)?;
        Some(rest[..end].to_string())
    }
}

/// One file an editing rule writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlock {
    /// Workspace-relative (or absolute) path.
    pub path: String,
    pub content: String,
}

/// Parse `<<<FILE path>>> … <<<END FILE>>>` blocks out of a response.
///
/// Everything outside a block is ignored, so a scripted editing agent can carry
/// a human-readable preamble the way a real one does.
pub fn parse_file_blocks(response: &str) -> Result<Vec<FileBlock>> {
    const OPEN: &str = "<<<FILE ";
    const CLOSE: &str = "<<<END FILE>>>";

    let mut blocks = Vec::new();
    let mut open: Option<(String, Vec<&str>)> = None;
    for line in response.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(OPEN) {
            let path = rest
                .strip_suffix(">>>")
                .ok_or_else(|| anyhow::anyhow!("unterminated file-block header: {trimmed}"))?
                .trim()
                .to_string();
            anyhow::ensure!(open.is_none(), "nested file block for {path}");
            anyhow::ensure!(!path.is_empty(), "file block with no path");
            open = Some((path, Vec::new()));
        } else if trimmed == CLOSE {
            let (path, lines) = open
                .take()
                .ok_or_else(|| anyhow::anyhow!("{CLOSE} with no matching {}", OPEN.trim()))?;
            let mut content = lines.join("\n");
            if !content.is_empty() {
                content.push('\n');
            }
            blocks.push(FileBlock { path, content });
        } else if let Some((_, lines)) = open.as_mut() {
            lines.push(line);
        }
    }
    anyhow::ensure!(open.is_none(), "file block was never closed");
    anyhow::ensure!(
        !blocks.is_empty(),
        "a `write_files` rule produced no file blocks"
    );
    Ok(blocks)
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

    /// The response for `turn` with every declared capture substituted in.
    ///
    /// A capture that the prompt does not carry is an ERROR rather than an empty
    /// substitution: the loop asked for a report at a path this rule could not
    /// find, and writing it somewhere else would leave the loop reporting a
    /// missing file with no explanation.
    pub fn resolved_response(&self, turn: usize, prompt: &str) -> Result<String> {
        let mut response = self.response_for(turn).to_string();
        for (name, capture) in &self.capture {
            let value = capture.find(prompt).ok_or_else(|| {
                anyhow::anyhow!(
                    "rule `{}` captures {name} between {:?} and {:?}, which this prompt does not \
                     contain",
                    self.id,
                    capture.after,
                    capture.before
                )
            })?;
            response = response.replace(&format!("{{{{{name}}}}}"), &value);
        }
        Ok(response)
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
    fn a_capture_substitutes_a_path_the_loop_chose_into_the_response() {
        let s: Scenario = serde_yaml::from_str(
            r##"
meta:
  name: t
rules:
  - id: review
    prompt_contains: ["Review the implementation"]
    write_files: true
    capture:
      OUTPUT: { after: "Write `", before: "`" }
    responses:
      - "<<<FILE {{OUTPUT}}>>>\n{}\n<<<END FILE>>>"
"##,
        )
        .unwrap();
        let prompt = "Review the implementation\n\nWrite `/tmp/round-1/review-1.json`:\n";
        let rule = s.match_rule(prompt).unwrap();
        let blocks = parse_file_blocks(&rule.resolved_response(1, prompt).unwrap()).unwrap();
        assert_eq!(blocks[0].path, "/tmp/round-1/review-1.json");
    }

    #[test]
    fn a_capture_the_prompt_does_not_carry_fails_rather_than_writing_elsewhere() {
        let s: Scenario = serde_yaml::from_str(
            r##"
meta:
  name: t
rules:
  - id: review
    prompt_contains: ["Review"]
    capture:
      OUTPUT: { after: "Write `", before: "`" }
    responses: ["{{OUTPUT}}"]
"##,
        )
        .unwrap();
        let prompt = "Review, and tell me about it.";
        let rule = s.match_rule(prompt).unwrap();
        assert!(rule.resolved_response(1, prompt).is_err());
    }

    #[test]
    fn parses_file_blocks_and_ignores_prose_around_them() {
        let blocks = parse_file_blocks(
            "I applied the finding.\n\
             <<<FILE specs/demo/Architecture.md>>>\n\
             # Architecture\n\
             \n\
             - bounded retries\n\
             <<<END FILE>>>\n\
             and that is all.\n\
             <<<FILE notes.md>>>\n\
             second\n\
             <<<END FILE>>>\n",
        )
        .unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].path, "specs/demo/Architecture.md");
        assert_eq!(blocks[0].content, "# Architecture\n\n- bounded retries\n");
        assert_eq!(blocks[1].path, "notes.md");
        assert_eq!(blocks[1].content, "second\n");
    }

    #[test]
    fn an_unclosed_or_empty_file_block_is_an_error_rather_than_a_silent_no_op() {
        // A scripted editing agent that writes nothing looks exactly like one
        // whose edit was rejected, and the loop would then blame the guardrail.
        assert!(parse_file_blocks("<<<FILE a.md>>>\nbody\n").is_err());
        assert!(parse_file_blocks("no blocks here").is_err());
        assert!(parse_file_blocks("<<<FILE >>>\n<<<END FILE>>>").is_err());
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
