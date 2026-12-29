// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox search (`specs/Inbox-Prioritization.md` § Searching the inbox;
//! WINBOX-REQ4, AFB-REQ8): one grammar and one matcher for the server's
//! `GET /api/v1/inbox?q=`, the cursor routes and `ah inbox list --search`.
//!
//! The WebUI's matcher (`webui/shared/src/viewmodel/inbox-search.ts`) is the
//! same function in TypeScript. Both are proven to agree by the case table
//! `tests/fixtures/inbox_search_cases.json`, which this module's tests and the
//! TypeScript tests read.
//!
//! **Grammar.** Terms separated by whitespace ([`is_inbox_whitespace`]); a
//! term is `tag:<value>`, `session:<value>` or a bare `<value>`. Double quotes
//! hold whitespace inside a term and are not part of its value (an
//! unterminated quote runs to the end). Inside quotes `\"` is a literal `"`
//! and `\\` a literal `\`; any other backslash is itself. A prefix is read
//! only from the term's unquoted head (`"tag:x"` is a bare `tag:x`) and
//! compares ignoring ASCII case. A term whose value is empty is ignored, and a
//! query with no terms is no search. [`quote_search_value`] writes a value
//! back so it parses as itself.
//!
//! **Matching.** Values and the item's words compare in Unicode lower case. A
//! `tag:` term matches a tag equal to it; a `session:` term matches when it is
//! a whole-token part of one of the originating session's names (the
//! characters either side of it, where there are any, are outside
//! `[A-Za-z0-9_-]`); a bare term matches when it is any part of a tag or of
//! one of those names. An item matches when it matches every term.

use crate::InboxItem;

/// One term of a search, its value in lower case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxSearchTerm {
    /// `tag:<value>`: a tag equal to the value.
    Tag(String),
    /// `session:<value>`: part of a name of the originating session.
    Session(String),
    /// A bare value: part of a tag or of a name of the originating session.
    Any(String),
}

/// A parsed search: every term must match. Empty when nothing is searched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxSearch {
    terms: Vec<InboxSearchTerm>,
}

/// What a search looks at in an item: its tags and the names of its
/// originating session (the session's id, title, label, handle and handle
/// name; or, for an item no session raised, its task's id and title).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxSearchSubject<'a> {
    pub tags: &'a [String],
    pub names: Vec<&'a str>,
}

impl<'a> InboxSearchSubject<'a> {
    /// The subject of an inbox item.
    pub fn of_item(item: &'a InboxItem) -> Self {
        let mut names = Vec::new();
        if let Some(session) = &item.session {
            names.push(session.id.as_str());
            names.extend(session.title.as_deref());
            if !session.label.is_empty() {
                names.push(session.label.as_str());
            }
            if let Some(handle) = &session.handle {
                names.push(handle.display.as_str());
                names.push(handle.name.as_str());
            }
        } else {
            names.extend(item.task_id.as_deref());
            names.extend(item.task_title.as_deref());
        }
        Self {
            tags: &item.tags,
            names,
        }
    }
}

/// Whether `c` separates search terms and is trimmed from tags: ASCII TAB
/// through CR (U+0009..U+000D), and the Unicode space separators (`Zs`:
/// U+0020, U+00A0, U+1680, U+2000..U+200A, U+202F, U+205F, U+3000, as of
/// Unicode 16.0). Not U+0085, U+2028, U+2029 or U+FEFF, which Rust's
/// `char::is_whitespace` or JavaScript's `\s` count, so the server and the
/// WebUI (`isInboxWhitespace`) split and trim at exactly the same characters.
/// <https://www.unicode.org/Public/16.0.0/ucd/extracted/DerivedGeneralCategory.txt>
pub fn is_inbox_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
    )
}

/// `text` without [`is_inbox_whitespace`] at either end.
pub fn trim_inbox_whitespace(text: &str) -> &str {
    text.trim_matches(is_inbox_whitespace)
}

/// One term as written: its value with quotes removed and escapes read, and
/// the byte length of its unquoted head, the only part a prefix is read from.
struct RawTerm {
    text: String,
    head: usize,
}

