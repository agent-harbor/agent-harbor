// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Term-level parsing: every term of a query with its span and, for an
//! invalid one, its error. This is what completion and highlighting need;
//! [`crate::SessionQuery::parse`] builds the structured query from it.

use crate::catalogue::{Bound, Catalogue, KeySpec, ValueKind, catalogue};
use crate::lex::{Desugared, RawTerm, desugar, filter_prefix, split_terms};
use crate::text::{classify, is_url_shaped};
use crate::values::{DateValue, ValueError, is_pull_request, parse_values};
use crate::{ErrorCode, QueryError, Span, TextKind, TextTerm};

/// One term of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    /// Where it is, in bytes of the query.
    pub span: Span,
    /// What it is.
    pub kind: TermKind,
}

/// What a term is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermKind {
    /// A lone `?`, or `?` and the start of a key: a key being chosen in the
    /// `?` menu. No search term and no error.
    Pending,
    /// Free text.
    Text(TextTerm),
    /// An exclusion: `-` and a text term (`-draft`, `-"a phrase"`,
    /// `-prefix*`, `-https://…`). The term matches as it would without the
    /// `-`, and a session it matches anywhere is dropped with all its hits
    /// (`specs/Hub-Synced-Session-Search.md`, "Exclusion"). Its canonical
    /// form is the term as typed.
    Exclusion(TextTerm),
    /// A scope key, alone or with a text term searched in it.
    Scope {
        /// The scope key (`title`).
        key: String,
        /// The term after `key:`, if any.
        text: Option<TextTerm>,
        /// The term as `key:value` (`?title:x` is `title:x`).
        canonical: String,
    },
    /// A filter.
    Filter {
        /// The key (lower case).
        key: String,
        /// Typed with a leading `-`.
        negated: bool,
        /// The alternatives, normalized: enumerations and the keys the
        /// catalogue marks `lowercase` are lower-cased; a date is its
        /// canonical text.
        values: Vec<String>,
        /// A date key's value.
        date: Option<DateValue>,
        /// The term as `key:value` (`@codex` is `agent:codex`).
        canonical: String,
    },
    /// A term that breaks a rule.
    Invalid(QueryError),
}

/// Every term of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    /// The terms, in order.
    pub terms: Vec<Term>,
}

impl ParsedQuery {
    /// The errors of the invalid terms, in order.
    pub fn errors(&self) -> impl Iterator<Item = &QueryError> {
        self.terms.iter().filter_map(|term| match &term.kind {
            TermKind::Invalid(error) => Some(error),
            _ => None,
        })
    }
}

/// Parses `input` term by term. Never fails: a term that breaks a rule is a
/// [`TermKind::Invalid`] carrying its error.
pub fn parse(input: &str) -> ParsedQuery {
    let catalogue = catalogue();
    let mut bounds = BoundsSeen::default();
    let mut terms: Vec<Term> = split_terms(input)
        .into_iter()
        .map(|raw| Term {
            span: raw.span,
            kind: parse_term(catalogue, raw, &mut bounds),
        })
        .collect();
    refuse_exclusions_alone(&mut terms);
    ParsedQuery { terms }
}

/// An exclusion narrows what the rest of the query selects; it selects
/// nothing itself. When no valid term selects (no positive text, scope or
/// filter), every exclusion is an `exclusion_only` error at its `-`
/// (`specs/Hub-Synced-Session-Search.md`, "Exclusion").
fn refuse_exclusions_alone(terms: &mut [Term]) {
    let selects = terms.iter().any(|term| {
        matches!(
            term.kind,
            TermKind::Text(_) | TermKind::Scope { .. } | TermKind::Filter { .. }
        )
    });
    if selects {
        return;
    }
    for term in terms.iter_mut() {
        if let TermKind::Exclusion(text) = &term.kind {
            let message = format!(
                "-{} only excludes; add a word to search for, a scope or a filter",
                display_text(text)
            );
            term.kind = TermKind::Invalid(QueryError {
                code: ErrorCode::ExclusionOnly,
                operator: "-".to_string(),
                position: term.span.start,
                span: term.span,
                message,
            });
        }
    }
}

