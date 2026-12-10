// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI's reading of a session-search query (HSS3;
//! `specs/Hub-Synced-Session-Search.md`, "The CLI (HSS3)", and
//! `specs/CLI/search.md`).
//!
//! `ah search --sessions` and `ah session show --around` parse their query
//! with the language's one parser (`ah_search_query`) before they ask the
//! hub, so a bad query is refused with the operator and its position and the
//! hub is never asked. What the parser accepts is then mapped onto what
//! today's hub serves ([`plan_hub_request`]): the free-text words become the
//! canonical `q`, and an `agent:` filter its `agent` parameter. Every other
//! operator, an exclusion (`-word`) among them, parses but is refused here as
//! `not_served`, naming the operator:
//! the hub reads `q` as plain words until its backend reads the language
//! (after SDS30), so sending it would silently search for something else,
//! and filtering the hub's hits on the client would only look like the
//! backend. When the hub learns an operator, it moves into
//! [`HubCapabilities`] and nothing else here changes.
//!
//! Which terms are errors, and their codes, operators and positions, are the
//! parser's alone: this module adds only the hub-capability refusals and the
//! CLI's own two codes (`incomplete_key`, `missing_query`).

use std::fmt::Write as _;

use ah_search_query::{ErrorReport, Span, TermKind, TextKind, char_offset, parse};
use serde::Serialize;

/// The version of the machine-readable output of `ah search --sessions` and
/// of its error document (`specs/CLI/search.md`, "Machine-readable output").
/// Raised only for a change that removes or changes the meaning of a field;
/// adding a field keeps it.
pub const SCHEMA_VERSION: u32 = 1;

/// The code of an operator the language has but today's hub cannot honour.
pub const NOT_SERVED: &str = "not_served";
/// The code of a pending `?` term (`?`, `?ti`): the CLI has no `?` menu.
pub const INCOMPLETE_KEY: &str = "incomplete_key";
/// The code of a query with no term at all.
pub const MISSING_QUERY: &str = "missing_query";

/// What a hub serves of the language, and so what a query may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubCapabilities {
    /// The filter keys the hub takes as request parameters, each with one
    /// value, not negated.
    pub filter_keys: &'static [&'static str],
    /// What the refusal of any other operator says the command does
    /// instead.
    pub refusal_hint: &'static str,
}

/// `GET /api/v1/search/sessions` today: `q` read as plain words, and
/// `agent` (FSA5).
pub const SEARCH_ENDPOINT: HubCapabilities = HubCapabilities {
    filter_keys: &["agent"],
    refusal_hint: "this hub reads its query as plain words and an agent: filter until it reads \
                   the language",
};

/// `GET /api/v1/sessions/{id}/excerpt` today: `around` read as plain words.
pub const EXCERPT_ENDPOINT: HubCapabilities = HubCapabilities {
    filter_keys: &[],
    refusal_hint: "--around locates plain words in one session",
};

/// One reason a query is refused, in the shape of the language's errors
/// (`specs/Hub-Synced-Session-Search.md`, "Errors"): positions are
/// zero-based character offsets, `end` exclusive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryProblem {
    /// One of the parser's codes, or `not_served`, `incomplete_key` or
    /// `missing_query`.
    pub code: String,
    /// The construct at fault, as typed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    /// Where the operator starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    /// The first character of the term.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<usize>,
    /// One past the last character of the term.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
    /// One line for people.
    pub message: String,
}

impl From<ErrorReport> for QueryProblem {
    fn from(report: ErrorReport) -> Self {
        Self {
            code: report.code.as_str().to_string(),
            operator: Some(report.operator),
            position: Some(report.position),
            start: Some(report.start),
            end: Some(report.end),
            message: report.message,
        }
    }
}

impl QueryProblem {
    /// A problem of the term at `span` of `input`, whose operator starts at
    /// byte `operator_at`.
    fn at(
        input: &str,
        span: Span,
        code: &str,
        operator: &str,
        operator_at: usize,
        message: String,
    ) -> Self {
        Self {
            code: code.to_string(),
            operator: Some(operator.to_string()),
            position: Some(char_offset(input, operator_at)),
            start: Some(char_offset(input, span.start)),
            end: Some(char_offset(input, span.end)),
            message,
        }
    }

