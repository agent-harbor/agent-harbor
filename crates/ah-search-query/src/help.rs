// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The language's help text, generated from the key catalogue
//! (`specs/Hub-Synced-Session-Search.md`, "The session-search query language
//! (HSS2)"; `ah search --help-query`, HSS3).
//!
//! The key table is read from [`crate::catalogue()`], the same bytes the
//! parser and the WebUI's `?` menu read, so the help cannot list a key the
//! parser does not know or miss one it does. The grammar lines and the
//! [`EXAMPLES`] are written here; the crate's tests parse every example and
//! check the outcome it states, so an example cannot drift from the parser.

use std::fmt::Write as _;

use crate::catalogue::{Catalogue, KeySpec, ValueKind, catalogue};
use crate::{ErrorCode, MIN_PREFIX_CHARS};

/// One example of the help: a query, what it means, and the error code it
/// gets when it is an example of a mistake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Example {
    /// The query, as typed.
    pub query: &'static str,
    /// What it finds, or why it is refused.
    pub meaning: &'static str,
    /// `Some` for an example of a query the language refuses: the code of
    /// its (first) error.
    pub error: Option<ErrorCode>,
}

/// The examples the help prints, valid queries first.
pub const EXAMPLES: &[Example] = &[
    Example {
        query: "lease conflict",
        meaning: "sessions holding both words",
        error: None,
    },
    Example {
        query: "\"jittered backoff\"",
        meaning: "the phrase, as written",
        error: None,
    },
    Example {
        query: "migrat* agent:codex",
        meaning: "a word starting with migrat, in sessions Codex ran",
        error: None,
    },
    Example {
        query: "@claude-code -host:home-pc flaky",
        meaning: "@ is agent:; - excludes a host",
        error: None,
    },
    Example {
        query: "title: content:timeout flaky",
        meaning: "flaky in the title, timeout in the turns",
        error: None,
    },
    Example {
        query: "source:imported since:7d repo:ledger retry",
        meaning: "imported sessions of the last 7 days in a ledger repository",
        error: None,
    },
    Example {
        query: "flaky -draft -\"wip commit\"",
        meaning: "flaky, in sessions holding neither draft nor the phrase anywhere",
        error: None,
    },
    Example {
        query: "https://github.com/o/r/pull/1",
        meaning: "a URL is literal text, unquoted",
        error: None,
    },
    Example {
        query: "?agent:codex retry",
        meaning: "?key: is key: (the WebUI's ? menu)",
        error: None,
    },
    Example {
        query: "fix.*test",
        meaning: "refused: regular expressions are not supported",
        error: Some(ErrorCode::RegexUnsupported),
    },
    Example {
        query: "colour:red",
        meaning: "refused: colour is not a key",
        error: Some(ErrorCode::UnknownKey),
    },
    Example {
        query: "ab*",
        meaning: "refused: a prefix needs 3 letters or digits",
        error: Some(ErrorCode::PrefixTooShort),
    },
    Example {
        query: "-draft",
        meaning: "refused: an exclusion needs a word, scope or filter to narrow",
        error: Some(ErrorCode::ExclusionOnly),
    },
];

/// The value column of a key in the help's key table.
fn value_summary(spec: &KeySpec) -> String {
    match spec.value {
        ValueKind::Scope => "scope, alone or with a term".to_string(),
        ValueKind::Name => "name (whole, any case)".to_string(),
        ValueKind::Substring => "substring".to_string(),
        ValueKind::Prefix => "prefix".to_string(),
        ValueKind::Enumeration => spec
            .values
            .iter()
            .map(|value| value.value.as_str())
            .collect::<Vec<_>>()
            .join(" | "),
        ValueKind::Date => "YYYY-MM-DD, or 7d 4w 6m 1y".to_string(),
        ValueKind::PullRequest => "123, owner/repo#123 or URL".to_string(),
    }
}

/// The key table: one line per key in `?` menu order (scope keys first),
/// with its sigil, whether `-` may negate it, its value and its description.
fn write_keys(out: &mut String, catalogue: &Catalogue) {
    let width = catalogue.keys.iter().map(|spec| spec.key.len()).max().unwrap_or(0) + 1;
    let value_width =
        catalogue.keys.iter().map(|spec| value_summary(spec).len()).max().unwrap_or(0);
    for spec in &catalogue.keys {
        let sigil = spec.sigil.map_or_else(|| " ".to_string(), |sigil| sigil.to_string());
        let negation = if spec.negatable { "-" } else { " " };
        let _ = writeln!(
            out,
            "  {:<width$} {sigil} {negation}  {:<value_width$}  {}",
            format!("{}:", spec.key),
            value_summary(spec),
            spec.description,
        );
    }
}

