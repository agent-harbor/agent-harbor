// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The structured session-search query and its errors
//! (`specs/Hub-Synced-Session-Search.md`, "The session-search query
//! language (HSS2)"). No mocks: the parser is a pure function over the real
//! catalogue file.

use ah_search_query::{
    DateValue, ErrorCode, Filter, RelativeUnit, ScopedText, SessionQuery, TermKind, TextKind,
    TextTerm, catalogue, parse,
};

fn query(input: &str) -> SessionQuery {
    SessionQuery::parse(input).unwrap_or_else(|errors| panic!("{input:?}: {errors}"))
}

fn errors(input: &str) -> Vec<(ErrorCode, String, usize, usize, usize)> {
    let errors = SessionQuery::parse(input).expect_err(input);
    errors
        .reports(input)
        .into_iter()
        .map(|r| (r.code, r.operator, r.position, r.start, r.end))
        .collect()
}

fn err(
    code: ErrorCode,
    operator: &str,
    position: usize,
    start: usize,
    end: usize,
) -> (ErrorCode, String, usize, usize, usize) {
    (code, operator.to_string(), position, start, end)
}

fn word(text: &str) -> TextTerm {
    TextTerm {
        kind: TextKind::Word,
        text: text.into(),
    }
}

fn filter(key: &str, negated: bool, values: &[&str]) -> Filter {
    Filter {
        key: key.into(),
        negated,
        values: values.iter().map(|v| (*v).into()).collect(),
    }
}

#[test]
fn empty_query_is_empty() {
    assert!(query("").is_empty());
    assert!(query("  ?  ").is_empty());
    assert!(!query("x").is_empty());
}

#[test]
fn every_scope_key_stands_alone_or_takes_a_term() {
    for scope in ["title", "session", "content", "issue", "milestone"] {
        let alone = query(&format!("{scope}:"));
        assert_eq!(alone.scopes, [scope]);
        assert!(alone.scoped_text.is_empty());
        let with = query(&format!("{scope}:flaky"));
        assert_eq!(
            with.scoped_text,
            [ScopedText {
                scope: scope.into(),
                text: word("flaky")
            }]
        );
        assert_eq!(
            errors(&format!("-{scope}:x"))[0].0,
            ErrorCode::NegationUnsupported
        );
    }
}