/// A text term as it is written (a phrase quoted, a prefix with its star),
/// for messages.
fn display_text(text: &TextTerm) -> String {
    match text.kind {
        TextKind::Phrase => format!("\"{}\"", text.text),
        TextKind::Prefix => format!("{}*", text.text),
        TextKind::Word | TextKind::Url => text.text.clone(),
    }
}

/// An exclusion term: `raw` starts with `-`, and the rest is read as a free
/// text term. A bare `-` is `missing_value`; `--…` is `invalid_value` (one
/// `-` excludes; quote text that starts with `-`); the rest's own errors
/// keep their operator, at their position in the query.
fn exclusion(
    raw: RawTerm<'_>,
    invalid: impl Fn(ErrorCode, &str, usize, String) -> TermKind,
) -> TermKind {
    let rest = &raw.text[1..];
    if rest.is_empty() {
        return invalid(
            ErrorCode::MissingValue,
            "-",
            raw.span.start,
            "- needs a term to exclude: -word drops the sessions that hold the word".to_string(),
        );
    }
    if rest.starts_with('-') {
        return invalid(
            ErrorCode::InvalidValue,
            "--",
            raw.span.start,
            "One - excludes a term; quote text that starts with - to search for it".to_string(),
        );
    }
    match classify(rest) {
        Ok(term) => TermKind::Exclusion(term),
        Err(error) => invalid(
            error.code,
            &error.operator,
            raw.span.start + 1 + error.offset,
            error.message,
        ),
    }
}

/// The time bounds already set by earlier terms: one of each per query.
#[derive(Default)]
struct BoundsSeen {
    lower: bool,
    upper: bool,
}

fn parse_term(catalogue: &Catalogue, raw: RawTerm<'_>, bounds: &mut BoundsSeen) -> TermKind {
    let invalid = |code: ErrorCode, operator: &str, position: usize, message: String| {
        TermKind::Invalid(QueryError {
            code,
            operator: operator.to_string(),
            position,
            span: raw.span,
            message,
        })
    };
    // A URL-shaped term is literal text before anything else reads it: its
    // scheme is not a key (`https://…` is not the key `https`), and `-` and a
    // URL is the URL's exclusion, not the key `-https:`.
    if raw.text.strip_prefix('-').is_some_and(is_url_shaped) {
        return exclusion(raw, invalid);
    }
    if is_url_shaped(raw.text) {
        return match classify(raw.text) {
            Ok(term) => TermKind::Text(term),
            Err(error) => invalid(
                error.code,
                &error.operator,
                raw.span.start + error.offset,
                error.message,
            ),
        };
    }
    let (text, typed_prefix_len, prefix) = match desugar(raw.text, |sigil| {
        catalogue.sigil(sigil).map(|spec| spec.key.clone())
    }) {
        Desugared::Pending => return TermKind::Pending,
        Desugared::Term {
            text,
            typed_prefix_len,
            prefix,
        } => (text, typed_prefix_len, prefix),
    };
    let Some((match_len, negated, typed_key)) = filter_prefix(&text) else {
        // Not a filter, so no shortcut either: `text` is the typed term. A
        // leading `-` excludes the text term after it.
        if raw.text.starts_with('-') {
            return exclusion(raw, invalid);
        }
        return match classify(raw.text) {
            Ok(term) => TermKind::Text(term),
            Err(error) => invalid(
                error.code,
                &error.operator,
                raw.span.start + error.offset,
                error.message,
            ),
        };
    };
    let operator = &text[..match_len];
    let key = typed_key.to_ascii_lowercase();
    // The value starts after `key:` in the typed term; a shortcut's typed
    // prefix stands for exactly `prefix`.
    let value_offset = if prefix.is_empty() {
        match_len
    } else {
        typed_prefix_len
    };
    let value_text = &raw.text[value_offset..];
    let value_start = raw.span.start + value_offset;
    let term_start = raw.span.start;

    let Some(spec) = catalogue.key(&key) else {
        if catalogue.is_regex_key(&key) {
            return invalid(
                ErrorCode::RegexUnsupported,
                operator,
                term_start,
                format!(
                    "Regular expressions are not supported ({operator}); the language has none"
                ),
            );
        }
        return invalid(
            ErrorCode::UnknownKey,
            operator,
            term_start,
            format!("Unknown filter key \"{typed_key}\"; quote the term to search for it as text"),
        );
    };
    if negated && !spec.negatable {
        return invalid(
            ErrorCode::NegationUnsupported,
            operator,
            term_start,
            format!("-{key}: is not supported"),
        );
    }
    let canonical = format!("{}{key}:{value_text}", if negated { "-" } else { "" });

    if spec.is_scope() {
        if value_text.is_empty() {
            return TermKind::Scope {
                key,
                text: None,
                canonical,
            };
        }
        // A scope's term cannot be excluded: an exclusion drops a session
        // that holds the term anywhere, so it is written outside the scope.
        if value_text.starts_with('-') {
            return invalid(
                ErrorCode::NegationUnsupported,
                "-",
                value_start,
                format!(
                    "{key}:-… is not supported: write -term outside the scope; it drops the sessions that hold the term anywhere"
                ),
            );
        }
        return match classify(value_text) {
            Ok(term) => TermKind::Scope {
                key,
                text: Some(term),
                canonical,
            },
            Err(error) => invalid(
                error.code,
                &error.operator,
                value_start + error.offset,
                error.message,
            ),
        };
    }
    if value_text.is_empty() {
        return invalid(
            ErrorCode::MissingValue,
            operator,
            term_start,
            format!("{key}: needs a value"),
        );
    }
    let values = match parse_values(&key, value_text) {
        Ok(values) => values,
        Err(ValueError {
            code,
            message,
            quote_offset: Some(offset),
        }) => {
            return invalid(code, "\"", value_start + offset, message);
        }
        Err(ValueError {
            code,
            message,
            quote_offset: None,
        }) => {
            return invalid(code, operator, term_start, message);
        }
    };
    match check_values(spec, values, bounds) {
        Ok((values, date)) => TermKind::Filter {
            key,
            negated,
            values,
            date,
            canonical,
        },
        Err((code, message)) => invalid(code, operator, term_start, message),
    }
}