/// Split `query` into terms at whitespace outside double quotes (module docs,
/// "Grammar").
fn raw_terms(query: &str) -> Vec<RawTerm> {
    let mut terms = Vec::new();
    let mut current = RawTerm {
        text: String::new(),
        head: 0,
    };
    // Whether a term is under way (`""` is one, with an empty value), and
    // whether its unquoted head has ended.
    let mut started = false;
    let mut head_ended = false;
    let mut quoted = false;
    let mut chars = query.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            match ch {
                '\\' if matches!(chars.peek(), Some('"' | '\\')) => {
                    current.text.extend(chars.next());
                }
                '"' => quoted = false,
                _ => current.text.push(ch),
            }
        } else if ch == '"' {
            quoted = true;
            started = true;
            head_ended = true;
        } else if is_inbox_whitespace(ch) {
            if started {
                terms.push(std::mem::replace(
                    &mut current,
                    RawTerm {
                        text: String::new(),
                        head: 0,
                    },
                ));
            }
            started = false;
            head_ended = false;
        } else {
            current.text.push(ch);
            started = true;
            if !head_ended {
                current.head += ch.len_utf8();
            }
        }
    }
    if started {
        terms.push(current);
    }
    terms
}

/// `raw`'s value after `prefix` when its unquoted head starts with it,
/// ignoring ASCII case.
fn strip_prefix_ignore_case<'r>(raw: &'r RawTerm, prefix: &str) -> Option<&'r str> {
    let head = raw.text.get(..raw.head)?;
    let start = head.get(..prefix.len())?;
    start.eq_ignore_ascii_case(prefix).then(|| &raw.text[prefix.len()..])
}

/// Whether `c` continues a token for a `session:` term's boundary test.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Whether `value` occurs in `name` with no token character right before or
/// right after it (module docs, "Matching").
fn contains_whole_token(name: &str, value: &str) -> bool {
    // Every start, overlapping ones included: the first occurrence may sit
    // inside a token while a later, overlapping one does not.
    name.char_indices().any(|(at, _)| {
        name[at..].starts_with(value) && {
            let before = name[..at].chars().next_back();
            let after = name[at + value.len()..].chars().next();
            !before.is_some_and(is_token_char) && !after.is_some_and(is_token_char)
        }
    })
}