    /// A problem of the whole query, with no position.
    fn whole(code: &str, message: String) -> Self {
        Self {
            code: code.to_string(),
            operator: None,
            position: None,
            start: None,
            end: None,
            message,
        }
    }
}

/// What the client sends the hub for a query that passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HubRequest {
    /// The free-text words, one space apart, in the order typed.
    pub q: String,
    /// The one `agent:` value, if the query has one.
    pub agent: Option<String>,
}

/// `query` with the operators the command's flags stand for appended:
/// `--agent <a>` is `agent:<a>` (HSS-AREQ6: the flags are shorthands). A
/// value with whitespace, a quote or a backslash is quoted as the language
/// quotes a value, so the parser reads it whole; a comma stays a comma, the
/// language's list of alternatives.
pub fn with_flag_operators(query: &str, agent: Option<&str>) -> String {
    let mut combined = query.trim().to_string();
    if let Some(agent) = agent {
        if !combined.is_empty() {
            combined.push(' ');
        }
        combined.push_str("agent:");
        combined.push_str(&quote_value(agent));
    }
    combined
}

fn quote_value(value: &str) -> String {
    if !value.is_empty() && !value.chars().any(|c| c.is_whitespace() || c == '"' || c == '\\') {
        return value.to_string();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// The operator of a filter or scope term as typed: the sigil (`@`, `-#`),
/// else everything up to and including the first `:` (`-host:`, `?agent:`).
fn typed_operator(term: &str) -> &str {
    let unsigned = term.strip_prefix('-').unwrap_or(term);
    let sigil = unsigned.chars().next().is_some_and(|c| !c.is_ascii_alphanumeric() && c != '?');
    if sigil {
        let len = term.len() - unsigned.len() + unsigned.chars().next().map_or(0, char::len_utf8);
        return &term[..len];
    }
    term.find(':').map_or(term, |colon| &term[..=colon])
}

/// Parses `query` and maps it onto what a hub with `capabilities` serves.
///
/// # Errors
///
/// Every problem of the query, in the order of its terms: the parser's
/// errors, a pending `?` term (`incomplete_key`), each operator the hub
/// cannot honour (`not_served`), and no words to search (`not_served` on
/// the filter that stands alone, or `missing_query`). The hub is asked only
/// when there is none.
pub fn plan_hub_request(
    query: &str,
    capabilities: HubCapabilities,
) -> Result<HubRequest, Vec<QueryProblem>> {
    let parsed = parse(query);
    let mut problems = Vec::new();
    let mut words: Vec<&str> = Vec::new();
    let mut filters: Vec<(String, String, Span, String)> = Vec::new();
    let hint = capabilities.refusal_hint;
    for term in &parsed.terms {
        let typed = &query[term.span.start..term.span.end];
        match &term.kind {
            TermKind::Invalid(error) => problems.push(error.report(query).into()),
            TermKind::Pending => problems.push(QueryProblem::at(
                query,
                term.span,
                INCOMPLETE_KEY,
                typed,
                term.span.start,
                format!(
                    "{typed} is a key being chosen; the CLI has no ? menu: write key:value (ah search --help-query lists the keys)"
                ),
            )),
            TermKind::Text(text) => match text.kind {
                // A URL is plain text to today's hub, which matches it as
                // FSA5 does (a PR URL finds its session).
                TextKind::Word | TextKind::Url => words.push(typed),
                TextKind::Phrase => problems.push(QueryProblem::at(
                    query,
                    term.span,
                    NOT_SERVED,
                    "\"",
                    term.span.start,
                    format!(
                        "A quoted phrase is not served by this hub yet ({hint}); drop the quotes to search the words"
                    ),
                )),
                TextKind::Prefix => {
                    let star = term.span.start + typed.trim_end_matches('*').len();
                    problems.push(QueryProblem::at(
                        query,
                        term.span,
                        NOT_SERVED,
                        "*",
                        star,
                        format!("prefix* is not served by this hub yet ({hint})"),
                    ));
                }
            },
            // Today's hub reads `q` as plain words, so `-draft` sent there
            // would search for `draft`: the opposite of the exclusion.
            TermKind::Exclusion(_) => problems.push(QueryProblem::at(
                query,
                term.span,
                NOT_SERVED,
                "-",
                term.span.start,
                format!(
                    "The exclusion {typed} is not served by this hub yet ({hint}); sent as words it would search for what it excludes"
                ),
            )),
            TermKind::Scope { key, .. } => problems.push(QueryProblem::at(
                query,
                term.span,
                NOT_SERVED,
                typed_operator(typed),
                term.span.start,
                format!("The scope {key}: is not served by this hub yet ({hint})"),
            )),
            TermKind::Filter {
                key,
                negated,
                values,
                date,
                ..
            } => {
                let operator = typed_operator(typed);
                let served = capabilities.filter_keys.contains(&key.as_str());
                let refusal = if !served || date.is_some() {
                    Some(format!("{key}: is not served by this hub yet ({hint})"))
                } else if *negated {
                    Some(format!("-{key}: is not served by this hub yet ({hint})"))
                } else if values.len() != 1 {
                    Some(format!(
                        "More than one {key}: value is not served by this hub yet ({hint})"
                    ))
                } else {
                    None
                };
                match refusal {
                    Some(message) => problems.push(QueryProblem::at(
                        query,
                        term.span,
                        NOT_SERVED,
                        operator,
                        term.span.start,
                        message,
                    )),
                    None => filters.push((
                        key.clone(),
                        values[0].clone(),
                        term.span,
                        operator.to_string(),
                    )),
                }
            }
        }
    }
    // A served key named twice with different values is a list of
    // alternatives (the language's rule), which the hub's one parameter
    // cannot carry; the same value twice is the same filter.
    let mut agent: Option<String> = None;
    for (key, value, span, operator) in &filters {
        if key != "agent" {
            continue;
        }
        match &agent {
            Some(existing) if existing.to_lowercase() != value.to_lowercase() => {
                problems.push(QueryProblem::at(
                    query,
                    *span,
                    NOT_SERVED,
                    operator,
                    span.start,
                    format!("More than one {key}: value is not served by this hub yet ({hint})"),
                ));
            }
            Some(_) => {}
            None => agent = Some(value.clone()),
        }
    }
    if problems.is_empty() && words.is_empty() {
        problems.push(match filters.first() {
            Some((key, _, span, operator)) => QueryProblem::at(
                query,
                *span,
                NOT_SERVED,
                operator,
                span.start,
                format!(
                    "{key}: without words to search is not served by this hub yet ({hint}); add a word"
                ),
            ),
            None => QueryProblem::whole(MISSING_QUERY, "The query has no term".to_string()),
        });
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(HubRequest {
        q: words.join(" "),
        agent,
    })
}

/// The problems of `query` for people: each one's code and message, and,
/// where it has a position, the query with the term underlined and a caret
/// under the operator.
pub fn render_problems(query: &str, problems: &[QueryProblem]) -> String {
    let mut out = String::new();
    let count = problems.len();
    let _ = writeln!(
        out,
        "error: the query was refused ({count} problem{}); the hub was not asked",
        if count == 1 { "" } else { "s" }
    );
    for problem in problems {
        let _ = writeln!(out);
        let _ = writeln!(out, "{}: {}", problem.code, problem.message);
        if let (Some(position), Some(start), Some(end)) =
            (problem.position, problem.start, problem.end)
        {
            let _ = writeln!(out, "  {query}");
            let mut marks = String::new();
            for index in 0..end.max(position + 1) {
                marks.push(if index == position {
                    '^'
                } else if index >= start && index < end {
                    '~'
                } else {
                    ' '
                });
            }
            let _ = writeln!(out, "  {}", marks.trim_end());
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "See `ah search --help-query` for the language.");
    out
}

/// The machine-readable error document of a refused query or a failed
/// request: the schema version, the query and every problem.
#[derive(Debug, Clone, Serialize)]
pub struct ErrorDocument<'a> {
    /// [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// The query as the command read it (flags' operators appended).
    pub query: &'a str,
    /// Every problem.
    pub errors: &'a [QueryProblem],
}

impl QueryProblem {
    /// A failed request (transport or server), which has no position.
    pub fn request_failed(message: String) -> Self {
        Self::whole("request_failed", message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(problems: &[QueryProblem]) -> Vec<(&str, Option<&str>, Option<usize>)> {
        problems
            .iter()
            .map(|p| (p.code.as_str(), p.operator.as_deref(), p.position))
            .collect()
    }

    #[test]
    fn words_become_the_canonical_q() {
        let request = plan_hub_request("  lease   conflict  retry ", SEARCH_ENDPOINT).unwrap();
        assert_eq!(request.q, "lease conflict retry");
        assert_eq!(request.agent, None);
    }

    #[test]
    fn an_agent_filter_becomes_the_agent_parameter_in_every_spelling() {
        for query in [
            "retry agent:codex",
            "agent:codex retry",
            "?agent:codex retry",
            "@codex retry",
            "retry agent:Codex",
            "retry agent:codex agent:codex",
        ] {
            let request = plan_hub_request(query, SEARCH_ENDPOINT).unwrap();
            assert_eq!(request.q, "retry", "{query}");
            assert_eq!(request.agent.as_deref(), Some("codex"), "{query}");
        }
    }

    #[test]
    fn the_agent_flag_is_the_agent_operator() {
        let flag = with_flag_operators("retry", Some("codex"));
        assert_eq!(flag, "retry agent:codex");
        assert_eq!(
            plan_hub_request(&flag, SEARCH_ENDPOINT),
            plan_hub_request("retry agent:codex", SEARCH_ENDPOINT)
        );
        assert_eq!(
            with_flag_operators("retry", Some("a b")),
            "retry agent:\"a b\""
        );
        assert_eq!(
            with_flag_operators("retry", Some("a\"b")),
            "retry agent:\"a\\\"b\""
        );
        assert_eq!(with_flag_operators("retry", Some("")), "retry agent:\"\"");
        assert_eq!(with_flag_operators("retry", None), "retry");
    }

    #[test]
    fn parser_errors_keep_their_code_operator_and_position() {
        let problems = plan_hub_request("retry fix.*test colour:red", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                ("regex_unsupported", Some(".*"), Some(9)),
                ("unknown_key", Some("colour:"), Some(16)),
            ]
        );
        assert_eq!(problems[0].start, Some(6));
        assert_eq!(problems[0].end, Some(15));
    }

    #[test]
    fn positions_count_characters() {
        let problems = plan_hub_request("héllo ab*", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("prefix_too_short", Some("*"), Some(8))]
        );
    }

    #[test]
    fn operators_the_hub_cannot_honour_are_refused_by_name() {
        let problems = plan_hub_request(
            "retry title: -agent:codex host:a \"a phrase\" flak* since:7d #main @a,b -draft",
            SEARCH_ENDPOINT,
        )
        .unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![
                ("not_served", Some("title:"), Some(6)),
                ("not_served", Some("-agent:"), Some(13)),
                ("not_served", Some("host:"), Some(26)),
                ("not_served", Some("\""), Some(33)),
                ("not_served", Some("*"), Some(48)),
                ("not_served", Some("since:"), Some(50)),
                ("not_served", Some("#"), Some(59)),
                ("not_served", Some("@"), Some(65)),
                ("not_served", Some("-"), Some(70)),
            ]
        );
    }

    /// `sort:` is an order the hub does not serve yet: refused like any
    /// other operator, never applied by sorting on the client.
    #[test]
    fn a_sort_is_refused_until_the_hub_serves_it() {
        let problems = plan_hub_request("retry sort:recent", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("not_served", Some("sort:"), Some(6))]
        );
    }

    /// A URL is a served text term: sent as typed, in `q`, beside the other
    /// words and the agent; `url:` stays a filter the hub does not serve.
    #[test]
    fn a_url_is_sent_as_text() {
        let pr = "https://github.com/example-org/ledger/pull/4242";
        let request = plan_hub_request(&format!("@codex merged {pr}"), SEARCH_ENDPOINT).unwrap();
        assert_eq!(request.q, format!("merged {pr}"));
        assert_eq!(request.agent.as_deref(), Some("codex"));
        assert_eq!(plan_hub_request(pr, EXCERPT_ENDPOINT).unwrap().q, pr);
        let problems = plan_hub_request(&format!("url:{pr}"), SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("not_served", Some("url:"), Some(0))]
        );
    }

    /// An exclusion is refused, never sent: today's hub reads `q` as plain
    /// words, so `-draft` there would search for `draft`. Every spelling of
    /// it (phrase, prefix, URL) is refused at its `-`, for the search and
    /// the excerpt; an exclusion alone stays the parser's `exclusion_only`.
    #[test]
    fn an_exclusion_is_refused_until_the_hub_serves_it() {
        let pr = "https://github.com/example-org/ledger/pull/4242";
        for (query, position) in [
            ("retry -draft".to_string(), 6),
            ("retry -\"wip commit\"".to_string(), 6),
            ("retry -migrat*".to_string(), 6),
            (format!("retry -{pr}"), 6),
            ("@codex retry -draft".to_string(), 13),
        ] {
            let problems = plan_hub_request(&query, SEARCH_ENDPOINT).unwrap_err();
            assert_eq!(
                codes(&problems),
                vec![("not_served", Some("-"), Some(position))],
                "{query}"
            );
            assert!(problems[0].message.contains("exclusion"), "{query}");
        }
        let problems = plan_hub_request("backoff -draft", EXCERPT_ENDPOINT).unwrap_err();
        assert_eq!(codes(&problems), vec![("not_served", Some("-"), Some(8))]);
        let problems = plan_hub_request("-draft", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("exclusion_only", Some("-"), Some(0))]
        );
    }

    #[test]
    fn two_different_agents_are_refused() {
        let problems = plan_hub_request("retry agent:a agent:b", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("not_served", Some("agent:"), Some(14))]
        );
    }

    #[test]
    fn a_filter_without_words_is_refused() {
        let problems = plan_hub_request("agent:codex", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("not_served", Some("agent:"), Some(0))]
        );
        let problems = plan_hub_request("   ", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(codes(&problems), vec![("missing_query", None, None)]);
    }

    #[test]
    fn a_pending_key_is_refused() {
        let problems = plan_hub_request("retry ?ti", SEARCH_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("incomplete_key", Some("?ti"), Some(6))]
        );
    }

    #[test]
    fn the_excerpt_takes_words_only() {
        assert_eq!(
            plan_hub_request("jittered backoff", EXCERPT_ENDPOINT).unwrap().q,
            "jittered backoff"
        );
        let problems = plan_hub_request("backoff agent:codex", EXCERPT_ENDPOINT).unwrap_err();
        assert_eq!(
            codes(&problems),
            vec![("not_served", Some("agent:"), Some(8))]
        );
    }

    /// The agents' guide (`ah-lib/skills/Session-Search.md`) starts its loop
    /// with a query the hub serves today, and sends agents to
    /// `--help-query` for the keys.
    #[test]
    fn the_agents_guide_starts_with_a_served_query() {
        const GUIDE: &str = include_str!("../../../ah-lib/skills/Session-Search.md");
        let line = GUIDE
            .lines()
            .find(|line| line.starts_with("ah search --sessions --format jsonl '"))
            .expect("the guide's first search");
        let query = line.split('\'').nth(1).expect("a single-quoted query");
        let request = plan_hub_request(query, SEARCH_ENDPOINT).expect("served today");
        assert_eq!(request.agent.as_deref(), Some("claude-code"));
        assert!(GUIDE.contains("ah search --help-query"));
        for code in [NOT_SERVED, "request_failed"] {
            assert!(GUIDE.contains(code), "{code}");
        }
    }

    #[test]
    fn the_rendering_puts_a_caret_under_the_operator() {
        let query = "retry fix.*test";
        let problems = plan_hub_request(query, SEARCH_ENDPOINT).unwrap_err();
        let text = render_problems(query, &problems);
        let lines: Vec<&str> = text.lines().collect();
        let at = lines.iter().position(|line| *line == format!("  {query}")).unwrap();
        assert_eq!(lines[at + 1], "        ~~~^~~~~~");
        assert!(text.contains("regex_unsupported: "), "{text}");
        assert!(text.contains("the hub was not asked"), "{text}");
    }
}
