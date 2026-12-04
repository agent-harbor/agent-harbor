// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session-search query language (`specs/Hub-Synced-Session-Search.md`,
//! "The session-search query language (HSS2)").
//!
//! The language is the shared filter language of the WebUI's sidebars
//! (`webui/shared/src/lib/filter-language.ts`; specified in
//! `specs/Encrypted-Chat-History-Database.md`, "Filter language and advanced
//! search in the history sidebar" and its 2026-11-19 amendment), extended
//! with the session search's keys, its scopes and the text operators the
//! FTS5 store runs. This crate is the authoritative reading of it for the
//! hub and the CLI; the WebUI reads the same key catalogue and checks its own
//! reading against the same conformance fixtures
//! (`tests/fixtures/session_query_conformance.json`).
//!
//! - [`catalogue`]: the keys, their value kinds, sigils, descriptions and the
//!   order of the `?` menu (scope keys first), read from the JSON file the
//!   WebUI imports, so the two cannot drift.
//! - [`parse`]: every term of a query with its span, for completion and
//!   highlighting; never fails.
//! - [`SessionQuery::parse`]: the structured query (scopes, text terms,
//!   filters, time bounds), or every error the query has.
//! - [`help::language_help`]: the language's help text, its key table
//!   generated from the catalogue (`ah search --help-query`).
//!
//! The crate depends on no store: it does not run a search.

pub mod catalogue;
mod error;
pub mod help;
mod lex;
mod parse;
mod query;
mod text;
mod values;

pub use catalogue::{Bound, Catalogue, EnumValue, Items, KeySpec, ValueKind, catalogue};
pub use error::{ErrorCode, ErrorReport, QueryError, QueryErrors};
pub use parse::{ParsedQuery, Term, TermKind, parse};
pub use query::{Filter, ScopedText, SessionQuery};
pub use text::{MIN_PREFIX_CHARS, TextKind, TextTerm, is_url_shaped};
pub use values::{DateValue, RelativeUnit};

/// A byte range of the query text: `&input[start..end]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    /// The first byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
}

/// The number of characters (Unicode scalar values) of `input` before the
/// byte offset `byte`: the position the CLI and the wire report.
///
/// `byte` must be a character boundary of `input` (every offset this crate
/// returns is); an offset past the end counts every character.
pub fn char_offset(input: &str, byte: usize) -> usize {
    input
        .get(..byte.min(input.len()))
        .map_or_else(|| input.chars().count(), |s| s.chars().count())
}
