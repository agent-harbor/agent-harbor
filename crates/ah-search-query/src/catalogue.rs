// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The key catalogue of the session-search language.
//!
//! The single source of truth is the JSON file
//! `webui/shared/src/lib/session-search-catalogue.json`: this crate embeds it
//! and the WebUI imports it, so the `?` menu, its descriptions and the parser
//! read the same keys (`specs/Hub-Synced-Session-Search.md`, "One parser, one
//! catalogue"). The keys' order is the `?` menu's: scope keys first
//! (HSS-AREQ8).

use std::sync::OnceLock;

use serde::Deserialize;

/// The catalogue file, shared with the WebUI.
pub const CATALOGUE_JSON: &str =
    include_str!("../../../webui/shared/src/lib/session-search-catalogue.json");

/// What a key's value is, and so how it is validated and matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValueKind {
    /// A scope key: alone, or followed by one text term searched in it.
    Scope,
    /// Matched whole, case-insensitively.
    Name,
    /// A case-insensitive substring of the stored value.
    Substring,
    /// A case-insensitive prefix of the stored value.
    Prefix,
    /// One of the key's [`KeySpec::values`].
    Enumeration,
    /// `YYYY-MM-DD` or a relative age (`7d`, `4w`, `6m`, `1y`).
    Date,
    /// `123`, `owner/repo#123` or a pull request's URL.
    PullRequest,
}

/// The kinds of item a key applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Items {
    /// Sessions only: a filter on the key finds only sessions.
    Sessions,
    /// Issues (the `issue:` scope).
    Issues,
    /// Milestones (the `milestone:` scope).
    Milestones,
    /// Sessions, issues and milestones.
    All,
}

/// Which time bound a date key sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bound {
    /// On or after the day (`after:`, `since:`).
    Lower,
    /// Before the day (`before:`).
    Upper,
}

/// One value of an enumerated key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EnumValue {
    /// The value, lower case.
    pub value: String,
    /// One line for the completion menu.
    pub description: String,
}

/// One key of the language.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeySpec {
    /// The key, lower case.
    pub key: String,
    /// The sigil that stands for the key, if any (`@`, `#`).
    #[serde(default)]
    pub sigil: Option<char>,
    /// One line for the `?` menu.
    pub description: String,
    /// What its value is.
    pub value: ValueKind,
    /// The values of an enumeration (empty for other kinds).
    #[serde(default)]
    pub values: Vec<EnumValue>,
    /// Whether the parser lower-cases a value of this key.
    #[serde(default)]
    pub lowercase: bool,
    /// The bound a date key sets.
    #[serde(default)]
    pub bound: Option<Bound>,
    /// The items the key applies to.
    pub items: Items,
    /// Whether `-key:` may exclude.
    pub negatable: bool,
}

impl KeySpec {
    /// Whether this is a scope key (`title:`, `issue:`, …).
    pub fn is_scope(&self) -> bool {
        self.value == ValueKind::Scope
    }
}

/// The catalogue: every key, in `?` menu order.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalogue {
    /// Keys that ask for a regular expression (`re:`); a query that uses
    /// one gets the `regex_unsupported` error rather than `unknown_key`.
    pub regex_keys: Vec<String>,
    /// The keys, scope keys first.
    pub keys: Vec<KeySpec>,
}

impl Catalogue {
    /// Parse a catalogue from its JSON text.
    ///
    /// # Errors
    ///
    /// The text is not a catalogue.
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The key named `key` (lower case).
    pub fn key(&self, key: &str) -> Option<&KeySpec> {
        self.keys.iter().find(|spec| spec.key == key)
    }

    /// The key a sigil stands for.
    pub fn sigil(&self, sigil: char) -> Option<&KeySpec> {
        self.keys.iter().find(|spec| spec.sigil == Some(sigil))
    }

    /// The scope keys, in menu order.
    pub fn scopes(&self) -> impl Iterator<Item = &KeySpec> {
        self.keys.iter().filter(|spec| spec.is_scope())
    }

    /// Whether `key` (lower case) asks for a regular expression.
    pub fn is_regex_key(&self, key: &str) -> bool {
        self.regex_keys.iter().any(|k| k == key)
    }
}