/// Validates and normalizes a filter's values by its key's value kind.
fn check_values(
    spec: &KeySpec,
    values: Vec<String>,
    bounds: &mut BoundsSeen,
) -> Result<(Vec<String>, Option<DateValue>), (ErrorCode, String)> {
    let key = spec.key.as_str();
    match spec.value {
        ValueKind::Date => {
            let [value] = values.as_slice() else {
                return Err((
                    ErrorCode::SingleValueKey,
                    format!("{key}: takes a single date"),
                ));
            };
            let date = DateValue::parse(value).ok_or_else(|| {
                (
                    ErrorCode::InvalidValue,
                    format!("{key}: takes YYYY-MM-DD or a relative age such as 7d, 4w, 6m, 1y"),
                )
            })?;
            let (seen, which) = match spec.bound {
                Some(Bound::Upper) => (&mut bounds.upper, "before:"),
                _ => (&mut bounds.lower, "after: or since:"),
            };
            if *seen {
                return Err((
                    ErrorCode::SingleValueKey,
                    format!("A query has one {which} bound"),
                ));
            }
            *seen = true;
            Ok((vec![date.canonical()], Some(date)))
        }
        ValueKind::Enumeration => {
            let values: Vec<String> = values.iter().map(|v| v.to_lowercase()).collect();
            if let Some(bad) = values.iter().find(|v| !spec.values.iter().any(|e| &e.value == *v)) {
                let expected: Vec<&str> = spec.values.iter().map(|e| e.value.as_str()).collect();
                return Err((
                    ErrorCode::InvalidValue,
                    format!(
                        "\"{bad}\" is not a valid {key}; expected {}",
                        expected.join(", ")
                    ),
                ));
            }
            Ok((values, None))
        }
        ValueKind::PullRequest => {
            if let Some(bad) = values.iter().find(|v| !is_pull_request(v)) {
                return Err((
                    ErrorCode::InvalidValue,
                    format!("\"{bad}\" is not a pull request: give 123, owner/repo#123 or its URL"),
                ));
            }
            Ok((values, None))
        }
        ValueKind::Name | ValueKind::Substring | ValueKind::Prefix | ValueKind::Scope => {
            let values = if spec.lowercase {
                values.iter().map(|v| v.to_lowercase()).collect()
            } else {
                values
            };
            Ok((values, None))
        }
    }
}