/// The help text of the language: the term grammar, the keys of the
/// catalogue, what the language does not have, and the [`EXAMPLES`].
pub fn language_help() -> String {
    let catalogue = catalogue();
    let mut out = String::new();
    let _ = writeln!(out, "SESSION-SEARCH QUERY LANGUAGE");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "A query is terms separated by spaces. Terms of different keys combine with AND."
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "TERMS");
    let _ = writeln!(out, "  word           every word must match");
    let _ = writeln!(
        out,
        "  \"a phrase\"     the words in this order; inside quotes \\\" and \\\\ are escapes"
    );
    let _ = writeln!(
        out,
        "  prefix*        a word prefix of at least {MIN_PREFIX_CHARS} letters or digits"
    );
    let _ = writeln!(
        out,
        "  -term          excludes: drops every session holding the word, \"phrase\" or prefix*"
    );
    let _ = writeln!(
        out,
        "                 anywhere; it needs a word, scope or filter beside it"
    );
    let _ = writeln!(
        out,
        "  key:value      a filter; key:a,b is a or b; quote a value with spaces: key:\"a b\""
    );
    let _ = writeln!(
        out,
        "  -key:value     excludes the values (keys marked - below)"
    );
    let _ = writeln!(
        out,
        "  scope:         a scope key alone: the text matches only there"
    );
    let _ = writeln!(out, "  scope:term     a term that must match in that scope");
    let _ = writeln!(out, "  ?key:value     the same as key:value");
    let sigils: Vec<String> = catalogue
        .keys
        .iter()
        .filter_map(|spec| spec.sigil.map(|sigil| format!("{sigil}value is {}:value", spec.key)))
        .collect();
    if !sigils.is_empty() {
        let _ = writeln!(out, "  sigils         {}", sigils.join(", "));
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "KEYS (sigil, - when it can be negated, value, meaning)"
    );
    write_keys(&mut out, catalogue);
    let _ = writeln!(out);
    let _ = writeln!(out, "NOT IN THE LANGUAGE");
    let _ = writeln!(
        out,
        "  Regular expressions are errors: /…/, .*, \\d, [a-z], a|b, (?i), ^start, end$, a{{3}},"
    );
    let regex_keys: Vec<String> =
        catalogue.regex_keys.iter().map(|key| format!("{key}:")).collect();
    let _ = writeln!(
        out,
        "  and the keys {}. A quoted phrase is never read as one.",
        regex_keys.join(" ")
    );
    let _ = writeln!(
        out,
        "  OR, AND, NOT, NEAR and parentheses are plain words; a scope's term cannot be excluded."
    );
    let _ = writeln!(
        out,
        "  A word with a colon reads as a key (12:30 is text); a URL (scheme://…) is literal text."
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "EXAMPLES");
    let width = EXAMPLES.iter().map(|example| example.query.len()).max().unwrap_or(0);
    for example in EXAMPLES {
        let _ = writeln!(out, "  {:<width$}  {}", example.query, example.meaning);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionQuery;

    #[test]
    fn every_example_parses_as_it_says() {
        for example in EXAMPLES {
            match (SessionQuery::parse(example.query), example.error) {
                (Ok(_), None) => {}
                (Err(errors), Some(code)) => {
                    assert_eq!(errors.errors[0].code, code, "{}", example.query);
                }
                (outcome, expected) => {
                    panic!("{}: expected {expected:?}, got {outcome:?}", example.query)
                }
            }
        }
    }

    #[test]
    fn the_help_lists_every_catalogue_key_and_sigil() {
        let help = language_help();
        for spec in &catalogue().keys {
            let line = help
                .lines()
                .find(|line| line.trim_start().starts_with(&format!("{}:", spec.key)))
                .unwrap_or_else(|| panic!("{} missing from the help", spec.key));
            assert!(line.contains(&spec.description), "{line}");
            if let Some(sigil) = spec.sigil {
                assert!(help.contains(&format!("{sigil}value is {}:value", spec.key)));
            }
            for value in &spec.values {
                assert!(line.contains(&value.value), "{line}");
            }
        }
        for key in &catalogue().regex_keys {
            assert!(help.contains(&format!("{key}:")), "{key}");
        }
    }

    #[test]
    fn scope_keys_come_first_in_the_help() {
        let help = language_help();
        let position = |key: &str| {
            help.find(&format!("\n  {key}:")).unwrap_or_else(|| panic!("{key} missing"))
        };
        let last_scope = catalogue().scopes().map(|spec| position(&spec.key)).max();
        let first_filter = catalogue()
            .keys
            .iter()
            .filter(|spec| !spec.is_scope())
            .map(|spec| position(&spec.key))
            .min();
        assert!(last_scope < first_filter);
    }
}