/// `value` written so it parses back as one term with this value: bare when
/// it holds no whitespace, quote or backslash and is not empty, else in double
/// quotes with `\` and `"` escaped. The tag pills and the originating-session
/// indicators write their terms with it.
pub fn quote_search_value(value: &str) -> String {
    let plain = !value.is_empty()
        && !value.chars().any(|c| is_inbox_whitespace(c) || c == '"' || c == '\\');
    if plain {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

impl InboxSearch {
    /// Parse a query (module docs, "Grammar").
    pub fn parse(query: &str) -> Self {
        let mut search = Self::default();
        for raw in raw_terms(query) {
            let term = if let Some(rest) = strip_prefix_ignore_case(&raw, "tag:") {
                InboxSearchTerm::Tag(rest.to_lowercase())
            } else if let Some(rest) = strip_prefix_ignore_case(&raw, "session:") {
                InboxSearchTerm::Session(rest.to_lowercase())
            } else {
                InboxSearchTerm::Any(raw.text.to_lowercase())
            };
            search.push(term);
        }
        search
    }

    /// The search of the REST parameters `q`, `tag` and `session`: the query,
    /// with `tag:<tag>` and `session:<session>` added
    /// (`specs/REST-Service/API.md` § Inbox).
    pub fn from_params(q: Option<&str>, tag: Option<&str>, session: Option<&str>) -> Self {
        let mut search = Self::parse(q.unwrap_or_default());
        if let Some(tag) = tag {
            search.push(InboxSearchTerm::Tag(
                trim_inbox_whitespace(tag).to_lowercase(),
            ));
        }
        if let Some(session) = session {
            search.push(InboxSearchTerm::Session(
                trim_inbox_whitespace(session).to_lowercase(),
            ));
        }
        search
    }

    /// Add a term, unless its value is empty.
    fn push(&mut self, term: InboxSearchTerm) {
        let empty = match &term {
            InboxSearchTerm::Tag(v) | InboxSearchTerm::Session(v) | InboxSearchTerm::Any(v) => {
                v.is_empty()
            }
        };
        if !empty {
            self.terms.push(term);
        }
    }

    /// The terms, in the order given.
    pub fn terms(&self) -> &[InboxSearchTerm] {
        &self.terms
    }

    /// Whether nothing is searched (every item matches).
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Whether `subject` matches every term.
    pub fn matches_subject(&self, subject: &InboxSearchSubject<'_>) -> bool {
        if self.terms.is_empty() {
            return true;
        }
        let tags: Vec<String> = subject.tags.iter().map(|tag| tag.to_lowercase()).collect();
        let names: Vec<String> = subject.names.iter().map(|name| name.to_lowercase()).collect();
        self.terms.iter().all(|term| match term {
            InboxSearchTerm::Tag(value) => tags.iter().any(|tag| tag == value),
            InboxSearchTerm::Session(value) => {
                names.iter().any(|name| contains_whole_token(name, value))
            }
            InboxSearchTerm::Any(value) => {
                tags.iter().any(|tag| tag.contains(value))
                    || names.iter().any(|name| name.contains(value))
            }
        })
    }

    /// Whether `item` matches every term.
    pub fn matches(&self, item: &InboxItem) -> bool {
        self.matches_subject(&InboxSearchSubject::of_item(item))
    }

    /// Keep the items that match, in their order and with their positions
    /// (`specs/Inbox-Prioritization.md` § Searching the inbox, "Order and
    /// positions").
    pub fn retain(&self, items: &mut Vec<InboxItem>) {
        if !self.is_empty() {
            items.retain(|item| self.matches(item));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        query: String,
        /// The subject fields of an inbox item (`tags`, `session` with `id`,
        /// `title`, `label`, `handle`; `taskId`, `taskTitle`), as the wire
        /// spells them.
        item: serde_json::Value,
        matches: bool,
    }

    #[derive(serde::Deserialize)]
    struct ParseCase {
        query: String,
        /// `[kind, value]` pairs: `tag`, `session` or `any`.
        terms: Vec<(String, String)>,
    }

    #[derive(serde::Deserialize)]
    struct QuoteCase {
        value: String,
        written: String,
    }

    #[derive(serde::Deserialize)]
    struct Table {
        parse: Vec<ParseCase>,
        cases: Vec<Case>,
        quote: Vec<QuoteCase>,
    }

    fn table() -> Table {
        serde_json::from_str(include_str!("../tests/fixtures/inbox_search_cases.json"))
            .expect("the shared case table parses")
    }

    /// A real [`InboxItem`] carrying the case's subject fields, every other
    /// field a plain value, so the case goes through
    /// [`InboxSearchSubject::of_item`] as the server's items do. Read from the
    /// wire form rather than written as a struct literal, so a field added to
    /// `InboxItem` later does not touch this test.
    fn item_of(fields: &serde_json::Value) -> InboxItem {
        let wire = |value: serde_json::Result<serde_json::Value>| value.expect("a wire value");
        let mut item = serde_json::json!({
            "id": "item-1",
            "kind": wire(serde_json::to_value(crate::InboxItemKind::BlockedQuestion)),
            "priority": wire(serde_json::to_value(ah_domain_types::SessionPriority::Normal)),
            "effectivePriority": wire(serde_json::to_value(
                ah_domain_types::SessionPriority::Normal
            )),
            "position": 1,
            "explanation": "Normal priority",
            "enteredAt": "2026-12-23T10:00:00Z",
        });
        let object = item.as_object_mut().expect("an object");
        for (key, value) in fields.as_object().expect("a case item is an object") {
            object.insert(key.clone(), value.clone());
        }
        if let Some(session) = object.get_mut("session").and_then(|s| s.as_object_mut()) {
            session.insert(
                "agent".into(),
                wire(serde_json::to_value(ah_domain_types::AgentSoftware::Claude)),
            );
            session.insert(
                "status".into(),
                wire(serde_json::to_value(crate::SessionStatus::Running)),
            );
            if let Some(handle) = session.get_mut("handle").and_then(|h| h.as_object_mut()) {
                let display = handle["display"].as_str().unwrap_or_default().to_string();
                let qualifier = display.split(':').next().unwrap_or_default().to_string();
                handle.insert("scope".into(), "host".into());
                handle.insert("qualifier".into(), qualifier.into());
            }
        }
        serde_json::from_value(item).expect("the case item is an inbox item")
    }

    fn kind(term: &InboxSearchTerm) -> (String, String) {
        match term {
            InboxSearchTerm::Tag(v) => ("tag".into(), v.clone()),
            InboxSearchTerm::Session(v) => ("session".into(), v.clone()),
            InboxSearchTerm::Any(v) => ("any".into(), v.clone()),
        }
    }

    #[test]
    fn inbox_search_parses_as_the_shared_table_says() {
        let table = table();
        // Anti-vacuity: the table exercises every term kind and quoting.
        assert!(
            table.parse.len() >= 8,
            "the table has {} parse cases",
            table.parse.len()
        );
        for case in &table.parse {
            let got: Vec<(String, String)> =
                InboxSearch::parse(&case.query).terms().iter().map(kind).collect();
            assert_eq!(got, case.terms, "parse of {:?}", case.query);
        }
    }

    #[test]
    fn inbox_search_cases_agree_with_the_shared_table() {
        let table = table();
        let (yes, no) = table.cases.iter().partition::<Vec<_>, _>(|case| case.matches);
        // Anti-vacuity: both outcomes are exercised, many times.
        assert!(
            yes.len() >= 10 && no.len() >= 10,
            "{} match, {} do not",
            yes.len(),
            no.len()
        );
        let mut failures = Vec::new();
        for case in &table.cases {
            let item = item_of(&case.item);
            let got = InboxSearch::parse(&case.query).matches(&item);
            if got != case.matches {
                failures.push(format!("{}: {:?} gave {got}", case.name, case.query));
            }
        }
        assert!(
            failures.is_empty(),
            "cases that disagree:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn quoting_writes_the_shared_table_and_parses_back() {
        let table = table();
        // Anti-vacuity: bare, spaced, quote, backslash and empty values.
        assert!(
            table.quote.len() >= 6,
            "the table has {} quote cases",
            table.quote.len()
        );
        for case in &table.quote {
            let written = quote_search_value(&case.value);
            assert_eq!(written, case.written, "quote of {:?}", case.value);
            // A pill's term finds the tag it was written from.
            let terms = InboxSearch::parse(&format!("tag:{written}")).terms().to_vec();
            if case.value.is_empty() {
                assert!(terms.is_empty(), "an empty value is no term");
            } else {
                assert_eq!(terms, vec![InboxSearchTerm::Tag(case.value.to_lowercase())]);
            }
        }
    }

    #[test]
    fn whitespace_is_tab_to_cr_and_the_space_separators_only() {
        for c in [
            '\t', '\n', '\u{000B}', '\u{000C}', '\r', ' ', '\u{00A0}', '\u{1680}',
        ] {
            assert!(is_inbox_whitespace(c), "U+{:04X}", u32::from(c));
        }
        for c in ('\u{2000}'..='\u{200A}').chain(['\u{202F}', '\u{205F}', '\u{3000}']) {
            assert!(is_inbox_whitespace(c), "U+{:04X}", u32::from(c));
        }
        // Rust's `char::is_whitespace` or JavaScript's `\s` count these; the
        // inbox does not.
        for c in [
            '\u{0085}', '\u{2028}', '\u{2029}', '\u{FEFF}', '\u{200B}', 'a', '#',
        ] {
            assert!(!is_inbox_whitespace(c), "U+{:04X}", u32::from(c));
        }
        assert_eq!(trim_inbox_whitespace("\u{3000} a b\u{00A0}"), "a b");
        assert_eq!(trim_inbox_whitespace("\u{0085}a"), "\u{0085}a");
    }

    #[test]
    fn from_params_adds_the_tag_and_session_terms() {
        let search = InboxSearch::from_params(Some("bios"), Some(" Release-Gate "), Some("fix"));
        assert_eq!(
            search.terms(),
            &[
                InboxSearchTerm::Any("bios".into()),
                InboxSearchTerm::Tag("release-gate".into()),
                InboxSearchTerm::Session("fix".into()),
            ]
        );
        assert!(InboxSearch::from_params(None, Some(" "), None).is_empty());
        assert!(InboxSearch::from_params(Some("  "), None, None).is_empty());
    }
}
