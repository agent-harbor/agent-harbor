// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The structured session-search query.

use serde::Serialize;

use crate::catalogue::{Bound, catalogue};
use crate::parse::{TermKind, parse};
use crate::{DateValue, QueryErrors, TextTerm};

/// A text term that must match in one scope (`title:flaky`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopedText {
    /// The scope key (`title`).
    pub scope: String,
    /// The term.
    pub text: TextTerm,
}

/// One filter key's alternatives, included or excluded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Filter {
    /// The key (lower case).
    pub key: String,
    /// `-key:`: the item must carry none of the values.
    pub negated: bool,
    /// The alternatives, distinct (case-insensitively, first spelling kept).
    pub values: Vec<String>,
}

/// A query of the session-search language, structured.
///
/// - `scopes` empty: the text searches every kind of item; otherwise only
///   the named scopes (alternatives).
/// - `scoped_text`: terms that must match in their scope.
/// - `text`: free text; every term must match (in a named scope, if any).
/// - `excluded`: exclusions (`-word`); a session that any of them matches
///   anywhere is dropped with all its hits, whatever the scopes.
/// - `filters`: one entry per key and negation; values of one entry are
///   alternatives, entries combine with AND.
/// - `after` / `before`: the time bounds (`since:` sets `after`), still
///   calendar values: the caller resolves them against its today and zone
///   ([`DateValue::day`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionQuery {
    /// The scope keys named, distinct, in order.
    pub scopes: Vec<String>,
    /// Text terms bound to a scope.
    pub scoped_text: Vec<ScopedText>,
    /// Free text terms.
    pub text: Vec<TextTerm>,
    /// Excluded text terms (`-draft`), each as it would match without the
    /// `-`.
    pub excluded: Vec<TextTerm>,
    /// The filters, in order of first appearance.
    pub filters: Vec<Filter>,
    /// On or after this day.
    pub after: Option<DateValue>,
    /// Before this day.
    pub before: Option<DateValue>,
}

impl SessionQuery {
    /// Parses `input` into the structured query.
    ///
    /// # Errors
    ///
    /// [`QueryErrors`] with every error of the query, when it has any: the
    /// hub and the CLI reject a query with an error rather than run part of
    /// it.
    pub fn parse(input: &str) -> Result<Self, QueryErrors> {
        let parsed = parse(input);
        let errors: Vec<_> = parsed.errors().cloned().collect();
        if !errors.is_empty() {
            return Err(QueryErrors { errors });
        }
        let mut query = Self::default();
        for term in parsed.terms {
            match term.kind {
                TermKind::Pending | TermKind::Invalid(_) => {}
                TermKind::Text(text) => query.text.push(text),
                TermKind::Exclusion(text) => {
                    if !query.excluded.contains(&text) {
                        query.excluded.push(text);
                    }
                }
                TermKind::Scope { key, text, .. } => {
                    if !query.scopes.contains(&key) {
                        query.scopes.push(key.clone());
                    }
                    if let Some(text) = text {
                        query.scoped_text.push(ScopedText { scope: key, text });
                    }
                }
                TermKind::Filter {
                    key,
                    negated,
                    values,
                    date,
                    ..
                } => match date {
                    Some(date) => {
                        let bound = catalogue().key(&key).and_then(|spec| spec.bound);
                        if bound == Some(Bound::Upper) {
                            query.before = Some(date);
                        } else {
                            query.after = Some(date);
                        }
                    }
                    None => query.add_filter(key, negated, values),
                },
            }
        }
        Ok(query)
    }

    /// Whether the query neither searches nor filters anything.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The filter of `key` with the given negation, if the query has one.
    pub fn filter(&self, key: &str, negated: bool) -> Option<&Filter> {
        self.filters.iter().find(|f| f.key == key && f.negated == negated)
    }

    fn add_filter(&mut self, key: String, negated: bool, values: Vec<String>) {
        let index = match self.filters.iter().position(|f| f.key == key && f.negated == negated) {
            Some(index) => index,
            None => {
                self.filters.push(Filter {
                    key,
                    negated,
                    values: Vec::new(),
                });
                self.filters.len() - 1
            }
        };
        let filter = &mut self.filters[index];
        for value in values {
            let folded = value.to_lowercase();
            if !filter.values.iter().any(|existing| existing.to_lowercase() == folded) {
                filter.values.push(value);
            }
        }
    }
}