/// The catalogue of [`CATALOGUE_JSON`].
///
/// # Panics
///
/// Never for a built crate: the embedded file is fixed at compile time, and
/// the crate's test `embedded_catalogue_parses` parses it, so a malformed
/// file fails the tests before it can ship.
pub fn catalogue() -> &'static Catalogue {
    static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        Catalogue::from_json(CATALOGUE_JSON).expect("the embedded session-search catalogue parses")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalogue_parses() {
        let catalogue = Catalogue::from_json(CATALOGUE_JSON).expect("catalogue JSON");
        assert!(!catalogue.keys.is_empty());
    }

    #[test]
    fn scope_keys_come_first_in_menu_order() {
        let keys: Vec<&str> = catalogue().keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(
            &keys[..5],
            ["title", "session", "content", "issue", "milestone"]
        );
        let first_filter = catalogue().keys.iter().position(|k| !k.is_scope()).expect("a filter");
        assert!(catalogue().keys[first_filter..].iter().all(|k| !k.is_scope()));
    }

    #[test]
    fn catalogue_holds_every_key_the_plan_names() {
        for key in [
            "title",
            "session",
            "content",
            "issue",
            "milestone",
            "agent",
            "host",
            "repo",
            "branch",
            "cwd",
            "model",
            "tool",
            "file",
            "url",
            "pr",
            "role",
            "source",
            "has",
            "after",
            "before",
            "since",
            "kind",
            "provider",
            "account",
            "profile",
            "origin",
        ] {
            assert!(catalogue().key(key).is_some(), "missing key {key}");
        }
    }

    #[test]
    fn keys_are_unique_lower_case_and_well_formed() {
        let catalogue = catalogue();
        for (index, spec) in catalogue.keys.iter().enumerate() {
            assert_eq!(spec.key, spec.key.to_ascii_lowercase());
            assert!(spec.key.chars().next().is_some_and(|c| c.is_ascii_alphabetic()));
            assert!(spec.key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            assert!(
                catalogue.keys[..index].iter().all(|other| other.key != spec.key),
                "duplicate key {}",
                spec.key
            );
            assert!(
                !spec.description.is_empty(),
                "{} has no description",
                spec.key
            );
            assert_eq!(
                spec.value == ValueKind::Enumeration,
                !spec.values.is_empty(),
                "{}: only enumerations list values",
                spec.key
            );
            assert_eq!(
                spec.value == ValueKind::Date,
                spec.bound.is_some(),
                "{}: every date key, and only a date key, sets a bound",
                spec.key
            );
            if spec.is_scope() || spec.value == ValueKind::Date {
                assert!(!spec.negatable, "{} cannot be negated", spec.key);
            }
            for value in &spec.values {
                assert_eq!(value.value, value.value.to_lowercase());
            }
        }
        assert!(catalogue.regex_keys.iter().all(|k| catalogue.key(k).is_none()));
    }

    #[test]
    fn sigils_map_to_agent_and_branch() {
        assert_eq!(
            catalogue().sigil('@').map(|k| k.key.as_str()),
            Some("agent")
        );
        assert_eq!(
            catalogue().sigil('#').map(|k| k.key.as_str()),
            Some("branch")
        );
        assert!(catalogue().sigil('!').is_none());
    }

    #[test]
    fn history_keys_keep_their_values() {
        let values = |key: &str| -> Vec<String> {
            catalogue()
                .key(key)
                .expect("key")
                .values
                .iter()
                .map(|v| v.value.clone())
                .collect()
        };
        assert_eq!(values("kind"), ["coding", "chat"]);
        assert_eq!(values("origin"), ["human", "ask"]);
        assert_eq!(&values("has")[..2], ["citations", "attachments"]);
        assert_eq!(values("source"), ["native", "imported", "chat", "browser"]);
        assert_eq!(
            catalogue().key("model").expect("model").value,
            ValueKind::Prefix
        );
        assert_eq!(
            catalogue().key("after").expect("after").bound,
            Some(Bound::Lower)
        );
        assert_eq!(
            catalogue().key("since").expect("since").bound,
            Some(Bound::Lower)
        );
        assert_eq!(
            catalogue().key("before").expect("before").bound,
            Some(Bound::Upper)
        );
    }
}
