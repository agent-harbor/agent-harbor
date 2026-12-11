// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Errors of the session-search language: a code, the operator at fault and
//! its position (`specs/Hub-Synced-Session-Search.md`, "Errors").

use std::fmt;

use serde::Serialize;

use crate::{Span, char_offset};

/// Machine-readable error categories, shared with the WebUI's
/// `FilterQueryErrorCode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// `key:` names no key of the catalogue.
    UnknownKey,
    /// A value its key does not accept; a stray or inner quote.
    InvalidValue,
    /// `key:` with nothing after it (not a scope), an empty alternative, `""`.
    MissingValue,
    /// A filter value's quote is not closed.
    UnterminatedQuote,
    /// `-` before a key that cannot be negated.
    NegationUnsupported,
    /// A second time bound, or a comma list of dates.
    SingleValueKey,
    /// A regular-expression construct.
    RegexUnsupported,
    /// A `prefix*` of fewer than [`crate::MIN_PREFIX_CHARS`] letters or digits.
    PrefixTooShort,
    /// An exclusion (`-word`) in a query with no term that selects: no
    /// positive text term, scope or filter.
    ExclusionOnly,
}

impl ErrorCode {
    /// The code as it appears on the wire (`unknown_key`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownKey => "unknown_key",
            Self::InvalidValue => "invalid_value",
            Self::MissingValue => "missing_value",
            Self::UnterminatedQuote => "unterminated_quote",
            Self::NegationUnsupported => "negation_unsupported",
            Self::SingleValueKey => "single_value_key",
            Self::RegexUnsupported => "regex_unsupported",
            Self::PrefixTooShort => "prefix_too_short",
            Self::ExclusionOnly => "exclusion_only",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One error of a query. Offsets are bytes of the query text; see
/// [`QueryError::report`] for the character offsets of the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    /// What is wrong.
    pub code: ErrorCode,
    /// The construct at fault, as typed (`foo:`, `.*`, `*`, `"`).
    pub operator: String,
    /// The byte where the operator starts.
    pub position: usize,
    /// The whole term, for underlining.
    pub span: Span,
    /// One line for people.
    pub message: String,
}

impl QueryError {
    /// The error as the hub and the CLI report it: positions in characters
    /// of `input`, the query this error came from.
    pub fn report(&self, input: &str) -> ErrorReport {
        ErrorReport {
            code: self.code,
            operator: self.operator.clone(),
            position: char_offset(input, self.position),
            start: char_offset(input, self.span.start),
            end: char_offset(input, self.span.end),
            message: self.message.clone(),
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} at byte {})",
            self.message, self.operator, self.position
        )
    }
}

/// [`QueryError`] with positions in characters (Unicode scalar values),
/// zero-based, `end` exclusive: the shape of the hub's responses and the
/// CLI's machine-readable output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorReport {
    /// What is wrong.
    pub code: ErrorCode,
    /// The construct at fault, as typed.
    pub operator: String,
    /// Where the operator starts.
    pub position: usize,
    /// The first character of the term.
    pub start: usize,
    /// One past the last character of the term.
    pub end: usize,
    /// One line for people.
    pub message: String,
}

/// Every error of a query that [`crate::SessionQuery::parse`] refused; never
/// empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryErrors {
    /// The errors, in the order of the terms.
    pub errors: Vec<QueryError>,
}

impl QueryErrors {
    /// Every error as reported on the wire (see [`QueryError::report`]).
    pub fn reports(&self, input: &str) -> Vec<ErrorReport> {
        self.errors.iter().map(|error| error.report(input)).collect()
    }
}

impl fmt::Display for QueryErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for QueryErrors {}
