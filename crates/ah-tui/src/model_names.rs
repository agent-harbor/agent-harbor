// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A model id said the way people say it (`claude-opus-4-7` → "Opus 4.7"),
//! from the table every UI shares: `assets/model-names.json`, whose
//! `$comment` states the algorithm (the WebUI's `modelDisplayName` in
//! webui/shared/src/lib/model-display-name.ts implements the same). The TUI's
//! model widget shows the name; the full id is in the cost popup the widget
//! opens.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

const TABLE: &str = include_str!("../../../assets/model-names.json");

#[derive(Deserialize)]
struct RuleText {
    #[serde(rename = "match")]
    pattern: String,
    name: String,
    #[serde(default)]
    casing: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TableText {
    not_models: Vec<String>,
    strip: Vec<String>,
    exceptions: HashMap<String, String>,
    rules: Vec<RuleText>,
    words: HashMap<String, String>,
}

struct Rule {
    re: Regex,
    /// The name template, its `$N` written `${N}` (unambiguous in Rust's syntax).
    name: String,
    keep_case: bool,
}

struct Table {
    not_models: HashSet<String>,
    strip: Vec<Regex>,
    exceptions: HashMap<String, String>,
    rules: Vec<Rule>,
    words: HashMap<String, String>,
    size: Regex,
}

static NAMES: LazyLock<Table> = LazyLock::new(|| {
    let text: TableText =
        serde_json::from_str(TABLE).expect("assets/model-names.json is a valid table");
    let dollar = Regex::new(r"\$(\d+)").expect("a valid pattern");
    Table {
        not_models: text.not_models.into_iter().collect(),
        strip: text
            .strip
            .iter()
            .map(|source| Regex::new(source).expect("a valid strip pattern"))
            .collect(),
        exceptions: text.exceptions,
        rules: text
            .rules
            .into_iter()
            .map(|rule| Rule {
                re: Regex::new(&rule.pattern).expect("a valid rule pattern"),
                name: dollar.replace_all(&rule.name, "$${$1}").into_owned(),
                keep_case: rule.casing.as_deref() == Some("none"),
            })
            .collect(),
        words: text.words,
        size: Regex::new(r"^\d+(?:\.\d+)?[bkm]$").expect("a valid pattern"),
    }
});

fn case_words(table: &Table, text: &str) -> String {
    text.split([' ', '-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            if let Some(known) = table.words.get(word) {
                known.clone()
            } else if table.size.is_match(word) {
                word.to_uppercase()
            } else if word.starts_with(|c: char| c.is_ascii_lowercase()) {
                let mut chars = word.chars();
                let first = chars.next().map(|c| c.to_ascii_uppercase()).unwrap_or_default();
                format!("{first}{}", chars.as_str())
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The user-facing name of a model id; empty when there is none (an empty
/// id, `unknown`). An id no rule knows is still cased word by word.
pub fn model_display_name(model: &str) -> String {
    let table = &*NAMES;
    let raw = model.trim().to_lowercase();
    if raw.is_empty() || table.not_models.contains(&raw) {
        return String::new();
    }
    let mut id = raw;
    for strip in &table.strip {
        id = strip.replace(&id, "").into_owned();
    }
    if id.is_empty() || table.not_models.contains(&id) {
        return String::new();
    }
    if let Some(name) = table.exceptions.get(&id) {
        return name.clone();
    }
    for rule in &table.rules {
        if rule.re.is_match(&id) {
            let text = rule.re.replace(&id, rule.name.as_str()).into_owned();
            return if rule.keep_case {
                text
            } else {
                case_words(table, &text)
            };
        }
    }
    case_words(table, &id)
}

/// The name a surface shows: the display name, else the id as given.
pub fn model_label(model: &str) -> String {
    let name = model_display_name(model);
    if name.is_empty() {
        model.trim().to_string()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_follow_the_shared_table() {
        for (id, name) in [
            ("claude-opus-4-7", "Opus 4.7"),
            ("anthropic/claude-sonnet-4-5", "Sonnet 4.5"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("gpt-5.1-codex", "GPT 5.1 Codex"),
            ("gpt-4o-mini", "GPT-4o mini"),
            ("o4-mini", "o4-mini"),
            ("gemini-2.5-pro", "Gemini 2.5 Pro"),
            ("llama-3.1-70b", "Llama 3.1 70B"),
            ("kimi-k2", "Kimi K2"),
            ("unknown", ""),
            ("", ""),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
        }
        assert_eq!(model_label("unknown"), "unknown");
    }
}