#[test]
fn no_scope_searches_everything_and_scopes_combine() {
    let q = query("flaky");
    assert!(q.scopes.is_empty());
    assert_eq!(q.text, [word("flaky")]);
    let q = query("title: issue: title: flaky");
    assert_eq!(q.scopes, ["title", "issue"]);
    assert_eq!(q.text, [word("flaky")]);
    let q = query(r#"title:"flaky test" content:time*"#);
    assert_eq!(q.scopes, ["title", "content"]);
    assert_eq!(
        q.scoped_text[0].text,
        TextTerm {
            kind: TextKind::Phrase,
            text: "flaky test".into()
        }
    );
    assert_eq!(
        q.scoped_text[1].text,
        TextTerm {
            kind: TextKind::Prefix,
            text: "time".into()
        }
    );
}

#[test]
fn every_filter_key_parses() {
    let cases: &[(&str, &str, &[&str])] = &[
        ("agent:codex", "agent", &["codex"]),
        ("host:Home-PC", "host", &["home-pc"]),
        ("repo:agent-harbor", "repo", &["agent-harbor"]),
        ("branch:hss-search", "branch", &["hss-search"]),
        ("cwd:/home/me", "cwd", &["/home/me"]),
        ("model:claude-opus", "model", &["claude-opus"]),
        ("tool:Bash", "tool", &["bash"]),
        ("file:app/[id]/page.tsx", "file", &["app/[id]/page.tsx"]),
        (
            "url:https://example.com/a?b=1",
            "url",
            &["https://example.com/a?b=1"],
        ),
        ("pr:owner/repo#12", "pr", &["owner/repo#12"]),
        ("role:Assistant", "role", &["assistant"]),
        ("source:browser", "source", &["browser"]),
        ("has:tool", "has", &["tool"]),
        ("kind:chat", "kind", &["chat"]),
        ("provider:Claude", "provider", &["claude"]),
        ("account:Me@Example.com", "account", &["Me@Example.com"]),
        (r#"profile:"Profile 3""#, "profile", &["Profile 3"]),
        ("origin:ask", "origin", &["ask"]),
        // `sort:` orders rather than filters, but the parser reads it as a
        // filter term of its enumeration (the spec's key table).
        ("sort:Recent", "sort", &["recent"]),
    ];
    for (input, key, values) in cases {
        assert_eq!(
            query(input).filters,
            [filter(key, false, values)],
            "{input}"
        );
    }
    // Every non-scope, non-date key of the catalogue is covered above.
    for spec in &catalogue().keys {
        if !spec.is_scope() && spec.bound.is_none() {
            assert!(
                cases.iter().any(|(_, key, _)| *key == spec.key),
                "{} untested",
                spec.key
            );
        }
    }
}

#[test]
fn sigils_stand_for_their_keys() {
    assert_eq!(
        query("@codex").filters,
        [filter("agent", false, &["codex"])]
    );
    assert_eq!(
        query("#ux-home").filters,
        [filter("branch", false, &["ux-home"])]
    );
    assert_eq!(query("-@grok").filters, [filter("agent", true, &["grok"])]);
    assert_eq!(query("-#main").filters, [filter("branch", true, &["main"])]);
    assert_eq!(query("!urgent").text, [word("!urgent")]);
    assert_eq!(query("@codex"), query("agent:codex"));
}

#[test]
fn question_key_is_key() {
    for (alias, plain) in [
        ("?title:flaky", "title:flaky"),
        ("?title:", "title:"),
        ("?host:home-pc", "host:home-pc"),
        ("-?agent:codex", "-agent:codex"),
        ("?Since:7D", "since:7d"),
        ("?pr:12 ?has:pr", "pr:12 has:pr"),
    ] {
        assert_eq!(query(alias), query(plain), "{alias}");
    }
    assert!(matches!(parse("?ti").terms[0].kind, TermKind::Pending));
}

#[test]
fn values_of_a_key_are_alternatives_and_repeats_merge() {
    let q = query("agent:codex,Claude-Code agent:CODEX -agent:grok host:a");
    assert_eq!(
        q.filters,
        [
            filter("agent", false, &["codex", "claude-code"]),
            filter("agent", true, &["grok"]),
            filter("host", false, &["a"]),
        ]
    );
    assert_eq!(
        q.filter("agent", true),
        Some(&filter("agent", true, &["grok"]))
    );
}

#[test]
fn time_keys_and_relative_forms() {
    let q = query("since:7d before:2026-11-01");
    assert_eq!(
        q.after,
        Some(DateValue::Ago {
            amount: 7,
            unit: RelativeUnit::Days
        })
    );
    assert_eq!(q.before, DateValue::parse("2026-11-01"));
    assert_eq!(
        query("after:4W").after,
        Some(DateValue::Ago {
            amount: 4,
            unit: RelativeUnit::Weeks
        })
    );
    assert_eq!(
        query("after:6m").after,
        Some(DateValue::Ago {
            amount: 6,
            unit: RelativeUnit::Months
        })
    );
    assert_eq!(
        query("after:1y").after,
        Some(DateValue::Ago {
            amount: 1,
            unit: RelativeUnit::Years
        })
    );
    assert_eq!(query("since:7d"), query("after:7d"));
    assert!(query("since:7d").filters.is_empty());
    assert_eq!(errors("after:7d since:2w")[0].0, ErrorCode::SingleValueKey);
    assert_eq!(
        errors("before:1y before:2y")[0].0,
        ErrorCode::SingleValueKey
    );
    assert_eq!(errors("after:7d,2w")[0].0, ErrorCode::SingleValueKey);
    assert_eq!(errors("after:yesterday")[0].0, ErrorCode::InvalidValue);
    assert_eq!(errors("after:2026-02-30")[0].0, ErrorCode::InvalidValue);
    assert_eq!(errors("-after:7d")[0].0, ErrorCode::NegationUnsupported);
}

#[test]
fn text_operators_are_the_stores() {
    let q = query(r#"flaky "exact phrase" pre* OR NOT -draft (a"#);
    assert_eq!(q.excluded, [word("draft")]);
    assert_eq!(
        q.text,
        [
            word("flaky"),
            TextTerm {
                kind: TextKind::Phrase,
                text: "exact phrase".into()
            },
            TextTerm {
                kind: TextKind::Prefix,
                text: "pre".into()
            },
            word("OR"),
            word("NOT"),
            word("(a"),
        ]
    );
    assert_eq!(
        errors("ab*"),
        [err(ErrorCode::PrefixTooShort, "*", 2, 0, 3)]
    );
}

#[test]
fn quoting_rules() {
    assert_eq!(
        query(r#""say \"hi\"""#).text,
        [TextTerm {
            kind: TextKind::Phrase,
            text: r#"say "hi""#.into()
        }]
    );
    assert_eq!(
        query(r#""unclosed phrase  "#).text,
        [TextTerm {
            kind: TextKind::Phrase,
            text: "unclosed phrase".into()
        }]
    );
    assert_eq!(
        errors(r#"agent:"open"#),
        [err(ErrorCode::UnterminatedQuote, "\"", 6, 0, 11)]
    );
    assert_eq!(errors(r#"agent:"a,b""#)[0].0, ErrorCode::InvalidValue);
    assert_eq!(
        errors(r#"foo"bar"#),
        [err(ErrorCode::InvalidValue, "\"", 3, 0, 7)]
    );
    assert_eq!(errors(r#""""#)[0].0, ErrorCode::MissingValue);
}

#[test]
fn regular_expressions_are_rejected_naming_operator_and_position() {
    assert_eq!(
        errors("bug fix.*test"),
        [err(ErrorCode::RegexUnsupported, ".*", 7, 4, 13)]
    );
    assert_eq!(
        errors("/fix.*/i"),
        [err(ErrorCode::RegexUnsupported, "/…/", 0, 0, 8)]
    );
    assert_eq!(
        errors("title:^x"),
        [err(ErrorCode::RegexUnsupported, "^", 6, 0, 8)]
    );
    assert_eq!(
        errors("re:foo"),
        [err(ErrorCode::RegexUnsupported, "re:", 0, 0, 6)]
    );
    assert_eq!(
        errors("a regex:x"),
        [err(ErrorCode::RegexUnsupported, "regex:", 2, 2, 9)]
    );
    // A quoted phrase and a filter value are literal.
    assert_eq!(
        query(r#""a|b""#).text,
        [TextTerm {
            kind: TextKind::Phrase,
            text: "a|b".into()
        }]
    );
    assert_eq!(
        query("file:src/*.rs").filters,
        [filter("file", false, &["src/*.rs"])]
    );
}

#[test]
fn unknown_keys_and_empty_values() {
    assert_eq!(
        errors("x foo:bar"),
        [err(ErrorCode::UnknownKey, "foo:", 2, 2, 9)]
    );
    // A URL is text, but a scheme without `//` and something after it is a
    // key (`url_shaped_terms_are_literal_text`).
    assert_eq!(errors("https:")[0].1, "https:");
    assert_eq!(query("12:30").text, [word("12:30")]);
    assert_eq!(
        errors("agent:"),
        [err(ErrorCode::MissingValue, "agent:", 0, 0, 6)]
    );
    assert_eq!(errors("agent:codex,")[0].0, ErrorCode::MissingValue);
    assert_eq!(errors("agent:,codex")[0].0, ErrorCode::MissingValue);
    assert_eq!(errors("@")[0].0, ErrorCode::MissingValue);
    assert_eq!(errors("role:robot")[0].0, ErrorCode::InvalidValue);
    assert_eq!(errors("pr:abc")[0].0, ErrorCode::InvalidValue);
    assert_eq!(errors("-role:user")[0].0, ErrorCode::NegationUnsupported);
}

#[test]
fn every_error_is_reported() {
    let reported = errors("foo:x a.* ok agent:");
    assert_eq!(
        reported.iter().map(|r| r.0).collect::<Vec<_>>(),
        [
            ErrorCode::UnknownKey,
            ErrorCode::RegexUnsupported,
            ErrorCode::MissingValue
        ]
    );
    // The term-level parse keeps the valid terms beside the invalid ones.
    let parsed = parse("foo:x a.* ok agent:");
    assert_eq!(parsed.errors().count(), 3);
    assert!(matches!(&parsed.terms[2].kind, TermKind::Text(t) if t.text == "ok"));
}

#[test]
fn unicode_positions_are_characters_on_the_wire_and_bytes_in_the_api() {
    let input = "ünï 😀 a.*";
    let refused = SessionQuery::parse(input).expect_err("regex");
    let error = &refused.errors[0];
    assert_eq!(error.position, 12);
    assert_eq!(&input[error.span.start..error.span.end], "a.*");
    let report = error.report(input);
    assert_eq!((report.position, report.start, report.end), (7, 6, 9));
    assert_eq!(
        query("agent:Ünï").filters,
        [filter("agent", false, &["ünï"])]
    );
    assert_eq!(
        query("日本語* カタカナ").text,
        [
            TextTerm {
                kind: TextKind::Prefix,
                text: "日本語".into()
            },
            word("カタカナ")
        ]
    );
    assert_eq!(query("café:x").text, [word("café:x")]);
    assert_eq!(
        errors("title:é*"),
        [err(ErrorCode::PrefixTooShort, "*", 7, 0, 8)]
    );
}

#[test]
fn errors_serialize_in_the_wire_shape() {
    let input = "x fix.*";
    let refused = SessionQuery::parse(input).expect_err("regex");
    let value = serde_json::to_value(refused.reports(input)).expect("serialize");
    assert_eq!(
        value,
        serde_json::json!([{
            "code": "regex_unsupported",
            "operator": ".*",
            "position": 5,
            "start": 2,
            "end": 7,
            "message": "Regular expressions are not supported (.*); quote the term to search for it as text",
        }])
    );
}

/// A URL-shaped term (`scheme://…`) is literal free text: not a key, not
/// split on `:`, not checked for regular expressions, canonical as typed.
/// `url:` keeps its meaning, and the near misses stay keys.
#[test]
fn url_shaped_terms_are_literal_text() {
    let url = |text: &str| TextTerm {
        kind: TextKind::Url,
        text: text.into(),
    };
    let pr = "https://github.com/example-org/ledger/pull/4242";
    assert_eq!(query(pr).text, [url(pr)]);
    let odd = "https://example.com/a.*b?x=[1-2]|y#$frag";
    assert_eq!(query(odd).text, [url(odd)]);
    let both = query(&format!("@codex retry {pr}"));
    assert_eq!(both.text, [word("retry"), url(pr)]);
    assert_eq!(both.filters, [filter("agent", false, &["codex"])]);
    assert_eq!(
        query(&format!("url:{pr}")).filters,
        [filter("url", false, &[pr])]
    );
    assert_eq!(
        query(&format!("content:{pr}")).scoped_text,
        [ScopedText {
            scope: "content".into(),
            text: url(pr),
        }]
    );
    assert_eq!(
        errors("https:/x"),
        [err(ErrorCode::UnknownKey, "https:", 0, 0, 8)]
    );
    assert_eq!(
        errors("https://"),
        [err(ErrorCode::UnknownKey, "https:", 0, 0, 8)]
    );
    let parsed = parse(pr);
    assert!(matches!(&parsed.terms[0].kind, TermKind::Text(text) if text.kind == TextKind::Url));
}

/// `-` before a text term excludes it (`specs/Hub-Synced-Session-Search.md`,
/// "Exclusion"): the term after the `-` is read exactly as a positive term
/// (word, phrase, prefix, URL) and is held in `excluded`, never in `text`.
#[test]
fn a_leading_minus_excludes_the_text_term_after_it() {
    let pr = "https://github.com/example-org/ledger/pull/4242";
    let q = query(&format!(
        r#"flaky -draft -"wip commit" -migrat* -OR -{pr} -draft"#
    ));
    assert_eq!(q.text, [word("flaky")]);
    assert_eq!(
        q.excluded,
        [
            word("draft"),
            TextTerm {
                kind: TextKind::Phrase,
                text: "wip commit".into()
            },
            TextTerm {
                kind: TextKind::Prefix,
                text: "migrat".into()
            },
            word("OR"),
            TextTerm {
                kind: TextKind::Url,
                text: pr.into()
            },
        ],
        "a repeated exclusion is held once"
    );
    // A filter or a scope alone is something to narrow.
    assert_eq!(query("agent:codex -draft").excluded, [word("draft")]);
    assert_eq!(query("title: -draft").excluded, [word("draft")]);
    // `-key:` keeps its meaning: a negated filter, not an exclusion.
    let q = query("flaky -host:home-pc -@codex");
    assert!(q.excluded.is_empty());
    assert_eq!(
        q.filters,
        [
            filter("host", true, &["home-pc"]),
            filter("agent", true, &["codex"])
        ]
    );
    let parsed = parse("x -draft");
    assert!(matches!(&parsed.terms[1].kind, TermKind::Exclusion(text) if text == &word("draft")));
}

#[test]
fn exclusion_errors_name_the_operator_and_its_position() {
    // Nothing selects: every exclusion is refused at its `-`.
    assert_eq!(
        errors("-draft -wip"),
        [
            err(ErrorCode::ExclusionOnly, "-", 0, 0, 6),
            err(ErrorCode::ExclusionOnly, "-", 7, 7, 11),
        ]
    );
    assert_eq!(
        errors("-draft ?"),
        [err(ErrorCode::ExclusionOnly, "-", 0, 0, 6)]
    );
    // A bare `-`, and a doubled one.
    assert_eq!(errors("x -"), [err(ErrorCode::MissingValue, "-", 2, 2, 3)]);
    assert_eq!(
        errors("x --force"),
        [err(ErrorCode::InvalidValue, "--", 2, 2, 9)]
    );
    // The excluded term's own errors, at their place in the query.
    assert_eq!(
        errors("x -fix.*test"),
        [err(ErrorCode::RegexUnsupported, ".*", 6, 2, 12)]
    );
    assert_eq!(
        errors("x -ab*"),
        [err(ErrorCode::PrefixTooShort, "*", 5, 2, 6)]
    );
    assert_eq!(
        errors(r#"x -"""#),
        [err(ErrorCode::MissingValue, "\"\"", 3, 2, 5)]
    );
    // A scope's term cannot be excluded, nor a scope negated.
    assert_eq!(
        errors("x title:-draft"),
        [err(ErrorCode::NegationUnsupported, "-", 8, 2, 14)]
    );
    assert_eq!(
        errors("x -title:draft"),
        [err(ErrorCode::NegationUnsupported, "-title:", 2, 2, 14)]
    );
    // An unknown key stays an unknown key, negated or not.
    assert_eq!(
        errors("x -colour:red"),
        [err(ErrorCode::UnknownKey, "-colour:", 2, 2, 13)]
    );
}
